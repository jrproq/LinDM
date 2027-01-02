use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use rustdownload_core::{
    is_newer_version, parse_semver, validate_download_url, ProxyMode, ProxySettings, Settings,
    UpdateCheckResponse,
};
use serde::Deserialize;

use crate::auth::write_private_file;
use crate::autostart::{default_autostart_path, set_autostart_at, set_autostart_for_session};

use super::downloads::promote_queued;
use super::progress::publish_ws_event;
use super::{ApiError, AppState, ControlWsEvent, WsEvent};

const UPDATE_CHECK_COOLDOWN_SECS: i64 = 86_400;
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/jrproq/rustdownload/releases/latest";
pub(super) const GITHUB_RELEASES_LATEST_URL: &str =
    "https://github.com/jrproq/rustdownload/releases/latest";

pub(super) async fn get_settings(State(state): State<AppState>) -> Json<Settings> {
    Json(state.lock_inner().settings.clone())
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct UpdateCheckQuery {
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Deserialize)]
struct GitHubReleasePayload {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

fn current_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn extract_release_tag_from_location(location: &str) -> Option<&str> {
    let (_, after) = location.split_once("/releases/tag/")?;
    let tag = after.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag)
    }
}

fn build_update_http_client(
    proxy: &ProxySettings,
    redirect: reqwest::redirect::Policy,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(UPDATE_CHECK_TIMEOUT)
        .redirect(redirect);
    if proxy.mode != ProxyMode::None {
        if let Some(proxy_url) = proxy.proxy_url() {
            let mut req_proxy = reqwest::Proxy::all(&proxy_url)
                .map_err(|err| format!("failed to configure update check proxy: {err}"))?;
            if let Some(auth) = &proxy.auth {
                req_proxy = req_proxy.basic_auth(&auth.username, &auth.password);
            }
            builder = builder.proxy(req_proxy);
        }
    }
    builder
        .build()
        .map_err(|err| format!("failed to build HTTP client: {err}"))
}

enum UpdateMetadata {
    TouchTimestamp {
        checked_at: i64,
    },
    Replace {
        checked_at: i64,
        etag: Option<String>,
        latest_version: Option<String>,
        release_url: Option<String>,
    },
}

async fn persist_update_metadata(state: &AppState, metadata: UpdateMetadata) {
    let _write_lock = state.settings_write_lock.lock().await;
    let serialized = {
        let mut guard = state.lock_inner();
        match metadata {
            UpdateMetadata::TouchTimestamp { checked_at } => {
                guard.settings.general.last_update_check_ts = Some(checked_at);
            }
            UpdateMetadata::Replace {
                checked_at,
                etag,
                latest_version,
                release_url,
            } => {
                guard.settings.general.last_update_check_ts = Some(checked_at);
                guard.settings.general.last_update_etag = etag;
                guard.settings.general.last_known_latest_version = latest_version;
                guard.settings.general.last_known_release_url = release_url;
            }
        }
        serde_json::to_vec_pretty(&guard.settings)
    };

    match serialized {
        Ok(bytes) => {
            let settings_path = state.settings_path.clone();
            match tokio::task::spawn_blocking(move || write_private_file(&settings_path, &bytes))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    eprintln!("rustdownload-daemon: failed to persist update metadata: {err}");
                }
                Err(err) => {
                    eprintln!(
                        "rustdownload-daemon: update metadata persistence task failed: {err}"
                    );
                }
            }
        }
        Err(err) => {
            eprintln!("rustdownload-daemon: failed to serialize update metadata: {err}");
        }
    }
}

