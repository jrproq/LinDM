use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ORIGIN, VARY,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rustdownload_core::{
    PairDecisionResponse, PairRequestBody, PairRequestResponse, PairStatusResponse,
    PairingOverviewResponse, PairingRequestedEvent, PendingPairingItem,
};

use crate::auth::{generate_hex_token, write_private_file};

use super::progress::publish_ws_event;
use super::{
    api_error, random_hex_16, ApiError, AppState, ControlWsEvent, PairingRequest, PairingState,
    WsEvent,
};

const MAX_PENDING_PAIRINGS: usize = 32;
const MAX_PENDING_PAIRINGS_PER_ORIGIN: usize = 2;
const PAIR_RATE_LIMIT_MAX: usize = 10;
const PAIR_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const MAX_CLIENT_NAME_CHARS: usize = 64;

fn extract_extension_origin(headers: &HeaderMap) -> Option<String> {
    let mut origins = headers.get_all(ORIGIN).iter();
    let (Some(first), None) = (origins.next(), origins.next()) else {
        return None;
    };
    let raw = first.to_str().ok()?.trim();
    let rest = raw
        .strip_prefix("chrome-extension://")
        .or_else(|| raw.strip_prefix("moz-extension://"))?;
    if rest.is_empty()
        || rest.len() > 64
        || !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(raw.to_string())
}

fn with_extension_cors(mut resp: Response, origin: &str) -> Response {
    if let Ok(val) = HeaderValue::from_str(origin) {
        resp.headers_mut().insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    resp.headers_mut().insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    resp.headers_mut().insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type"),
    );
    resp.headers_mut()
        .insert(VARY, HeaderValue::from_static("Origin"));
    resp
}

fn generate_pairing_id_and_code() -> anyhow::Result<(String, String)> {
    let request_id = random_hex_16()?;
    let mut code_bytes = [0u8; 4];
    getrandom::getrandom(&mut code_bytes)
        .map_err(|err| anyhow::anyhow!("failed to generate pairing code: {err}"))?;
    let code_num = u32::from_be_bytes(code_bytes) % 1_000_000;
    Ok((request_id, format!("{code_num:06}")))
}

pub(super) fn prune_expired_pairings(pairings: &mut HashMap<String, PairingRequest>, now: Instant) {
    pairings.retain(|_, entry| entry.expires_at > now);
}

pub(super) async fn pair_preflight(headers: HeaderMap) -> Response {
    let Some(origin) = extract_extension_origin(&headers) else {
        return api_error(StatusCode::FORBIDDEN, "extension Origin required");
    };
    with_extension_cors(StatusCode::NO_CONTENT.into_response(), &origin)
}

fn sanitize_client_name(raw: Option<String>, origin: &str) -> String {
    let cleaned: String = raw
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061C}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{FEFF}'
                )
        })
        .take(MAX_CLIENT_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        if origin.starts_with("moz-extension://") {
            "Firefox Extension".to_string()
        } else {
            "Chrome Extension".to_string()
        }
    } else {
        cleaned
    }
}

pub(super) async fn request_pairing(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(origin) = extract_extension_origin(&headers) else {
        return api_error(StatusCode::FORBIDDEN, "extension Origin required");
    };

    let parsed_body = if body.is_empty() {
        None
    } else {
        match serde_json::from_slice::<PairRequestBody>(&body) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                return with_extension_cors(
                    api_error(StatusCode::BAD_REQUEST, format!("invalid JSON body: {err}")),
                    &origin,
                );
            }
        }
    };
    let client_name = sanitize_client_name(parsed_body.and_then(|b| b.client_name), &origin);

    let now = Instant::now();
    let expires_at = now + state.pairing_ttl;
    let (request_id, code) = {
        let mut guard = state.lock_inner();
        while guard
            .pair_request_times
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= PAIR_RATE_LIMIT_WINDOW)
        {
            guard.pair_request_times.pop_front();
        }
        if guard.pair_request_times.len() >= PAIR_RATE_LIMIT_MAX {
            return with_extension_cors(
                api_error(StatusCode::TOO_MANY_REQUESTS, "pairing rate limit exceeded"),
                &origin,
            );
        }
        guard.pair_request_times.push_back(now);
        prune_expired_pairings(&mut guard.pairings, now);
        let origin_pending = guard
            .pairings
            .values()
            .filter(|entry| entry.origin == origin && entry.status == PairingState::Pending)
            .count();
        if origin_pending >= MAX_PENDING_PAIRINGS_PER_ORIGIN
            || guard.pairings.len() >= MAX_PENDING_PAIRINGS
        {
            return with_extension_cors(
                api_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many pending pairing requests",
                ),
                &origin,
            );
        }
        let (request_id, code) = match generate_pairing_id_and_code() {
            Ok(pair) => pair,
            Err(err) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        };
        guard.pairings.insert(
            request_id.clone(),
            PairingRequest {
                origin: origin.clone(),
                code: code.clone(),
                client_name: client_name.clone(),
                status: PairingState::Pending,
                expires_at,
            },
        );
        (request_id, code)
    };

    if state.events_tx.receiver_count() > 0 {
        publish_ws_event(
            &state,
            &WsEvent::PairingRequested(PairingRequestedEvent {
                kind: "pairing_requested".to_string(),
                request_id: request_id.clone(),
                code: code.clone(),
                client_name,
                origin: origin.clone(),
            }),
        );
    }

    with_extension_cors(
        (
            StatusCode::OK,
            Json(PairRequestResponse { request_id, code }),
        )
            .into_response(),
        &origin,
    )
}

