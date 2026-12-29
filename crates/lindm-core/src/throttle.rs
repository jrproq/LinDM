use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{watch, Notify};

pub const BYTES_PER_KB: u64 = 1024;

#[derive(Debug)]
struct BucketState {
    rate_bytes_per_sec: f64,
    capacity_bytes: f64,
    tokens: f64,
    last_refill: Instant,
}

impl BucketState {
    fn new(limit_kbps: u64) -> Self {
        let (rate, capacity) = rate_and_capacity(limit_kbps);
        Self {
            rate_bytes_per_sec: rate,
            capacity_bytes: capacity,

            tokens: 0.0,
            last_refill: Instant::now(),
        }
    }

    fn refill(&mut self, now: Instant) {
        if self.rate_bytes_per_sec <= 0.0 {
            self.last_refill = now;
            return;
        }
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens =
                (self.tokens + elapsed * self.rate_bytes_per_sec).min(self.capacity_bytes);
            self.last_refill = now;
        }
    }
}

fn rate_and_capacity(limit_kbps: u64) -> (f64, f64) {
    if limit_kbps == 0 {
        return (0.0, 0.0);
    }
    let rate = (limit_kbps.saturating_mul(BYTES_PER_KB)) as f64;

    let capacity = (rate * 0.05).clamp(8_192.0, 65_536.0);
    (rate, capacity)
}

#[derive(Debug)]
struct ThrottleInner {
    limit_kbps: AtomicU64,
    state: Mutex<BucketState>,
    config_notify: Notify,
}

#[derive(Clone, Debug)]
pub struct BandwidthThrottle {
    inner: Arc<ThrottleInner>,
}

