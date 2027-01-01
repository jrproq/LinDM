use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::header::ORIGIN;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rustdownload_core::{
    sum_segment_bytes, PairingRequestedEvent, PersistedDownload, PersistedStatus, ProgressFrame,
};
use tokio::sync::{broadcast, watch};

use super::pairing::prune_expired_pairings;
use super::{api_error, ActiveDownload, AppState, PairingRequest, PairingState, WsEvent};

const WS_MAX_MESSAGE_BYTES: usize = 4096;
const WS_MAX_FRAME_BYTES: usize = 4096;
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const EWMA_TAU_SECS: f64 = 2.0;
const EWMA_MIN_DT_SECS: f64 = 0.05;

pub(super) async fn events_ws(
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    State(state): State<AppState>,
) -> Response {
    if headers.contains_key(ORIGIN) {
        return api_error(
            StatusCode::FORBIDDEN,
            "Origin header not allowed on WebSocket endpoint",
        );
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    let rx = state.events_tx.subscribe();
    let shutdown_rx = state.shutdown_tx.subscribe();
    let pending_pairings = {
        let now = Instant::now();
        let mut guard = state.lock_inner();
        prune_expired_pairings(&mut guard.pairings, now);
        let mut pending: Vec<(Instant, String, &PairingRequest)> = guard
            .pairings
            .iter()
            .filter(|(_, entry)| entry.status == PairingState::Pending)
            .map(|(id, entry)| (entry.expires_at, id.clone(), entry))
            .collect();
        pending.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        pending
            .into_iter()
            .filter_map(|(_, request_id, entry)| {
                serde_json::to_string(&WsEvent::PairingRequested(PairingRequestedEvent {
                    kind: "pairing_requested".to_string(),
                    request_id,
                    code: entry.code.clone(),
                    client_name: entry.client_name.clone(),
                    origin: entry.origin.clone(),
                }))
                .ok()
            })
            .collect::<Vec<_>>()
    };
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| serve_ws(socket, rx, shutdown_rx, pending_pairings))
}

async fn send_ws_message(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(msg)).await,
        Ok(Ok(()))
    )
}

async fn wait_for_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    let _ = shutdown_rx.wait_for(|stop| *stop).await;
}

