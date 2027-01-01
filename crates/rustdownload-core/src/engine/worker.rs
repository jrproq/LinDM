use std::fs::File;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::header::{CONTENT_RANGE, ETAG, LAST_MODIFIED};
use reqwest::{Client, Method, StatusCode};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::api::SegmentSnapshot;
use crate::config::Settings;
use crate::error::CoreError;
use crate::probe::{
    is_rate_limit_status, retry_after_from_headers, send_request_with_redirects, ProbeOptions,
    RedirectRequest, RequestHopError,
};

use super::segments::{parse_content_range, ChunkPlan, Coordinator, HostGate};
use super::{
    run_blocking, single_segment_snapshot, wait_for_cancel, DownloadThrottle, RunResult,
    MAX_RATE_LIMIT_RETRIES, MAX_SEGMENT_RETRIES, MAX_STEPDOWN_RETRIES, WRITE_BUFFER_BYTES,
};

pub(super) async fn flush_single_and_pause(
    file: &Arc<File>,
    write_buf: &mut Vec<u8>,
    offset: u64,
    total_size: Option<u64>,
) -> Result<RunResult, (CoreError, Vec<SegmentSnapshot>)> {
    let flushed = flush_write_buf(file, write_buf, offset)
        .await
        .map_err(|err| {
            (
                err,
                vec![single_segment_snapshot(offset, total_size, false)],
            )
        })?;
    let new_offset = offset + flushed as u64;
    Ok(RunResult::Paused {
        downloaded_bytes: new_offset,
        segments: vec![single_segment_snapshot(new_offset, total_size, false)],
    })
}

pub(super) async fn flush_single_progress(
    file: &Arc<File>,
    write_buf: &mut Vec<u8>,
    offset: &mut u64,
    total_size: Option<u64>,
    host_gate: &HostGate,
    publish: impl FnOnce(u64),
) -> Result<(), (CoreError, Vec<SegmentSnapshot>)> {
    let flushed = flush_write_buf(file, write_buf, *offset)
        .await
        .map_err(|err| {
            (
                err,
                vec![single_segment_snapshot(*offset, total_size, false)],
            )
        })?;
    if flushed > 0 {
        *offset += flushed as u64;
        host_gate.record_clean_bytes(flushed as u64);
        publish(*offset);
    }
    Ok(())
}

pub(super) struct WorkerShared {
    pub(super) client: Client,
    pub(super) settings: Settings,
    pub(super) options: ProbeOptions,
    pub(super) origin_url: String,
    pub(super) url: String,
    pub(super) expected_total_size: Option<u64>,
    pub(super) expected_etag: Option<String>,
    pub(super) expected_last_modified: Option<String>,
    pub(super) if_range: Option<String>,
    pub(super) file: Arc<File>,
    pub(super) coordinator: Arc<Coordinator>,
    pub(super) host_gate: Arc<HostGate>,
    pub(super) throttle: DownloadThrottle,
    pub(super) max_workers: AtomicUsize,
    pub(super) stall_timeout: Duration,
    pub(super) fallback_single_stream: AtomicBool,
}

pub(super) struct WorkerContext {
    pub(super) shared: Arc<WorkerShared>,
    pub(super) cancel_rx: watch::Receiver<bool>,
}