async fn fallback_check_release_redirect(
    fallback_url: &str,
    user_agent: &str,
    proxy: &ProxySettings,
) -> Result<(Option<String>, String), String> {
    let client = build_update_http_client(proxy, reqwest::redirect::Policy::none())?;

    let resp = client
        .head(fallback_url)
        .header(reqwest::header::USER_AGENT, user_agent)
        .send()
        .await
        .map_err(|err| format!("update check fallback failed: {err}"))?;

    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            format!(
                "update check fallback missing Location header (HTTP {})",
                resp.status()
            )
        })?;

    let tag = extract_release_tag_from_location(location).ok_or_else(|| {
        "update check fallback Location did not contain a release tag".to_string()
    })?;

    let latest_version = parse_semver(tag).map(|(maj, min, pat)| format!("{maj}.{min}.{pat}"));
    let release_url = if validate_download_url(location).is_ok() {
        location.to_string()
    } else {
        GITHUB_RELEASES_LATEST_URL.to_string()
    };
    Ok((latest_version, release_url))
}

fn build_update_check_response(
    current_version: String,
    latest_version: Option<String>,
    release_url: Option<String>,
    checked_at: i64,
    from_cache: bool,
) -> Json<UpdateCheckResponse> {
    let update_available = latest_version
        .as_deref()
        .is_some_and(|v| is_newer_version(&current_version, v));
    Json(UpdateCheckResponse {
        current_version,
        latest_version,
        update_available,
        release_url: release_url.unwrap_or_else(|| GITHUB_RELEASES_LATEST_URL.to_string()),
        checked_at,
        from_cache,
    })
}

pub(super) async fn check_updates(
    State(state): State<AppState>,
    Query(query): Query<UpdateCheckQuery>,
) -> Result<Json<UpdateCheckResponse>, ApiError> {
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let now_ts = current_unix_ts();

    let (last_ts, last_etag, last_version, last_url, proxy_settings) = {
        let guard = state.lock_inner();
        let g = &guard.settings.general;
        (
            g.last_update_check_ts,
            g.last_update_etag.clone(),
            g.last_known_latest_version.clone(),
            g.last_known_release_url.clone(),
            guard.settings.proxy.clone(),
        )
    };

    if !query.force {
        if let Some(ts) = last_ts {
            if now_ts >= ts && now_ts.saturating_sub(ts) < UPDATE_CHECK_COOLDOWN_SECS {
                return Ok(build_update_check_response(
                    current_version,
                    last_version,
                    last_url,
                    ts,
                    true,
                ));
            }
        }
    }

    let user_agent = format!("rustdownload/{current_version}");
    let client = build_update_http_client(&proxy_settings, reqwest::redirect::Policy::default())
        .map_err(ApiError::internal)?;

    let mut req = client
        .get(state.update_api_url.as_str())
        .header(reqwest::header::USER_AGENT, &user_agent)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json");
    if let Some(etag) = last_etag.as_deref().filter(|s| !s.trim().is_empty()) {
        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
    }

    let resp = req
        .send()
        .await
        .map_err(|err| ApiError::bad_gateway(format!("failed to check for updates: {err}")))?;

    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        persist_update_metadata(
            &state,
            UpdateMetadata::TouchTimestamp { checked_at: now_ts },
        )
        .await;
        return Ok(build_update_check_response(
            current_version,
            last_version,
            last_url,
            now_ts,
            true,
        ));
    }

    if resp.status() == reqwest::StatusCode::FORBIDDEN
        || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        let (latest_version, release_url) = fallback_check_release_redirect(
            state.update_fallback_url.as_str(),
            &user_agent,
            &proxy_settings,
        )
        .await
        .map_err(ApiError::bad_gateway)?;
        persist_update_metadata(
            &state,
            UpdateMetadata::Replace {
                checked_at: now_ts,
                etag: None,
                latest_version: latest_version.clone(),
                release_url: Some(release_url.clone()),
            },
        )
        .await;
        return Ok(build_update_check_response(
            current_version,
            latest_version,
            Some(release_url),
            now_ts,
            false,
        ));
    }

    if !resp.status().is_success() {
        return Err(ApiError::bad_gateway(format!(
            "GitHub Releases returned HTTP {}",
            resp.status().as_u16()
        )));
    }

    let next_etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let payload: GitHubReleasePayload = resp.json().await.map_err(|err| {
        ApiError::bad_gateway(format!("failed to parse GitHub Releases response: {err}"))
    })?;

    let latest_version = if payload.draft || payload.prerelease {
        None
    } else {
        parse_semver(&payload.tag_name).map(|(maj, min, pat)| format!("{maj}.{min}.{pat}"))
    };
    let release_url = payload
        .html_url
        .filter(|u| validate_download_url(u).is_ok())
        .unwrap_or_else(|| GITHUB_RELEASES_LATEST_URL.to_string());

    persist_update_metadata(
        &state,
        UpdateMetadata::Replace {
            checked_at: now_ts,
            etag: next_etag,
            latest_version: latest_version.clone(),
            release_url: Some(release_url.clone()),
        },
    )
    .await;

    Ok(build_update_check_response(
        current_version,
        latest_version,
        Some(release_url),
        now_ts,
        false,
    ))
}

