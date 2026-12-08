use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{watch, Notify};

pub const BYTES_PER_KB: u64 = 1024;

#[derive(Debug)]
struct BucketState {
    limit_kbps: u64,
    rate_bytes_per_sec: f64,
    capacity_bytes: f64,
    tokens: f64,
    last_refill: Instant,
}

impl BucketState {
    fn new(limit_kbps: u64) -> Self {
        let (rate, capacity) = rate_and_capacity(limit_kbps);
        Self {
            limit_kbps,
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

    pub fn unlimited() -> Self {
        Self::new(0)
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
        let now = Instant::now();
        guard.refill(now);
        let (rate, capacity) = rate_and_capacity(limit_kbps);
        guard.limit_kbps = limit_kbps;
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

    pub async fn acquire(&self, bytes: usize) {
        if bytes == 0 || self.inner.limit_kbps.load(Ordering::Acquire) == 0 {
            return;
        }
        let notified = self.inner.config_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let mut wait = self.reserve(bytes);
        while !wait.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(wait) => break,
                _ = &mut notified => {
                    notified.set(self.inner.config_notify.notified());
                    notified.as_mut().enable();
                    wait = self.remaining_wait();
                }
            }
        }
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

        let mut wait = self.reserve(bytes);
        if wait.is_zero() {
            return !*cancel.borrow();
        }

        let mut cancel_rx = cancel.clone();
        if *cancel_rx.borrow() {
            return false;
        }

        while !wait.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(wait) => return !*cancel_rx.borrow(),
                _ = &mut notified => {
                    if *cancel_rx.borrow() {
                        return false;
                    }
                    notified.set(self.inner.config_notify.notified());
                    notified.as_mut().enable();
                    wait = self.remaining_wait();
                }
                changed = cancel_rx.changed() => {
                    match changed {
                        Ok(()) => {
                            if *cancel_rx.borrow() {
                                return false;
                            }
                            wait = self.remaining_wait();
                        }
                        Err(_) => return false,
                    }
                }
            }
        }

        !*cancel.borrow()
    }

    fn reserve(&self, bytes: usize) -> Duration {
        if bytes == 0 {
            return Duration::ZERO;
        }
        self.wait_after_deduct(bytes)
    }

    fn remaining_wait(&self) -> Duration {
        self.wait_after_deduct(0)
    }

    fn wait_after_deduct(&self, bytes: usize) -> Duration {
        let mut guard = self.lock_state();
        if guard.rate_bytes_per_sec <= 0.0 {
            return Duration::ZERO;
        }
        guard.refill(Instant::now());
        guard.tokens -= bytes as f64;
        if guard.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((-guard.tokens) / guard.rate_bytes_per_sec)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lowering_limit_live_re_evaluates_wait_in_acquire() {
        let throttle = BandwidthThrottle::new(1000);
        let t2 = throttle.clone();
        let start = Instant::now();

        let waiter = tokio::spawn(async move {
            t2.acquire(100 * 1024).await;
        });

        tokio::time::sleep(Duration::from_millis(15)).await;
        throttle.set_limit_kbps(200);
        waiter.await.unwrap();

        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(300),
            "lowering limit live must re-evaluate wait (~440ms), but released in {elapsed:?}"
        );
    }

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
            start.elapsed() < Duration::from_millis(250),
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
            start.elapsed() < Duration::from_millis(250),
            "cancel should interrupt re-evaluated wait immediately"
        );
    }

    #[tokio::test]
    async fn unlimited_fast_path_and_live_enable_work() {
        let throttle = BandwidthThrottle::unlimited();
        assert_eq!(throttle.limit_kbps(), 0);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        throttle.acquire(1024 * 1024).await;
        assert!(throttle.acquire_or_cancel(1024 * 1024, &cancel_rx).await);

        throttle.set_limit_kbps(200);
        assert_eq!(throttle.limit_kbps(), 200);
        let start = Instant::now();
        assert!(throttle.acquire_or_cancel(64 * 1024, &cancel_rx).await);
        assert!(start.elapsed() >= Duration::from_millis(200));

        let _ = cancel_tx.send(true);
        throttle.set_limit_kbps(0);
        assert!(!throttle.acquire_or_cancel(1024, &cancel_rx).await);
    }
}