pub(super) fn spawn_segment_worker(
    workers: &mut JoinSet<Result<(), CoreError>>,
    mut ctx: WorkerContext,
    abort_tx: watch::Sender<bool>,
) {
    workers.spawn(async move {
        let mut write_buf = Vec::with_capacity(WRITE_BUFFER_BYTES);
        let mut rate_limit_retries = 0usize;
        let mut stepdown_retries = 0usize;

        loop {
            if *ctx.cancel_rx.borrow() || ctx.shared.coordinator.is_all_complete() {
                return Ok(());
            }

            let target_max = ctx.shared.max_workers.load(Ordering::Acquire).max(1);
            if ctx.shared.coordinator.active_workers() >= target_max {
                return Ok(());
            }

            let Some(permit) = ctx.shared.host_gate.acquire(&mut ctx.cancel_rx).await else {
                return Ok(());
            };

            let Some(segment_id) = ctx.shared.coordinator.acquire_work() else {
                drop(permit);
                return Ok(());
            };

            let outcome =
                download_segment_loop(&mut ctx, segment_id, permit.generation, &mut write_buf)
                    .await;
            let was_yielding = matches!(outcome, Ok(SegmentOutcome::Yielded));
            ctx.shared
                .coordinator
                .release_segment(segment_id, was_yielding);

            match outcome {
                Ok(SegmentOutcome::Finished) => {
                    rate_limit_retries = 0;
                    stepdown_retries = 0;
                    ctx.shared.host_gate.record_clean_completion();
                    drop(permit);
                    if ctx.shared.coordinator.is_all_complete() {
                        let _ = abort_tx.send(true);
                        return Ok(());
                    }
                }
                Ok(SegmentOutcome::Yielded) => {
                    drop(permit);
                    return Ok(());
                }
                Ok(SegmentOutcome::RateLimited {
                    retry_after,
                    at_floor,
                    from_ai_probe,
                    made_progress,
                }) => {
                    drop(permit);
                    if made_progress || from_ai_probe {
                        rate_limit_retries = 0;
                        stepdown_retries = 0;
                    } else if at_floor {
                        rate_limit_retries += 1;
                        if rate_limit_retries > MAX_RATE_LIMIT_RETRIES {
                            return Err(CoreError::RateLimited {
                                url: ctx.shared.url.clone(),
                                retry_after,
                                reason: format!(
                                    "exceeded {MAX_RATE_LIMIT_RETRIES} rate-limit retries at single-connection fallback"
                                ),
                            });
                        }
                    } else {
                        stepdown_retries += 1;
                        if stepdown_retries > MAX_STEPDOWN_RETRIES {
                            return Err(CoreError::RateLimited {
                                url: ctx.shared.url.clone(),
                                retry_after,
                                reason: format!(
                                    "exceeded {MAX_STEPDOWN_RETRIES} concurrency step-down retries"
                                ),
                            });
                        }
                    }
                }
                Ok(SegmentOutcome::Paused) => {
                    drop(permit);
                    return Ok(());
                }
                Ok(SegmentOutcome::FallbackSingleStream) => {
                    ctx.shared
                        .fallback_single_stream
                        .store(true, Ordering::Release);
                    let _ = abort_tx.send(true);
                    drop(permit);
                    return Ok(());
                }
                Err(err) => {
                    drop(permit);
                    return Err(err);
                }
            }
        }
    });
}

pub(super) enum SegmentOutcome {
    Finished,
    Paused,
    Yielded,
    FallbackSingleStream,
    RateLimited {
        retry_after: Option<Duration>,
        at_floor: bool,
        from_ai_probe: bool,
        made_progress: bool,
    },
}

enum ChunkLoopStop {
    Completed,
    RangeCapReached,
    Eof,
    StallTimeout,
    RetryableHttp(reqwest::Error),
    FatalHttp(reqwest::Error),
}

pub(super) async fn flush_write_buf(
    file: &Arc<File>,
    buf: &mut Vec<u8>,
    offset: u64,
) -> Result<usize, CoreError> {
    if buf.is_empty() {
        return Ok(0);
    }
    let data = std::mem::take(buf);
    let len = data.len();
    let write_file = Arc::clone(file);
    let (res, mut returned) = tokio::task::spawn_blocking(move || {
        let res = write_all_at(&write_file, &data, offset);
        (res, data)
    })
    .await
    .map_err(|err| CoreError::WorkerJoin(err.to_string()))?;
    returned.clear();
    *buf = returned;
    res?;
    Ok(len)
}

async fn flush_segment_buf(
    ctx: &WorkerContext,
    segment_id: u32,
    write_buf: &mut Vec<u8>,
    buf_offset: &mut Option<u64>,
) -> Result<bool, CoreError> {
    if write_buf.is_empty() {
        *buf_offset = None;
        return Ok(false);
    }
    let Some(offset) = buf_offset.take() else {
        write_buf.clear();
        return Ok(false);
    };
    let written = flush_write_buf(&ctx.shared.file, write_buf, offset).await?;
    let completed = ctx
        .shared
        .coordinator
        .commit_chunk_write(segment_id, written);
    ctx.shared.host_gate.record_clean_bytes(written as u64);
    Ok(completed)
}