impl BandwidthThrottle {
    pub fn new(limit_kbps: u64) -> Self {
        Self {
            inner: Arc::new(ThrottleInner {
                limit_kbps: AtomicU64::new(limit_kbps),
                state: Mutex::new(BucketState::new(limit_kbps)),
                config_notify: Notify::new(),
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, BucketState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn limit_kbps(&self) -> u64 {
        self.inner.limit_kbps.load(Ordering::Acquire)
    }

    pub fn set_limit_kbps(&self, limit_kbps: u64) {
        let mut guard = self.lock_state();
        if self.inner.limit_kbps.load(Ordering::Acquire) == limit_kbps {
            return;
        }
        let now = Instant::now();
        guard.refill(now);
        let (rate, capacity) = rate_and_capacity(limit_kbps);
        guard.rate_bytes_per_sec = rate;
        guard.capacity_bytes = capacity;
        guard.tokens = if limit_kbps == 0 {
            0.0
        } else {
            guard.tokens.min(capacity)
        };
        guard.last_refill = now;
        self.inner.limit_kbps.store(limit_kbps, Ordering::Release);
        drop(guard);
        self.inner.config_notify.notify_waiters();
    }

    pub async fn acquire_or_cancel(&self, bytes: usize, cancel: &watch::Receiver<bool>) -> bool {
        if *cancel.borrow() {
            return false;
        }
        if bytes == 0 || self.inner.limit_kbps.load(Ordering::Acquire) == 0 {
            return true;
        }

        let notified = self.inner.config_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let (mut remaining_debt, mut active_rate, mut last_checked) =
            self.deduct_reservation(bytes);
        if remaining_debt <= 0.0 || active_rate <= 0.0 {
            return !*cancel.borrow();
        }

        let mut refund_guard = DebtRefundGuard {
            throttle: self,
            reserved_bytes: (bytes as f64).min(remaining_debt),
            remaining_debt,
            active_rate,
            last_checked,
            armed: true,
        };

        let mut cancel_rx = cancel.clone();
        if *cancel_rx.borrow() {
            return false;
        }

        let mut wait = Duration::from_secs_f64(remaining_debt / active_rate);
        while !wait.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {
                    if *cancel_rx.borrow() {
                        return false;
                    }
                    refund_guard.armed = false;
                    return true;
                }
                _ = &mut notified => {
                    if *cancel_rx.borrow() {
                        return false;
                    }
                    notified.set(self.inner.config_notify.notified());
                    notified.as_mut().enable();
                    let now = Instant::now();
                    let elapsed = now.saturating_duration_since(last_checked).as_secs_f64();
                    remaining_debt = (remaining_debt - elapsed * active_rate).max(0.0);
                    active_rate = self.current_rate_bytes_per_sec();
                    last_checked = now;
                    refund_guard.update(remaining_debt, active_rate, last_checked);
                    wait = if remaining_debt <= 0.0 || active_rate <= 0.0 {
                        Duration::ZERO
                    } else {
                        Duration::from_secs_f64(remaining_debt / active_rate)
                    };
                }
                changed = cancel_rx.changed() => {
                    match changed {
                        Ok(()) => {
                            if *cancel_rx.borrow() {
                                return false;
                            }
                            let now = Instant::now();
                            let elapsed = now.saturating_duration_since(last_checked).as_secs_f64();
                            remaining_debt = (remaining_debt - elapsed * active_rate).max(0.0);
                            last_checked = now;
                            refund_guard.update(remaining_debt, active_rate, last_checked);
                            wait = if remaining_debt <= 0.0 || active_rate <= 0.0 {
                                Duration::ZERO
                            } else {
                                Duration::from_secs_f64(remaining_debt / active_rate)
                            };
                        }
                        Err(_) => return false,
                    }
                }
            }
        }

        if *cancel.borrow() {
            return false;
        }
        refund_guard.armed = false;
        true
    }

    fn deduct_reservation(&self, bytes: usize) -> (f64, f64, Instant) {
        let mut guard = self.lock_state();
        let now = Instant::now();
        if guard.rate_bytes_per_sec <= 0.0 {
            return (0.0, 0.0, now);
        }
        guard.refill(now);
        guard.tokens -= bytes as f64;
        let debt = if guard.tokens < 0.0 {
            -guard.tokens
        } else {
            0.0
        };
        (debt, guard.rate_bytes_per_sec, now)
    }

    fn current_rate_bytes_per_sec(&self) -> f64 {
        self.lock_state().rate_bytes_per_sec
    }

    fn refund_debt(&self, amount: f64) {
        if amount <= 0.0 {
            return;
        }
        let mut guard = self.lock_state();
        if guard.rate_bytes_per_sec <= 0.0 {
            return;
        }
        guard.refill(Instant::now());
        guard.tokens = (guard.tokens + amount).min(guard.capacity_bytes);
    }
}

struct DebtRefundGuard<'a> {
    throttle: &'a BandwidthThrottle,
    reserved_bytes: f64,
    remaining_debt: f64,
    active_rate: f64,
    last_checked: Instant,
    armed: bool,
}

impl DebtRefundGuard<'_> {
    fn update(&mut self, remaining_debt: f64, active_rate: f64, last_checked: Instant) {
        self.remaining_debt = remaining_debt;
        self.active_rate = active_rate;
        self.last_checked = last_checked;
    }
}