async fn serve_ws(
    mut socket: WebSocket,
    mut rx: broadcast::Receiver<Arc<str>>,
    mut shutdown_rx: watch::Receiver<bool>,
    pending_pairings: Vec<String>,
) {
    for payload in pending_pairings {
        if !send_ws_message(&mut socket, Message::Text(payload)).await {
            return;
        }
    }
    loop {
        tokio::select! {
            _ = wait_for_shutdown(&mut shutdown_rx) => {
                loop {
                    match rx.try_recv() {
                        Ok(payload) => {
                            if !send_ws_message(&mut socket, Message::Text(payload.to_string())).await {
                                break;
                            }
                        }
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(
                            broadcast::error::TryRecvError::Empty
                            | broadcast::error::TryRecvError::Closed,
                        ) => break,
                    }
                }
                let _ = send_ws_message(&mut socket, Message::Close(None)).await;
                break;
            }
            recv = rx.recv() => {
                match recv {
                    Ok(payload) => {
                        if !send_ws_message(&mut socket, Message::Text(payload.to_string())).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !send_ws_message(&mut socket, Message::Text("{\"type\":\"resync\"}".to_string())).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(data))) => {
                        if !send_ws_message(&mut socket, Message::Pong(data)).await {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

pub(super) fn publish_ws_event(state: &AppState, event: &WsEvent) {
    if state.events_tx.receiver_count() == 0 {
        return;
    }
    if let Ok(payload) = serde_json::to_string(event) {
        let _ = state.events_tx.send(Arc::<str>::from(payload));
    }
}

pub(super) fn emit_record_frame(
    state: &AppState,
    record: &PersistedDownload,
    status: &str,
    file_missing: bool,
) {
    if state.events_tx.receiver_count() == 0 {
        return;
    }
    let downloaded_bytes = if status == "completed" {
        record
            .total_size
            .unwrap_or_else(|| sum_segment_bytes(&record.segments))
    } else {
        sum_segment_bytes(&record.segments)
    };
    publish_ws_event(
        state,
        &WsEvent::Progress(ProgressFrame {
            download_id: record.id.clone(),
            status: status.to_string(),
            downloaded_bytes,
            total_bytes: record.total_size,
            total_speed_bps: 0,
            eta_seconds: None,
            segments: record.segments.clone(),
            last_error: if status == "failed" {
                record.last_error.clone()
            } else {
                None
            },
            file_missing,
            adaptive_concurrency_cap: None,
        }),
    );
}

pub(super) fn emit_status_frame(
    state: &AppState,
    record: &PersistedDownload,
    status: PersistedStatus,
) {
    emit_record_frame(state, record, status.as_str(), false);
}

fn update_ewma_speed(prev: Option<f64>, delta_bytes: u64, dt_secs: f64) -> (Option<f64>, u64) {
    let prev_bps = prev.map_or(0, |v| if v < 1.0 { 0 } else { v.round() as u64 });
    if !dt_secs.is_finite() || dt_secs < EWMA_MIN_DT_SECS {
        return (prev, prev_bps);
    }
    let inst_bps = delta_bytes as f64 / dt_secs;
    if !inst_bps.is_finite() {
        return (prev, prev_bps);
    }
    let next = match prev {
        None if delta_bytes == 0 => return (None, 0),
        None => inst_bps,
        Some(prev_ewma) => {
            let alpha = 1.0 - (-dt_secs / EWMA_TAU_SECS).exp();
            alpha * inst_bps + (1.0 - alpha) * prev_ewma
        }
    };
    if !next.is_finite() || next < 1.0 {
        (Some(0.0), 0)
    } else {
        (Some(next), next.round() as u64)
    }
}

pub(super) fn completion_speed_bps(
    last_speed_bps: u64,
    downloaded_bytes: u64,
    initial_bytes: u64,
    elapsed_secs: f64,
) -> u64 {
    if last_speed_bps > 0 {
        return last_speed_bps;
    }
    let session_bytes = downloaded_bytes.saturating_sub(initial_bytes);
    if elapsed_secs.is_finite() && elapsed_secs > 0.0 && session_bytes > 0 {
        let speed = session_bytes as f64 / elapsed_secs;
        if speed.is_finite() && speed >= 1.0 {
            return speed.round() as u64;
        }
    }
    0
}

impl ActiveDownload {
    fn sample_throughput(&mut self, downloaded_bytes: u64, now: Instant, elapsed: f64) {
        if elapsed >= EWMA_MIN_DT_SECS {
            let delta = downloaded_bytes.saturating_sub(self.last_bytes);
            let (ewma, speed_bps) = update_ewma_speed(self.ewma_speed_bps, delta, elapsed);
            self.ewma_speed_bps = ewma;
            self.last_speed_bps = speed_bps;
            self.last_bytes = downloaded_bytes;
            self.last_sample = now;
        }
    }
}

pub(super) fn emit_progress_tick(state: &AppState) {
    let has_subscribers = state.events_tx.receiver_count() > 0;

    let frames: Vec<ProgressFrame> = {
        let mut guard = state.lock_inner();
        if guard.active.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut out = if has_subscribers {
            Vec::with_capacity(guard.active.len())
        } else {
            Vec::new()
        };

        for (id, entry) in guard.active.iter_mut() {
            let elapsed = now.duration_since(entry.last_sample).as_secs_f64();
            if has_subscribers {
                let progress = entry.handle.progress();
                if progress.status != PersistedStatus::Downloading {
                    continue;
                }
                entry.sample_throughput(progress.downloaded_bytes, now, elapsed);
                let speed_bps = entry.last_speed_bps;
                let eta_seconds =
                    compute_eta(progress.downloaded_bytes, progress.total_bytes, speed_bps);

                out.push(ProgressFrame {
                    download_id: id.clone(),
                    status: if progress.verifying {
                        "verifying".to_string()
                    } else {
                        progress.status.as_str().to_string()
                    },
                    downloaded_bytes: progress.downloaded_bytes,
                    total_bytes: progress.total_bytes,
                    total_speed_bps: speed_bps,
                    eta_seconds,
                    segments: progress.segments,
                    last_error: None,
                    file_missing: false,
                    adaptive_concurrency_cap: progress.adaptive_concurrency_cap,
                });
            } else if elapsed >= EWMA_MIN_DT_SECS {
                entry.sample_throughput(entry.handle.downloaded_bytes(), now, elapsed);
            }
        }
        out
    };

    for frame in frames {
        publish_ws_event(state, &WsEvent::Progress(frame));
    }
}

fn compute_eta(downloaded: u64, total: Option<u64>, speed_bps: u64) -> Option<u64> {
    let total = total?;
    if downloaded >= total {
        return Some(0);
    }
    if speed_bps == 0 {
        return None;
    }
    Some((total - downloaded).div_ceil(speed_bps))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewma_speed_smooths_bursts_decays_to_zero_and_fixes_resume_fallback() {
        assert_eq!(update_ewma_speed(None, 0, 0.25), (None, 0));
        assert_eq!(update_ewma_speed(None, 500, 0.01), (None, 0));
        let (mut ewma, bps) = update_ewma_speed(None, 262_144, 0.25);
        assert_eq!(bps, 1_048_576);
        assert_eq!(update_ewma_speed(ewma, 999_999, 0.04).1, bps);

        for &(delta, dt) in &[(0u64, 0.25), (262_144, 0.25), (0, 0.25), (262_144, 0.25)] {
            let (next, speed) = update_ewma_speed(ewma, delta, dt);
            ewma = next;
            assert!(
                speed > 500_000,
                "burst/zero tick should stay smooth, got {speed}"
            );
        }

        let mut stalled = Some(100.0);
        for _ in 0..40 {
            stalled = update_ewma_speed(stalled, 0, 0.25).0;
        }
        let (clamped, speed) = update_ewma_speed(stalled, 0, 0.25);
        assert_eq!((clamped, speed), (Some(0.0), 0));
        assert_eq!(compute_eta(500, Some(1000), speed), None);

        assert_eq!(
            completion_speed_bps(0, 10_100_000, 10_000_000, 0.1),
            1_000_000
        );
        assert_eq!(completion_speed_bps(0, 10_000_000, 10_000_000, 0.1), 0);
        assert_eq!(
            completion_speed_bps(42_000, 10_100_000, 10_000_000, 0.1),
            42_000
        );
    }
}