pub(super) async fn update_settings(
    State(state): State<AppState>,
    Json(mut new_settings): Json<Settings>,
) -> Result<(StatusCode, Json<Settings>), ApiError> {
    new_settings.validate()?;

    let _write_lock = state.settings_write_lock.lock().await;
    let (prev_autostart, current_engine) = {
        let guard = state.lock_inner();
        let cur = &guard.settings.general;
        // Preserve daemon-managed update cache fields written concurrently while Settings was open.
        new_settings.general.last_update_check_ts = cur.last_update_check_ts;
        new_settings.general.last_update_etag = cur.last_update_etag.clone();
        new_settings.general.last_known_latest_version = cur.last_known_latest_version.clone();
        new_settings.general.last_known_release_url = cur.last_known_release_url.clone();
        (cur.autostart, guard.engine.clone())
    };
    let new_engine = current_engine.with_settings(new_settings.clone())?;
    let serialized = serde_json::to_vec_pretty(&new_settings)
        .map_err(|err| ApiError::internal(format!("failed to serialize settings: {err}")))?;

    let settings_path = state.settings_path.clone();
    let autostart_path = state.autostart_path.clone();
    let exec_path = state.exec_path.clone();
    let autostart_enabled = new_settings.general.autostart;

    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        if autostart_enabled != prev_autostart || autostart_enabled {
            if let Some(desktop_path) = autostart_path {
                let is_default = default_autostart_path()
                    .ok()
                    .is_some_and(|p| p == desktop_path);
                if is_default {
                    set_autostart_for_session(&desktop_path, autostart_enabled, &exec_path)?;
                } else {
                    set_autostart_at(&desktop_path, autostart_enabled, &exec_path)?;
                }
            }
        }
        write_private_file(&settings_path, &serialized)?;
        Ok(())
    })
    .await
    .map_err(|err| ApiError::internal(format!("failed to persist settings: {err}")))?
    .map_err(|err| ApiError::internal(format!("failed to persist settings: {err}")))?;

    {
        let mut guard = state.lock_inner();
        let limit = new_settings.general.bandwidth_limit_kbps;
        guard.engine.set_bandwidth_limit_kbps(limit);
        guard.engine = new_engine;
        guard.settings = new_settings.clone();
    }
    drop(_write_lock);

    publish_ws_event(
        &state,
        &WsEvent::Control(ControlWsEvent {
            kind: "settings_changed".to_string(),
        }),
    );
    promote_queued(&state);

    Ok((StatusCode::OK, Json(new_settings)))
}

pub(super) fn load_settings(path: &Path, fallback: Option<Settings>) -> anyhow::Result<Settings> {
    if path.exists() {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read settings from {}", path.display()))?;
        let mut parsed: Settings = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse settings JSON at {}", path.display()))?;
        if parsed.migrate_on_load() {
            if let Ok(serialized) = serde_json::to_vec_pretty(&parsed) {
                let _ = write_private_file(path, &serialized);
            }
        }
        return Ok(parsed);
    }
    let mut settings = fallback.unwrap_or_default();
    settings.migrate_on_load();
    Ok(settings)
}