pub(super) async fn pairing_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(request_id): AxumPath<String>,
) -> Response {
    let Some(ext_origin) = extract_extension_origin(&headers) else {
        return api_error(StatusCode::FORBIDDEN, "extension Origin required");
    };

    let now = Instant::now();
    let mut notify_pairing_changed = false;
    let outcome = {
        let mut guard = state.lock_inner();
        prune_expired_pairings(&mut guard.pairings, now);
        let ext_token = guard.extension_token.clone();
        let entry_result = match guard.pairings.get_mut(&request_id) {
            None => Ok(PairStatusResponse {
                status: "expired".to_string(),
                token: None,
            }),
            Some(entry) if entry.origin != ext_origin => {
                Err((StatusCode::FORBIDDEN, "origin mismatch for pairing request"))
            }
            Some(entry) => match entry.status {
                PairingState::Pending => Ok(PairStatusResponse {
                    status: "pending".to_string(),
                    token: None,
                }),
                PairingState::Denied => {
                    guard.pairings.remove(&request_id);
                    Ok(PairStatusResponse {
                        status: "denied".to_string(),
                        token: None,
                    })
                }
                PairingState::Approved => {
                    entry.status = PairingState::Consumed;
                    Ok(PairStatusResponse {
                        status: "approved".to_string(),
                        token: Some(ext_token),
                    })
                }
                PairingState::Consumed => {
                    Err((StatusCode::NOT_FOUND, "pairing request already consumed"))
                }
            },
        };
        if let Ok(ref resp) = entry_result {
            if resp.status == "approved" && !guard.extension_connected {
                guard.extension_connected = true;
                notify_pairing_changed = true;
            }
        }
        entry_result
    };

    if notify_pairing_changed {
        publish_ws_event(
            &state,
            &WsEvent::Control(ControlWsEvent {
                kind: "pairing_changed".to_string(),
            }),
        );
    }

    match outcome {
        Ok(resp) => with_extension_cors((StatusCode::OK, Json(resp)).into_response(), &ext_origin),
        Err((status, msg)) => with_extension_cors(api_error(status, msg), &ext_origin),
    }
}

pub(super) async fn list_pending_pairings(
    State(state): State<AppState>,
) -> Json<PairingOverviewResponse> {
    let now = Instant::now();
    let mut guard = state.lock_inner();
    prune_expired_pairings(&mut guard.pairings, now);
    let connected = guard.extension_connected;
    let mut pending: Vec<(Instant, PendingPairingItem)> = guard
        .pairings
        .iter()
        .filter(|(_, entry)| entry.status == PairingState::Pending)
        .map(|(id, entry)| {
            (
                entry.expires_at,
                PendingPairingItem {
                    request_id: id.clone(),
                    code: entry.code.clone(),
                    client_name: entry.client_name.clone(),
                    origin: entry.origin.clone(),
                },
            )
        })
        .collect();
    pending.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.request_id.cmp(&b.1.request_id))
    });
    Json(PairingOverviewResponse {
        connected,
        pending: pending.into_iter().map(|(_, item)| item).collect(),
    })
}

pub(super) async fn reset_pairing(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<PairingOverviewResponse>), ApiError> {
    let new_token = generate_hex_token().map_err(|err| ApiError::internal(err.to_string()))?;
    let token_path = state.extension_token_path.clone();
    let payload = format!("{new_token}\n").into_bytes();
    tokio::task::spawn_blocking(move || write_private_file(&token_path, &payload))
        .await
        .map_err(|err| ApiError::internal(format!("failed to rotate extension token: {err}")))?
        .map_err(|err| ApiError::internal(format!("failed to rotate extension token: {err}")))?;

    {
        let mut guard = state.lock_inner();
        guard.extension_token = new_token;
        guard.extension_connected = false;
        guard.pairings.clear();
    }

    publish_ws_event(
        &state,
        &WsEvent::Control(ControlWsEvent {
            kind: "pairing_changed".to_string(),
        }),
    );

    Ok((
        StatusCode::OK,
        Json(PairingOverviewResponse {
            connected: false,
            pending: Vec::new(),
        }),
    ))
}

pub(super) async fn approve_pairing(
    State(state): State<AppState>,
    AxumPath(request_id): AxumPath<String>,
) -> Result<(StatusCode, Json<PairDecisionResponse>), ApiError> {
    resolve_pairing(&state, request_id, PairingState::Approved, "approved")
}

pub(super) async fn deny_pairing(
    State(state): State<AppState>,
    AxumPath(request_id): AxumPath<String>,
) -> Result<(StatusCode, Json<PairDecisionResponse>), ApiError> {
    resolve_pairing(&state, request_id, PairingState::Denied, "denied")
}

fn resolve_pairing(
    state: &AppState,
    request_id: String,
    target_state: PairingState,
    status_label: &str,
) -> Result<(StatusCode, Json<PairDecisionResponse>), ApiError> {
    let now = Instant::now();
    {
        let mut guard = state.lock_inner();
        prune_expired_pairings(&mut guard.pairings, now);

        let Some(entry) = guard.pairings.get_mut(&request_id) else {
            return Err(ApiError::not_found("pairing request not found or expired"));
        };
        if entry.status != PairingState::Pending {
            return Err(ApiError::conflict("pairing request already resolved"));
        }
        entry.status = target_state;
    }

    publish_ws_event(
        state,
        &WsEvent::Control(ControlWsEvent {
            kind: "pairing_changed".to_string(),
        }),
    );

    Ok((
        StatusCode::OK,
        Json(PairDecisionResponse {
            request_id,
            status: status_label.to_string(),
        }),
    ))
}