pub(super) fn is_retryable_http_error(err: &reqwest::Error) -> bool {
    if err.is_timeout() || err.is_connect() || err.is_body() || err.is_request() {
        return true;
    }

    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            if matches!(
                io_err.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::TimedOut
            ) {
                return true;
            }
        }
        source = cause.source();
    }
    false
}

async fn wait_segment_retry_backoff(retries: usize, cancel_rx: &mut watch::Receiver<bool>) -> bool {
    let shift = retries.saturating_sub(1).min(3) as u32;
    let delay = Duration::from_millis(250u64.saturating_mul(1u64 << shift));
    tokio::select! {
        _ = tokio::time::sleep(delay) => false,
        _ = wait_for_cancel(cancel_rx) => true,
    }
}

pub(super) async fn download_segment_loop(
    ctx: &mut WorkerContext,
    segment_id: u32,
    permit_gen: u64,
    write_buf: &mut Vec<u8>,
) -> Result<SegmentOutcome, CoreError> {
    write_buf.clear();
    let mut retries = 0usize;
    let mut any_committed = false;

    loop {
        if *ctx.cancel_rx.borrow() {
            return Ok(SegmentOutcome::Paused);
        }

        let Some((written, end)) = ctx.shared.coordinator.current_segment_bounds(segment_id) else {
            return Ok(SegmentOutcome::Finished);
        };

        if written >= end {
            return Ok(SegmentOutcome::Finished);
        }

        let start_written = written;
        let range_header = format!("bytes={written}-{}", end - 1);

        let resp = tokio::select! {
            res = tokio::time::timeout(
                ctx.shared.stall_timeout,
                send_request_with_redirects(
                    &ctx.shared.client,
                    RedirectRequest {
                        method: Method::GET,
                        origin_url: &ctx.shared.origin_url,
                        initial_url: &ctx.shared.url,
                        range_header: Some(&range_header),
                        if_range: ctx.shared.if_range.as_deref(),
                    },
                    &ctx.shared.settings,
                    &ctx.shared.options,
                ),
            ) => {
                match res {
                    Ok(Ok(r)) => r,
                    Ok(Err(RequestHopError::Hard(err))) => return Err(err),
                    Ok(Err(RequestHopError::Transport(err))) if is_retryable_http_error(&err) => {
                        if ctx.shared.host_gate.in_flight() > 1 {
                            let step = ctx.shared.host_gate.record_burst_pressure(permit_gen);
                            return Ok(SegmentOutcome::RateLimited {
                                retry_after: None,
                                at_floor: step.cwnd == 1 && !step.stepped_down,
                                from_ai_probe: step.hit_ai_probe,
                                made_progress: any_committed,
                            });
                        }
                        retries += 1;
                        if retries > MAX_SEGMENT_RETRIES {
                            return Err(CoreError::from(err));
                        }
                        if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                            return Ok(SegmentOutcome::Paused);
                        }
                        continue;
                    }
                    Ok(Err(RequestHopError::Transport(err))) => return Err(CoreError::from(err)),
                    Err(_elapsed) => {
                        retries += 1;
                        if retries > MAX_SEGMENT_RETRIES {
                            return Err(CoreError::InvalidState(format!(
                                "segment {segment_id} timed out connecting after {MAX_SEGMENT_RETRIES} retries",
                            )));
                        }
                        if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                            return Ok(SegmentOutcome::Paused);
                        }
                        continue;
                    }
                }
            }
            _ = wait_for_cancel(&mut ctx.cancel_rx) => return Ok(SegmentOutcome::Paused),
        };

        let status = resp.status();
        if is_rate_limit_status(status) {
            let retry_after = retry_after_from_headers(resp.headers(), &ctx.shared.url)?;
            let step = ctx
                .shared
                .host_gate
                .record_rate_limit_for_permit(permit_gen, retry_after);
            return Ok(SegmentOutcome::RateLimited {
                retry_after,
                at_floor: step.cwnd == 1 && !step.stepped_down,
                from_ai_probe: step.hit_ai_probe,
                made_progress: any_committed,
            });
        }

        if status == StatusCode::OK {
            let actual_etag = resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let actual_lm = resp
                .headers()
                .get(LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let etag_changed = matches!(
                (&ctx.shared.expected_etag, &actual_etag),
                (Some(exp), Some(act)) if exp != act
            );
            let lm_changed = ctx.shared.expected_etag.is_none()
                && matches!(
                    (&ctx.shared.expected_last_modified, &actual_lm),
                    (Some(exp), Some(act)) if exp != act
                );
            let size_changed = matches!(
                (ctx.shared.expected_total_size, resp.content_length()),
                (Some(exp), Some(act)) if exp != act
            );
            if !etag_changed
                && !lm_changed
                && !size_changed
                && ctx.shared.coordinator.downloaded_bytes() == 0
            {
                return Ok(SegmentOutcome::FallbackSingleStream);
            }
            return Err(CoreError::ValidatorMismatch {
                expected: ctx
                    .shared
                    .if_range
                    .clone()
                    .unwrap_or_else(|| "206 Partial Content".to_string()),
                actual: actual_etag.or(actual_lm),
            });
        }

        if status != StatusCode::PARTIAL_CONTENT {
            return Err(CoreError::HttpStatus {
                url: ctx.shared.url.clone(),
                status: status.as_u16(),
            });
        }

        let content_range_raw = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                CoreError::InvalidState(
                    "206 Partial Content response missing Content-Range header".to_string(),
                )
            })?;
        let (cr_start, cr_end, cr_total) =
            parse_content_range(content_range_raw).ok_or_else(|| {
                CoreError::InvalidState(format!(
                    "malformed Content-Range header on 206 response: `{content_range_raw}`"
                ))
            })?;
        if cr_start != written {
            return Err(CoreError::InvalidState(format!(
                "Content-Range start {cr_start} does not match expected offset {written}"
            )));
        }
        let range_end_exclusive = cr_end.checked_add(1).ok_or_else(|| {
            CoreError::InvalidState(format!("Content-Range end overflow: {cr_end}"))
        })?;
        if let (Some(expected_total), Some(actual_total)) =
            (ctx.shared.expected_total_size, cr_total)
        {
            if actual_total != expected_total {
                return Err(CoreError::ValidatorMismatch {
                    expected: format!("Content-Range total {expected_total}"),
                    actual: Some(format!("Content-Range total {actual_total}")),
                });
            }
        }

        if let Some(ref expected) = ctx.shared.expected_etag {
            if let Some(actual) = resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
            {
                if actual != expected {
                    return Err(CoreError::ValidatorMismatch {
                        expected: expected.clone(),
                        actual: Some(actual.to_string()),
                    });
                }
            }
        } else if let Some(ref expected) = ctx.shared.expected_last_modified {
            if let Some(actual) = resp
                .headers()
                .get(LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if actual != expected {
                    return Err(CoreError::ValidatorMismatch {
                        expected: expected.clone(),
                        actual: Some(actual.to_string()),
                    });
                }
            }
        }

        let mut resp = resp;
        let mut buf_offset: Option<u64> = None;
        let mut seg_remaining = end.saturating_sub(written);
        let mut resp_remaining = range_end_exclusive.saturating_sub(written);
        let mut claimed_offset: u64 = 0;
        let mut claimed_rem: usize = 0;

        let stall_timeout = ctx.shared.stall_timeout;
        let reset_interval = (stall_timeout / 4).min(Duration::from_secs(1));
        let mut last_timeout_reset = Instant::now();
        let stall_sleep = tokio::time::sleep(stall_timeout);
        tokio::pin!(stall_sleep);

        let stop = loop {
            if *ctx.cancel_rx.borrow() {
                flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?;
                if claimed_rem > 0 {
                    ctx.shared.coordinator.rewind_cursor(segment_id);
                }
                return Ok(SegmentOutcome::Paused);
            }

            let target_max = ctx.shared.max_workers.load(Ordering::Acquire).max(1);
            if ctx.shared.coordinator.claim_yield_slot(target_max) {
                flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?;
                if claimed_rem > 0 {
                    ctx.shared.coordinator.rewind_cursor(segment_id);
                }
                return Ok(SegmentOutcome::Yielded);
            }

            if seg_remaining == 0 {
                break ChunkLoopStop::Completed;
            }
            if resp_remaining == 0 {
                break ChunkLoopStop::RangeCapReached;
            }

            let chunk_opt = tokio::select! {
                res = resp.chunk() => {
                    match res {
                        Ok(opt) => opt,
                        Err(err) if is_retryable_http_error(&err) => {
                            break ChunkLoopStop::RetryableHttp(err);
                        }
                        Err(err) => {
                            break ChunkLoopStop::FatalHttp(err);
                        }
                    }
                }
                _ = &mut stall_sleep => {
                    break ChunkLoopStop::StallTimeout;
                }
                _ = wait_for_cancel(&mut ctx.cancel_rx) => {
                    flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset)
                        .await?;
                    if claimed_rem > 0 {
                        ctx.shared.coordinator.rewind_cursor(segment_id);
                    }
                    return Ok(SegmentOutcome::Paused);
                }
            };

            let Some(chunk) = chunk_opt else {
                break ChunkLoopStop::Eof;
            };

            if chunk.is_empty() {
                continue;
            }

            let now = Instant::now();
            if now.saturating_duration_since(last_timeout_reset) >= reset_interval {
                stall_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::from_std(now + stall_timeout));
                last_timeout_reset = now;
            }

            let capped_chunk_len = (chunk.len() as u64).min(resp_remaining) as usize;
            let est_len = (capped_chunk_len as u64).min(seg_remaining) as usize;
            if !ctx
                .shared
                .throttle
                .acquire_or_cancel(est_len, &ctx.cancel_rx)
                .await
            {
                flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?;
                if claimed_rem > 0 {
                    ctx.shared.coordinator.rewind_cursor(segment_id);
                }
                return Ok(SegmentOutcome::Paused);
            }

            let mut chunk_pos = 0usize;
            let mut hit_completed = false;
            while chunk_pos < capped_chunk_len {
                if claimed_rem == 0 {
                    let want = WRITE_BUFFER_BYTES.max(capped_chunk_len - chunk_pos);
                    match ctx.shared.coordinator.claim_chunk_write(segment_id, want) {
                        ChunkPlan::Done => {
                            hit_completed = true;
                            break;
                        }
                        ChunkPlan::Write {
                            offset,
                            len,
                            remaining_after,
                        } => {
                            claimed_offset = offset;
                            claimed_rem = len;
                            seg_remaining = remaining_after.saturating_add(len as u64);
                        }
                    }
                }

                let take = (capped_chunk_len - chunk_pos).min(claimed_rem);
                let offset = claimed_offset;
                claimed_offset += take as u64;
                claimed_rem -= take;
                seg_remaining = seg_remaining.saturating_sub(take as u64);
                resp_remaining = resp_remaining.saturating_sub(take as u64);

                if !write_buf.is_empty()
                    && (write_buf.len() + take > WRITE_BUFFER_BYTES
                        || buf_offset.map(|b| b + write_buf.len() as u64) != Some(offset))
                    && flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?
                {
                    hit_completed = true;
                    break;
                }

                if write_buf.is_empty() && take >= WRITE_BUFFER_BYTES {
                    let file = Arc::clone(&ctx.shared.file);
                    let data: Bytes = chunk.slice(chunk_pos..chunk_pos + take);
                    run_blocking(move || {
                        write_all_at(&file, &data, offset).map_err(CoreError::from)
                    })
                    .await?;

                    let finished = ctx.shared.coordinator.commit_chunk_write(segment_id, take);
                    ctx.shared.host_gate.record_clean_bytes(take as u64);
                    if finished {
                        hit_completed = true;
                        break;
                    }
                } else {
                    if write_buf.is_empty() {
                        buf_offset = Some(offset);
                    }
                    write_buf.extend_from_slice(&chunk[chunk_pos..chunk_pos + take]);
                    if (write_buf.len() >= WRITE_BUFFER_BYTES
                        || seg_remaining == 0
                        || resp_remaining == 0)
                        && flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?
                    {
                        hit_completed = true;
                        break;
                    }
                }
                chunk_pos += take;
            }
            if hit_completed {
                break ChunkLoopStop::Completed;
            }
        };

        let flushed_complete =
            flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?;
        if claimed_rem > 0 {
            ctx.shared.coordinator.rewind_cursor(segment_id);
        }

        if flushed_complete {
            return Ok(SegmentOutcome::Finished);
        }

        let mut clean_range_cap = false;
        let mut made_attempt_progress = false;
        if let Some((now_written, now_end)) =
            ctx.shared.coordinator.current_segment_bounds(segment_id)
        {
            if now_written >= now_end {
                return Ok(SegmentOutcome::Finished);
            }
            if now_written > start_written {
                retries = 0;
                any_committed = true;
                made_attempt_progress = true;
            }
            if matches!(stop, ChunkLoopStop::RangeCapReached | ChunkLoopStop::Eof)
                && now_written == range_end_exclusive
                && now_written < now_end
            {
                clean_range_cap = true;
            }
        }
        if clean_range_cap {
            continue;
        }

        match stop {
            ChunkLoopStop::FatalHttp(err) => return Err(CoreError::from(err)),
            ChunkLoopStop::RetryableHttp(err) => {
                if !made_attempt_progress && ctx.shared.host_gate.in_flight() > 1 {
                    let step = ctx.shared.host_gate.record_burst_pressure(permit_gen);
                    return Ok(SegmentOutcome::RateLimited {
                        retry_after: None,
                        at_floor: step.cwnd == 1 && !step.stepped_down,
                        from_ai_probe: step.hit_ai_probe,
                        made_progress: any_committed,
                    });
                }
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::from(err));
                }
                if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                    return Ok(SegmentOutcome::Paused);
                }
            }
            ChunkLoopStop::StallTimeout => {
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::InvalidState(format!(
                        "segment {segment_id} stalled after {MAX_SEGMENT_RETRIES} retries",
                    )));
                }
                if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                    return Ok(SegmentOutcome::Paused);
                }
            }
            ChunkLoopStop::Eof | ChunkLoopStop::RangeCapReached => {
                if !made_attempt_progress && ctx.shared.host_gate.in_flight() > 1 {
                    let step = ctx.shared.host_gate.record_burst_pressure(permit_gen);
                    return Ok(SegmentOutcome::RateLimited {
                        retry_after: None,
                        at_floor: step.cwnd == 1 && !step.stepped_down,
                        from_ai_probe: step.hit_ai_probe,
                        made_progress: any_committed,
                    });
                }
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::InvalidState(format!(
                        "segment {segment_id} terminated prematurely after {MAX_SEGMENT_RETRIES} retries",
                    )));
                }
                if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                    return Ok(SegmentOutcome::Paused);
                }
            }
            ChunkLoopStop::Completed => return Ok(SegmentOutcome::Finished),
        }
    }
}

pub(super) fn handle_worker_join(
    joined: Result<Result<(), CoreError>, tokio::task::JoinError>,
    first_error: &mut Option<CoreError>,
    abort_tx: &watch::Sender<bool>,
) {
    match joined {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            if first_error.is_none() {
                *first_error = Some(err);
            }
        }
        Err(join_err) => {
            if first_error.is_none() {
                *first_error = Some(CoreError::WorkerJoin(join_err.to_string()));
            }
        }
    }
    if first_error.is_some() {
        let _ = abort_tx.send(true);
    }
}

#[cfg(unix)]
pub(super) fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(windows)]
pub(super) fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_write(buf, offset) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => {
                buf = &buf[n..];
                offset = offset.saturating_add(n as u64);
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(all(not(unix), not(windows)))]
pub(super) fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.write_all(buf)
}
