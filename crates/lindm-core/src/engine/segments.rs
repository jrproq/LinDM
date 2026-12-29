use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{watch, Notify};

use crate::api::{PersistedStatus, SegmentSnapshot};
use crate::config::{SpawnMode, MAX_CONNECTIONS};
use crate::probe::exponential_backoff_with_jitter;

use super::{
    wait_for_cancel, DownloadProgress, AIMD_AI_CLEAN_BYTES, AIMD_AI_HOLDOFF, AIMD_MD_DEBOUNCE,
    HOST_LIMITER_PRUNE_THRESHOLD, MIN_INITIAL_SEGMENT_BYTES, MIN_STEAL_REMAINING_BYTES,
    PROGRESS_PUBLISH_INTERVAL, STEAL_STALL_IDLE_THRESHOLD,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SegmentStatus {
    Pending,
    Active,
    Completed,
}

#[derive(Debug, Clone)]
pub(super) struct LiveSegment {
    id: u32,
    start: u64,
    written: u64,
    cursor: u64,
    end: u64,
    status: SegmentStatus,
    pub(super) last_activity: Instant,
}

pub(super) enum ChunkPlan {
    Done,
    Write {
        offset: u64,
        len: usize,
        remaining_after: u64,
    },
}

pub(super) struct CoordinatorInner {
    pub(super) segments: Vec<LiveSegment>,
    next_segment_id: u32,
    active_workers: usize,
    yielding_workers: usize,
    peak_connections: usize,
    work_steals: usize,
    dirty_gen: u64,
    last_publish: Option<Instant>,
}

pub(super) struct Coordinator {
    download_id: Arc<str>,
    total_bytes: Option<u64>,
    min_steal_remaining_bytes: u64,
    stall_steal_threshold: Duration,
    pub(super) state: Mutex<CoordinatorInner>,
    progress_tx: watch::Sender<DownloadProgress>,
    host_gate: Option<Arc<HostGate>>,
}

impl Coordinator {
    #[cfg(test)]
    pub(super) fn new(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
    ) -> Self {
        Self::new_with_host_gate(download_id, total_bytes, initial, progress_tx, None)
    }

    pub(super) fn new_with_host_gate(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
        host_gate: Option<Arc<HostGate>>,
    ) -> Self {
        Self::with_steal_config_and_gate(
            download_id,
            total_bytes,
            initial,
            progress_tx,
            MIN_STEAL_REMAINING_BYTES,
            STEAL_STALL_IDLE_THRESHOLD,
            host_gate,
        )
    }

    #[cfg(test)]
    pub(super) fn with_steal_config(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
        min_steal_remaining_bytes: u64,
        stall_steal_threshold: Duration,
    ) -> Self {
        Self::with_steal_config_and_gate(
            download_id,
            total_bytes,
            initial,
            progress_tx,
            min_steal_remaining_bytes,
            stall_steal_threshold,
            None,
        )
    }

    pub(super) fn with_steal_config_and_gate(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
        min_steal_remaining_bytes: u64,
        stall_steal_threshold: Duration,
        host_gate: Option<Arc<HostGate>>,
    ) -> Self {
        let now = Instant::now();
        let mut max_id: u32 = 0;
        let segments: Vec<LiveSegment> = initial
            .iter()
            .map(|s| {
                max_id = max_id.max(s.segment_id.saturating_add(1));
                let is_done = s.completed || s.written_byte >= s.end_byte;
                LiveSegment {
                    id: s.segment_id,
                    start: s.start_byte,
                    written: s.written_byte,
                    cursor: s.written_byte,
                    end: s.end_byte,
                    status: if is_done {
                        SegmentStatus::Completed
                    } else {
                        SegmentStatus::Pending
                    },
                    last_activity: now,
                }
            })
            .collect();

        Self {
            download_id,
            total_bytes,
            min_steal_remaining_bytes,
            stall_steal_threshold,
            state: Mutex::new(CoordinatorInner {
                segments,
                next_segment_id: max_id,
                active_workers: 0,
                yielding_workers: 0,
                peak_connections: 0,
                work_steals: 0,
                dirty_gen: 0,
                last_publish: None,
            }),
            progress_tx,
            host_gate,
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CoordinatorInner> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn steal_midpoint(&self, seg: &LiveSegment) -> Option<u64> {
        if seg.status != SegmentStatus::Active {
            return None;
        }
        let remaining = seg.end.saturating_sub(seg.cursor);
        if remaining < self.min_steal_remaining_bytes {
            return None;
        }
        let midpoint = (seg.cursor + remaining / 2) & !4095u64;
        (midpoint > seg.cursor && midpoint < seg.end).then_some(midpoint)
    }

    pub(super) fn acquire_work(&self) -> Option<u32> {
        let mut guard = self.lock_state();
        let now = Instant::now();

        if let Some(seg) = guard
            .segments
            .iter_mut()
            .find(|s| s.status == SegmentStatus::Pending && s.written < s.end)
        {
            seg.status = SegmentStatus::Active;
            seg.cursor = seg.written;
            seg.last_activity = now;
            let seg_id = seg.id;
            guard.active_workers += 1;
            guard.peak_connections = guard.peak_connections.max(guard.active_workers);
            self.publish_locked(&mut guard, true);
            return Some(seg_id);
        }

        let (idx, midpoint) = guard
            .segments
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| {
                let midpoint = self.steal_midpoint(s)?;
                let remaining = s.end.saturating_sub(s.cursor);
                let idle = now.saturating_duration_since(s.last_activity);
                let is_stalled = idle >= self.stall_steal_threshold;
                Some((idx, midpoint, is_stalled, idle, remaining))
            })
            .max_by(|a, b| {
                a.2.cmp(&b.2)
                    .then_with(|| {
                        if a.2 {
                            a.3.cmp(&b.3)
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .then_with(|| a.4.cmp(&b.4))
            })
            .map(|(idx, midpoint, _, _, _)| (idx, midpoint))?;

        let old_end = {
            let victim = &mut guard.segments[idx];
            let old_end = victim.end;
            victim.end = midpoint;
            old_end
        };

        let new_id = guard.next_segment_id;
        guard.next_segment_id = guard.next_segment_id.saturating_add(1);
        guard.segments.push(LiveSegment {
            id: new_id,
            start: midpoint,
            written: midpoint,
            cursor: midpoint,
            end: old_end,
            status: SegmentStatus::Active,
            last_activity: now,
        });
        guard.work_steals += 1;
        guard.active_workers += 1;
        guard.peak_connections = guard.peak_connections.max(guard.active_workers);
        guard.dirty_gen = guard.dirty_gen.wrapping_add(1);
        self.publish_locked(&mut guard, true);

        Some(new_id)
    }

    pub(super) fn claim_chunk_write(&self, segment_id: u32, chunk_len: usize) -> ChunkPlan {
        let mut guard = self.lock_state();

        let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) else {
            return ChunkPlan::Done;
        };

        let allowed = seg.end.saturating_sub(seg.cursor);
        if allowed == 0 {
            return ChunkPlan::Done;
        }

        let to_write = (chunk_len as u64).min(allowed) as usize;
        let offset = seg.cursor;
        seg.cursor += to_write as u64;
        let remaining_after = seg.end.saturating_sub(seg.cursor);
        seg.last_activity = Instant::now();
        ChunkPlan::Write {
            offset,
            len: to_write,
            remaining_after,
        }
    }

    pub(super) fn commit_chunk_write(&self, segment_id: u32, written_len: usize) -> bool {
        let mut guard = self.lock_state();

        let mut finished = false;
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.written += written_len as u64;
            seg.last_activity = Instant::now();
            if seg.written >= seg.end {
                seg.written = seg.end;
                seg.cursor = seg.end;
                seg.status = SegmentStatus::Completed;
                finished = true;
            }
        }
        guard.dirty_gen = guard.dirty_gen.wrapping_add(1);
        self.publish_locked(&mut guard, finished);
        finished
    }

    pub(super) fn rewind_cursor(&self, segment_id: u32) {
        let mut guard = self.lock_state();
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.cursor = seg.written;
        }
    }

    pub(super) fn release_segment(&self, segment_id: u32, was_yielding: bool) {
        let mut guard = self.lock_state();
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.cursor = seg.written;
            if seg.status != SegmentStatus::Completed {
                seg.status = SegmentStatus::Pending;
            }
        }
        guard.active_workers = guard.active_workers.saturating_sub(1);
        if was_yielding {
            guard.yielding_workers = guard.yielding_workers.saturating_sub(1);
        }
        self.publish_locked(&mut guard, true);
    }

    pub(super) fn claim_yield_slot(&self, max_workers: usize) -> bool {
        let cap = max_workers.max(1);
        let mut guard = self.lock_state();
        if guard.active_workers.saturating_sub(guard.yielding_workers) > cap {
            guard.yielding_workers += 1;
            true
        } else {
            false
        }
    }

    pub(super) fn active_workers(&self) -> usize {
        self.lock_state().active_workers
    }

    pub(super) fn current_segment_bounds(&self, segment_id: u32) -> Option<(u64, u64)> {
        let guard = self.lock_state();
        guard
            .segments
            .iter()
            .find(|s| s.id == segment_id)
            .map(|s| (s.written, s.end))
    }

    pub(super) fn is_all_complete(&self) -> bool {
        let guard = self.lock_state();
        !guard.segments.is_empty()
            && guard
                .segments
                .iter()
                .all(|s| s.status == SegmentStatus::Completed && s.written >= s.end)
    }

    pub(super) fn has_acquirable_work(&self) -> bool {
        let guard = self.lock_state();
        guard.segments.iter().any(|s| {
            (s.status == SegmentStatus::Pending && s.written < s.end)
                || self.steal_midpoint(s).is_some()
        })
    }

    pub(super) fn downloaded_bytes(&self) -> u64 {
        let guard = self.lock_state();
        guard
            .segments
            .iter()
            .map(|s| s.written.saturating_sub(s.start))
            .sum()
    }

    pub(super) fn peak_connections(&self) -> usize {
        self.lock_state().peak_connections
    }

    pub(super) fn work_steals(&self) -> usize {
        self.lock_state().work_steals
    }

    pub(super) fn snapshot_segments(&self) -> Vec<SegmentSnapshot> {
        let guard = self.lock_state();
        snapshot_segments_locked(&guard)
    }

    pub(super) fn snapshot_if_dirty(
        &self,
        last_persisted_gen: u64,
    ) -> Option<(u64, Vec<SegmentSnapshot>)> {
        let guard = self.lock_state();
        if guard.dirty_gen == last_persisted_gen {
            return None;
        }
        Some((guard.dirty_gen, snapshot_segments_locked(&guard)))
    }

    fn publish_locked(&self, guard: &mut CoordinatorInner, force: bool) {
        let now = Instant::now();
        if !force {
            if let Some(last) = guard.last_publish {
                if now.saturating_duration_since(last) < PROGRESS_PUBLISH_INTERVAL {
                    return;
                }
            }
        }
        guard.last_publish = Some(now);

        let downloaded: u64 = guard
            .segments
            .iter()
            .map(|s| s.written.saturating_sub(s.start))
            .sum();
        let segments = snapshot_segments_locked(guard);
        self.progress_tx.send_replace(DownloadProgress {
            download_id: Arc::clone(&self.download_id),
            downloaded_bytes: downloaded,
            total_bytes: self.total_bytes,
            active_workers: guard.active_workers,
            segments,
            status: PersistedStatus::Downloading,
            verifying: false,
            adaptive_concurrency_cap: self.host_gate.as_deref().and_then(HostGate::adaptive_cap),
        });
    }
}

fn snapshot_segments_locked(guard: &CoordinatorInner) -> Vec<SegmentSnapshot> {
    guard
        .segments
        .iter()
        .map(|s| SegmentSnapshot {
            segment_id: s.id,
            start_byte: s.start,
            written_byte: s.written,
            end_byte: s.end,
            completed: s.status == SegmentStatus::Completed,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct HostKey {
    host: String,
    port: u16,
}

impl HostKey {
    pub(super) fn from_url(raw_url: &str) -> Self {
        if let Ok(parsed) = url::Url::parse(raw_url) {
            if let Some(host) = parsed.host_str() {
                let port = parsed.port_or_known_default().unwrap_or(0);
                return Self {
                    host: host.to_ascii_lowercase(),
                    port,
                };
            }
        }
        Self {
            host: raw_url.to_ascii_lowercase(),
            port: 0,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct HostRateLimiter {
    pub(super) hosts: Mutex<HashMap<HostKey, Arc<HostGate>>>,
}

impl HostRateLimiter {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn lock_hosts(&self) -> std::sync::MutexGuard<'_, HashMap<HostKey, Arc<HostGate>>> {
        self.hosts.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn gate_for(&self, raw_url: &str, max_cap: usize) -> Arc<HostGate> {
        let key = HostKey::from_url(raw_url);
        let clamped_cap = max_cap.clamp(1, usize::from(MAX_CONNECTIONS));
        let mut map = self.lock_hosts();

        if let Some(existing) = map.get(&key) {
            existing.update_max_cap(clamped_cap);
            return Arc::clone(existing);
        }

        let gate = Arc::new(HostGate::new(clamped_cap));
        map.insert(key, Arc::clone(&gate));
        if map.len() > HOST_LIMITER_PRUNE_THRESHOLD {
            let now = Instant::now();
            map.retain(|_, entry| Arc::strong_count(entry) > 1 || entry.has_active_cooldown(now));
        }
        gate
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RateLimitStep {
    pub(super) stepped_down: bool,
    pub(super) cwnd: usize,
    pub(super) hit_ai_probe: bool,
}

#[derive(Debug)]
pub(super) struct AimdState {
    pub(super) cwnd: usize,
    max_cap: usize,
    pub(super) soft_cap: Option<usize>,
    generation: u64,
    ai_probing: bool,
    last_step_reduced: bool,
    last_step_hit_ai_probe: bool,
    in_flight: usize,
    pub(super) cooldown_until: Option<Instant>,
    last_decrease_at: Option<Instant>,
    clean_completions: usize,
    pub(super) clean_bytes_accum: u64,
    pub(super) consecutive_429s: u32,
    jitter_seq: u64,
}

impl AimdState {
    fn effective_cap(&self) -> usize {
        self.soft_cap
            .map_or(self.max_cap, |soft| soft.min(self.max_cap))
            .max(1)
    }
}

#[derive(Debug)]
pub(super) struct HostGate {
    pub(super) ai_active: AtomicBool,
    pub(super) state: Mutex<AimdState>,
    notify: Notify,
}

pub(super) struct HostPermit {
    gate: Arc<HostGate>,
    pub(super) generation: u64,
}

impl Drop for HostPermit {
    fn drop(&mut self) {
        {
            let mut guard = self.gate.lock_state();
            guard.in_flight = guard.in_flight.saturating_sub(1);
        }

        self.gate.notify.notify_waiters();
    }
}

impl HostGate {
    pub(super) fn new(max_cap: usize) -> Self {
        let cap = max_cap.clamp(1, usize::from(MAX_CONNECTIONS));
        Self {
            ai_active: AtomicBool::new(false),
            state: Mutex::new(AimdState {
                cwnd: cap,
                max_cap: cap,
                soft_cap: None,
                generation: 0,
                ai_probing: false,
                last_step_reduced: false,
                last_step_hit_ai_probe: false,
                in_flight: 0,
                cooldown_until: None,
                last_decrease_at: None,
                clean_completions: 0,
                clean_bytes_accum: 0,
                consecutive_429s: 0,
                jitter_seq: 0,
            }),
            notify: Notify::new(),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, AimdState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn current_cwnd(&self) -> usize {
        self.lock_state().cwnd
    }

    pub(super) fn adaptive_cap(&self) -> Option<usize> {
        let guard = self.lock_state();
        let eff = guard.cwnd.min(guard.effective_cap());
        (guard.last_decrease_at.is_some() && eff < guard.max_cap).then_some(eff)
    }

    pub(super) fn in_flight(&self) -> usize {
        self.lock_state().in_flight
    }

    pub(super) fn is_in_cooldown(&self) -> bool {
        self.has_active_cooldown(Instant::now())
    }

    fn has_active_cooldown(&self, now: Instant) -> bool {
        self.lock_state()
            .cooldown_until
            .is_some_and(|until| until > now)
    }

    pub(super) fn update_max_cap(&self, max_cap: usize) {
        let mut notify = false;
        {
            let mut guard = self.lock_state();
            let cap = max_cap.clamp(1, usize::from(MAX_CONNECTIONS));
            if cap > guard.max_cap {
                guard.max_cap = cap;
                let eff_cap = guard.effective_cap();
                if guard.last_decrease_at.is_none() {
                    guard.cwnd = eff_cap;
                    notify = true;
                } else if guard.cwnd < eff_cap {
                    self.ai_active.store(true, Ordering::Release);
                }
            } else if cap < guard.max_cap {
                guard.max_cap = cap;
                let eff_cap = guard.effective_cap();
                if guard.cwnd > eff_cap {
                    guard.cwnd = eff_cap;
                }
                if guard.cwnd >= eff_cap {
                    self.ai_active.store(false, Ordering::Release);
                }
            }
        }
        if notify {
            self.notify.notify_waiters();
        }
    }

    pub(super) async fn acquire(
        self: &Arc<Self>,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Option<HostPermit> {
        loop {
            if *cancel_rx.borrow() {
                return None;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);

            notified.as_mut().enable();

            let wait_until = {
                let mut guard = self.lock_state();
                let now = Instant::now();
                let active_cooldown = match guard.cooldown_until {
                    Some(until) if until > now => Some(until),
                    Some(_) => {
                        guard.cooldown_until = None;
                        None
                    }
                    None => None,
                };
                if let Some(until) = active_cooldown {
                    Some(until)
                } else if guard.in_flight < guard.cwnd {
                    guard.in_flight += 1;
                    let generation = guard.generation;
                    return Some(HostPermit {
                        gate: Arc::clone(self),
                        generation,
                    });
                } else {
                    None
                }
            };

            if let Some(until) = wait_until {
                tokio::select! {
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(until)) => {}
                    _ = notified => {}
                    _ = wait_for_cancel(cancel_rx) => return None,
                }
            } else {
                tokio::select! {
                    _ = notified => {}
                    _ = wait_for_cancel(cancel_rx) => return None,
                }
            }
        }
    }

    pub(super) fn record_rate_limit(&self, retry_after: Option<Duration>) -> RateLimitStep {
        self.record_rate_limit_at(retry_after, Instant::now())
    }

    pub(super) fn record_rate_limit_for_permit(
        &self,
        permit_gen: u64,
        retry_after: Option<Duration>,
    ) -> RateLimitStep {
        self.record_rate_limit_inner(Some(permit_gen), retry_after, Instant::now())
    }

    pub(super) fn record_burst_pressure(&self, permit_gen: u64) -> RateLimitStep {
        let now = Instant::now();
        let delay = {
            let mut guard = self.lock_state();
            guard.jitter_seq = guard.jitter_seq.wrapping_add(1);
            let exp = guard.consecutive_429s.min(3);
            let raw = exponential_backoff_with_jitter(exp, guard.jitter_seq);
            // Burst socket drops recover faster than explicit HTTP rate limits (200ms..4s).
            (raw / 4).clamp(Duration::from_millis(200), Duration::from_secs(4))
        };
        self.record_rate_limit_inner(Some(permit_gen), Some(delay), now)
    }

    pub(super) fn record_rate_limit_at(
        &self,
        retry_after: Option<Duration>,
        now: Instant,
    ) -> RateLimitStep {
        self.record_rate_limit_inner(None, retry_after, now)
    }

    fn record_rate_limit_inner(
        &self,
        permit_gen: Option<u64>,
        retry_after: Option<Duration>,
        now: Instant,
    ) -> RateLimitStep {
        let step = {
            let mut guard = self.lock_state();
            // Siblings from an earlier generation share a single halving; a fresh permit acquired
            // at the current generation always steps down even when Retry-After is 0.
            let within_debounce = match permit_gen {
                Some(gen) => gen < guard.generation,
                None => guard
                    .last_decrease_at
                    .is_some_and(|last| now.saturating_duration_since(last) < AIMD_MD_DEBOUNCE),
            };

            let backoff_exp = if within_debounce {
                guard.consecutive_429s.saturating_sub(1)
            } else {
                let prev_cwnd = guard.cwnd;
                let hit_ai_probe = guard.ai_probing && prev_cwnd > 1;
                if hit_ai_probe {
                    let learned = (prev_cwnd - 1).max(1);
                    guard.soft_cap = Some(guard.soft_cap.map_or(learned, |c| c.min(learned)));
                }
                guard.ai_probing = false;
                let next_cwnd = (prev_cwnd / 2).max(1).min(guard.effective_cap());
                guard.cwnd = next_cwnd;
                guard.generation = guard.generation.wrapping_add(1);
                guard.last_step_reduced = next_cwnd < prev_cwnd;
                guard.last_step_hit_ai_probe = hit_ai_probe;
                guard.last_decrease_at = Some(now);
                let exp = guard.consecutive_429s;
                guard.consecutive_429s = guard.consecutive_429s.saturating_add(1);
                exp
            };

            guard.clean_completions = 0;
            guard.clean_bytes_accum = 0;

            let delay = retry_after.unwrap_or_else(|| {
                guard.jitter_seq = guard.jitter_seq.wrapping_add(1);
                exponential_backoff_with_jitter(backoff_exp, guard.jitter_seq)
            });
            let retry_at = now + delay;
            guard.cooldown_until = Some(match guard.cooldown_until {
                Some(existing) => existing.max(retry_at),
                None => retry_at,
            });
            let ai_needed = guard.cwnd < guard.effective_cap();
            self.ai_active.store(ai_needed, Ordering::Release);
            RateLimitStep {
                stepped_down: guard.last_step_reduced,
                cwnd: guard.cwnd,
                hit_ai_probe: guard.last_step_hit_ai_probe,
            }
        };
        self.notify.notify_waiters();
        step
    }

    pub(super) fn record_clean_completion(&self) {
        if !self.ai_active.load(Ordering::Acquire) {
            return;
        }
        self.record_clean_completion_at(Instant::now());
    }

    pub(super) fn record_clean_completion_at(&self, now: Instant) {
        if !self.ai_active.load(Ordering::Acquire) {
            return;
        }
        let increased = {
            let mut guard = self.lock_state();
            if !Self::ai_eligible_locked(&mut guard, now) {
                return;
            }
            let inc = Self::advance_ai_locked(&mut guard);
            if guard.cwnd >= guard.effective_cap() {
                self.ai_active.store(false, Ordering::Release);
            }
            inc
        };
        if increased {
            self.notify.notify_waiters();
        }
    }

    pub(super) fn record_clean_bytes(&self, bytes: u64) {
        if bytes == 0 || !self.ai_active.load(Ordering::Acquire) {
            return;
        }
        self.record_clean_bytes_at(bytes, Instant::now());
    }

    pub(super) fn record_clean_bytes_at(&self, bytes: u64, now: Instant) {
        if bytes == 0 || !self.ai_active.load(Ordering::Acquire) {
            return;
        }
        let increased = {
            let mut guard = self.lock_state();
            if !Self::ai_eligible_locked(&mut guard, now) {
                return;
            }
            guard.clean_bytes_accum = guard.clean_bytes_accum.saturating_add(bytes);
            let mut any_inc = false;
            while guard.clean_bytes_accum >= AIMD_AI_CLEAN_BYTES {
                guard.clean_bytes_accum -= AIMD_AI_CLEAN_BYTES;
                if Self::advance_ai_locked(&mut guard) {
                    any_inc = true;
                }
            }
            if guard.cwnd >= guard.effective_cap() {
                guard.clean_bytes_accum = 0;
                self.ai_active.store(false, Ordering::Release);
            }
            any_inc
        };
        if increased {
            self.notify.notify_waiters();
        }
    }

    fn ai_eligible_locked(guard: &mut AimdState, now: Instant) -> bool {
        if let Some(until) = guard.cooldown_until {
            if until > now {
                return false;
            }
            guard.cooldown_until = None;
        }
        guard.consecutive_429s = 0;
        if let Some(last_dec) = guard.last_decrease_at {
            if now.saturating_duration_since(last_dec) < AIMD_AI_HOLDOFF {
                return false;
            }
        }
        true
    }

    fn advance_ai_locked(guard: &mut AimdState) -> bool {
        let cap = guard.effective_cap();
        if guard.cwnd >= cap {
            guard.clean_completions = 0;
            guard.ai_probing = false;
            return false;
        }
        guard.clean_completions += 1;
        if guard.clean_completions >= guard.cwnd {
            guard.clean_completions = 0;
            guard.cwnd = (guard.cwnd + 1).min(cap);
            guard.ai_probing = true;
            return true;
        }
        guard.ai_probing = false;
        false
    }
}

pub(super) fn build_initial_segments(
    total_size: Option<u64>,
    accept_ranges: bool,
    max_connections: u8,
    spawn_mode: SpawnMode,
) -> Vec<SegmentSnapshot> {
    let Some(size) = total_size else {
        return vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 0,
            completed: false,
        }];
    };

    if size == 0 {
        return Vec::new();
    }

    if !accept_ranges || max_connections <= 1 || spawn_mode == SpawnMode::OneByOne {
        return vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: size,
            completed: false,
        }];
    }

    let max_by_size = (size / MIN_INITIAL_SEGMENT_BYTES).max(1);
    let count = u64::from(max_connections).min(max_by_size).max(1);
    let base_chunk = size / count;
    let remainder = size % count;

    let mut segments = Vec::with_capacity(count as usize);
    let mut offset = 0u64;
    for i in 0..count {
        let extra = u64::from(i < remainder);
        let end = offset + base_chunk + extra;
        segments.push(SegmentSnapshot {
            segment_id: i as u32,
            start_byte: offset,
            written_byte: offset,
            end_byte: end,
            completed: false,
        });
        offset = end;
    }

    segments
}

pub(super) fn parse_content_range(header_value: &str) -> Option<(u64, u64, Option<u64>)> {
    let trimmed = header_value.trim();
    let (unit, rest) = trimmed.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range_part, total_part) = rest.trim_start().split_once('/')?;
    let (start_str, end_str) = range_part.trim().split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    if start > end {
        return None;
    }
    let total_trimmed = total_part.trim();
    let total = if total_trimmed == "*" {
        None
    } else {
        let parsed = total_trimmed.parse::<u64>().ok()?;
        if end >= parsed {
            return None;
        }
        Some(parsed)
    };
    Some((start, end, total))
}