impl Drop for DebtRefundGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let elapsed = Instant::now()
            .saturating_duration_since(self.last_checked)
            .as_secs_f64();
        let unpaid = (self.remaining_debt - elapsed * self.active_rate).max(0.0);
        self.throttle.refund_debt(unpaid.min(self.reserved_bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lowering_limit_live_re_evaluates_wait_in_acquire_or_cancel() {
        let throttle = BandwidthThrottle::new(1000);
        let t2 = throttle.clone();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let start = Instant::now();

        let waiter =
            tokio::spawn(async move { t2.acquire_or_cancel(100 * 1024, &cancel_rx).await });

        tokio::time::sleep(Duration::from_millis(15)).await;
        throttle.set_limit_kbps(200);
        let acquired = waiter.await.unwrap();

        assert!(acquired);
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(300),
            "lowering limit live must re-evaluate wait (~440ms), but released in {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn setting_unlimited_releases_waiter_immediately() {
        let throttle = BandwidthThrottle::new(100);
        let t2 = throttle.clone();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let start = Instant::now();

        let waiter =
            tokio::spawn(async move { t2.acquire_or_cancel(100 * 1024, &cancel_rx).await });

        tokio::time::sleep(Duration::from_millis(20)).await;
        throttle.set_limit_kbps(0);
        let acquired = waiter.await.unwrap();

        assert!(acquired);
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "setting unlimited should wake waiter immediately"
        );
    }

    #[tokio::test]
    async fn cancel_interrupts_re_evaluated_wait() {
        let throttle = BandwidthThrottle::new(1000);
        let t2 = throttle.clone();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let start = Instant::now();

        let waiter =
            tokio::spawn(async move { t2.acquire_or_cancel(100 * 1024, &cancel_rx).await });

        tokio::time::sleep(Duration::from_millis(10)).await;
        throttle.set_limit_kbps(50);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = cancel_tx.send(true);

        let acquired = waiter.await.unwrap();
        assert!(!acquired);
        assert!(
            start.elapsed() < Duration::from_millis(600),
            "cancel should interrupt re-evaluated wait immediately"
        );
    }

    #[tokio::test]
    async fn unlimited_fast_path_and_live_enable_work() {
        let throttle = BandwidthThrottle::new(0);
        assert_eq!(throttle.inner.limit_kbps.load(Ordering::Acquire), 0);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        assert!(throttle.acquire_or_cancel(1024 * 1024, &cancel_rx).await);

        throttle.set_limit_kbps(200);
        assert_eq!(throttle.inner.limit_kbps.load(Ordering::Acquire), 200);
        let start = Instant::now();
        assert!(throttle.acquire_or_cancel(64 * 1024, &cancel_rx).await);
        assert!(start.elapsed() >= Duration::from_millis(200));

        let _ = cancel_tx.send(true);
        throttle.set_limit_kbps(0);
        assert!(!throttle.acquire_or_cancel(1024, &cancel_rx).await);
    }

    #[tokio::test]
    async fn concurrent_waiters_and_cancel_refund_do_not_double_wait() {
        let throttle = BandwidthThrottle::new(500);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let (cancel_b_tx, cancel_b_rx) = watch::channel(false);

        let start = Instant::now();
        let t1 = throttle.clone();
        let r1 = cancel_rx.clone();
        let w1 = tokio::spawn(async move {
            let ok = t1.acquire_or_cancel(50 * 1024, &r1).await;
            (ok, Instant::now())
        });

        tokio::time::sleep(Duration::from_millis(5)).await;
        let t2 = throttle.clone();
        let w2 = tokio::spawn(async move { t2.acquire_or_cancel(200 * 1024, &cancel_b_rx).await });

        tokio::time::sleep(Duration::from_millis(15)).await;
        // Same-limit update is a no-op and does not force w1 to inherit w2's debt.
        throttle.set_limit_kbps(500);
        // Cancel w2 so its 200 KiB debt is refunded.
        let _ = cancel_b_tx.send(true);

        let (ok1, end1) = w1.await.unwrap();
        let ok2 = w2.await.unwrap();
        assert!(ok1);
        assert!(!ok2);
        let w1_elapsed = end1.saturating_duration_since(start);
        assert!(
            w1_elapsed < Duration::from_millis(350),
            "w1 should not inherit w2's 400ms debt, took {w1_elapsed:?}"
        );

        let after_cancel_start = Instant::now();
        assert!(throttle.acquire_or_cancel(20 * 1024, &cancel_rx).await);
        assert!(
            after_cancel_start.elapsed() < Duration::from_millis(250),
            "w3 should not inherit cancelled w2's debt"
        );
    }
}
