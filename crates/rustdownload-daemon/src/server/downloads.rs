use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use rustdownload_core::api::CancelDownloadRequest;
use rustdownload_core::engine::ExpectedChecksum;
use rustdownload_core::{
    same_origin, sum_segment_bytes, validate_download_url, CancelResponse, CoreError,
    CreateDownloadRequest, DownloadEngine, DownloadHandle, DownloadItem, DownloadOptions,
    DownloadOutcome, DownloadProgress, DownloadTaskSpec, PersistedDownload, PersistedStatus,
    ProgressFrame, StartAbort, UpdateDownloadUrlRequest,
};
use tokio::sync::watch;

use super::progress::{
    completion_speed_bps, emit_record_frame, emit_status_frame, publish_ws_event,
};
use super::{
    load_item_response, random_hex_16, run_store, ActiveDownload, ApiError, AppState, AuthScope,
    CancelGuard, RegisterOutcome, StartGuard, WsEvent,
};

const PAUSE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DOWNLOAD_HEADERS: usize = 32;
const MAX_DOWNLOAD_HEADER_NAME_BYTES: usize = 256;
const MAX_DOWNLOAD_HEADER_VALUE_BYTES: usize = 4096;

pub(super) async fn create_download(
    State(state): State<AppState>,
    Extension(scope): Extension<AuthScope>,
    Json(req): Json<CreateDownloadRequest>,
) -> Result<Response, ApiError> {
    let url = req.url.trim().to_string();
    validate_download_url(&url)?;
    let save_dir = match req
        .save_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if scope != AuthScope::Master {
                return Err(ApiError::forbidden(
                    "custom save_dir requires desktop authorization",
                ));
            }
            Some(rustdownload_core::validate_save_dir(raw)?)
        }
        None => None,
    };
    if req.headers.len() > MAX_DOWNLOAD_HEADERS {
        return Err(ApiError::bad_request(format!(
            "too many custom headers (max {MAX_DOWNLOAD_HEADERS})"
        )));
    }
    for (name, value) in &req.headers {
        if name.len() > MAX_DOWNLOAD_HEADER_NAME_BYTES
            || value.len() > MAX_DOWNLOAD_HEADER_VALUE_BYTES
        {
            return Err(ApiError::bad_request(
                "custom header name or value exceeds size limit",
            ));
        }
    }
    let checksum = req
        .checksum
        .as_deref()
        .map(ExpectedChecksum::parse)
        .transpose()?
        .map(|c| c.to_canonical());

    let download_id = random_hex_16()
        .map(|hex| format!("dl-{hex}"))
        .map_err(|err| ApiError::internal(err.to_string()))?;

    let (engine, start_slot) = {
        let mut guard = state.lock_inner();
        let cap = usize::from(guard.settings.general.max_concurrent_downloads);
        let start_slot = (guard.active.len() + guard.starting.len() < cap).then(|| {
            let abort_rx = guard.begin_starting(&download_id);
            (
                StartGuard::new(state.inner.clone(), download_id.clone()),
                abort_rx,
            )
        });
        (guard.engine.clone(), start_slot)
    };

    let extra_headers: BTreeMap<String, String> = req
        .headers
        .into_iter()
        .filter(|(name, _)| !rustdownload_core::is_ignored_custom_header(name))
        .collect();
    let spec = DownloadTaskSpec {
        id: Some(download_id.clone()),
        url,
        filename: req.filename,
        user_agent: req.user_agent,
        referer: req.referer,
        cookies: req.cookies,
        headers: extra_headers.clone(),
        category: req.category,
        save_dir,
        bandwidth_limit_kbps: None,
        max_connections: None,
        proxy: None,
        open_folder_on_complete: false,
        checksum,
    };

    let Some((start_guard, abort_rx)) = start_slot else {
        let record = engine.enqueue_record(spec).await?;
        {
            let mut guard = state.lock_inner();
            if !extra_headers.is_empty() {
                guard.extra_headers.insert(record.id.clone(), extra_headers);
            }
            if !guard.queue.iter().any(|q| q == &record.id) {
                guard.queue.push_back(record.id.clone());
            }
        }
        emit_status_frame(&state, &record, PersistedStatus::Queued);
        promote_queued(&state);
        return Ok((
            StatusCode::CREATED,
            Json(build_download_item(&state, record, None, false)),
        )
            .into_response());
    };

    let (handle, join_handle) = match engine.start_download_with_abort(spec, abort_rx).await {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            drop(start_guard);
            promote_queued(&state);
            return Err(ApiError::not_found("download was cancelled"));
        }
        Err(err) => {
            drop(start_guard);
            promote_queued(&state);
            return Err(ApiError::from(err));
        }
    };

    if !extra_headers.is_empty() {
        state
            .lock_inner()
            .extra_headers
            .insert(download_id.clone(), extra_headers);
    }

    finish_started_download(
        &state,
        &download_id,
        StatusCode::CREATED,
        handle,
        join_handle,
        start_guard,
    )
    .await
}

#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct ListDownloadsQuery {
    #[serde(default)]
    active_only: bool,
}

pub(super) async fn list_downloads(
    State(state): State<AppState>,
    Extension(scope): Extension<AuthScope>,
    Query(query): Query<ListDownloadsQuery>,
) -> Result<Json<Vec<DownloadItem>>, ApiError> {
    let active_only = query.active_only;
    let records = run_store(&state.store, move |store| {
        let rows = if active_only {
            store.list_active_downloads()?
        } else {
            store.list_downloads()?
        };
        Ok(rows
            .into_iter()
            .map(|rec| {
                let file_missing =
                    rec.status == PersistedStatus::Completed && !rec.dest_path.is_file();
                (rec, file_missing)
            })
            .collect::<Vec<_>>())
    })
    .await?;

    let items: Vec<DownloadItem> = {
        let guard = state.lock_inner();
        records
            .into_iter()
            .map(|(rec, file_missing)| {
                let (live, speed_bps) = match guard.active.get(&rec.id) {
                    Some(a) => (Some(a.handle.progress()), a.last_speed_bps),
                    None => (None, 0),
                };
                let mut item = merge_download_item(rec, live, speed_bps, file_missing);
                if scope != AuthScope::Master {
                    if let Some(proxy) = &mut item.options.proxy {
                        proxy.auth = None;
                    }
                }
                item
            })
            .collect()
    };

    Ok(Json(items))
}

pub(super) async fn pause_download(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<DownloadItem>), ApiError> {
    let (active_pair, was_queued, starting_done_rx) = {
        let mut guard = state.lock_inner();
        let active = guard
            .active
            .get(&id)
            .map(|a| (a.handle.clone(), a.done_rx.clone()));
        let before = guard.queue.len();
        guard.queue.retain(|q| q != &id);
        let starting_done = if guard.starting.contains(&id) {
            guard.paused_starting.entry(id.clone()).or_insert(false);
            guard.starting_controls.get(&id).map(|ctrl| {
                let _ = ctrl.abort_tx.send_if_modified(|v| {
                    if *v == StartAbort::None {
                        *v = StartAbort::Pause;
                        true
                    } else {
                        false
                    }
                });
                ctrl.done_rx.clone()
            })
        } else {
            None
        };
        (active, guard.queue.len() < before, starting_done)
    };

    let was_starting = starting_done_rx.is_some();
    let was_active = active_pair.is_some();
    if let Some((handle, mut done_rx)) = active_pair {
        handle.pause();
        let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, done_rx.wait_for(|done| *done)).await;
    }
    if let Some(mut done_rx) = starting_done_rx {
        let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, done_rx.wait_for(|done| *done)).await;
    }

    let id_for_load = id.clone();
    let (record, to_paused, file_missing) = run_store(&state.store, move |store| {
        let mut record = store.load_download(&id_for_load)?;
        let to_paused = !was_active
            && record.status != PersistedStatus::Completed
            && (was_queued || was_starting || record.status == PersistedStatus::Queued);
        if to_paused {
            store.save_segments_and_status(&id_for_load, PersistedStatus::Paused, &[])?;
            record.status = PersistedStatus::Paused;
        }
        let file_missing =
            record.status == PersistedStatus::Completed && !record.dest_path.is_file();
        Ok((record, to_paused, file_missing))
    })
    .await?;

    if to_paused {
        emit_status_frame(&state, &record, PersistedStatus::Paused);
        if was_starting {
            let mut guard = state.lock_inner();
            if let Some(emitted) = guard.paused_starting.get_mut(&id) {
                *emitted = true;
            }
        }
    }
    let item = build_download_item(&state, record, None, file_missing);
    Ok((StatusCode::OK, Json(item)))
}

pub(super) async fn resume_download(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let (pre_live, pre_queued, mut start_guard, abort_rx) = {
        let mut guard = state.lock_inner();
        if let Some(live) = guard.active.get(&id).map(|a| a.handle.progress()) {
            (Some(live), false, None, None)
        } else if guard.starting.contains(&id) {
            return Err(ApiError::conflict("download is already resuming"));
        } else if guard.queue.iter().any(|q| q == &id) {
            (None, true, None, None)
        } else {
            let abort_rx = guard.begin_starting(&id);
            (
                None,
                false,
                Some(StartGuard::new(state.inner.clone(), id.clone())),
                Some(abort_rx),
            )
        }
    };
    if pre_live.is_some() || pre_queued {
        return load_item_response(&state, &id, StatusCode::OK, pre_live).await;
    }
    let Some(mut start_guard) = start_guard.take() else {
        return Err(ApiError::internal("missing start guard"));
    };
    let Some(abort_rx) = abort_rx else {
        return Err(ApiError::internal("missing start abort receiver"));
    };

    let id_check = id.clone();
    let (existing_rec, existing_missing) = run_store(&state.store, move |store| {
        let rec = store.load_download(&id_check)?;
        let missing = rec.status == PersistedStatus::Completed && !rec.dest_path.is_file();
        Ok((rec, missing))
    })
    .await?;
    if existing_rec.status == PersistedStatus::Completed {
        drop(start_guard);
        return Ok((
            StatusCode::OK,
            Json(build_download_item(
                &state,
                existing_rec,
                None,
                existing_missing,
            )),
        )
            .into_response());
    }

    enum ResumeDecision {
        Cancelled,
        Paused,
        Start(Box<(DownloadEngine, Option<DownloadTaskSpec>)>),
        Enqueue,
    }

    let decision = {
        let guard = state.lock_inner();
        if guard.cancelled_starting.contains(&id) {
            ResumeDecision::Cancelled
        } else if guard.paused_starting.contains_key(&id) {
            ResumeDecision::Paused
        } else if guard.active.len() + guard.starting.len()
            <= usize::from(guard.settings.general.max_concurrent_downloads)
        {
            // `id` is already counted in `guard.starting`, so `<= cap` means a slot is available.
            ResumeDecision::Start(Box::new((
                guard.engine.clone(),
                guard.override_spec_for(&id),
            )))
        } else {
            ResumeDecision::Enqueue
        }
    };

    let (engine, override_spec) = match decision {
        ResumeDecision::Cancelled => {
            drop(start_guard);
            return Err(ApiError::not_found("download was cancelled"));
        }
        ResumeDecision::Paused => {
            drop(start_guard);
            return load_item_response(&state, &id, StatusCode::OK, None).await;
        }
        ResumeDecision::Start(boxed) => *boxed,
        ResumeDecision::Enqueue => {
            let id_q = id.clone();
            let (record, file_missing) = run_store(&state.store, move |store| {
                let mut rec = store.load_download(&id_q)?;
                if rec.status != PersistedStatus::Completed {
                    store.save_segments_and_status(&id_q, PersistedStatus::Queued, &[])?;
                    rec.status = PersistedStatus::Queued;
                }
                let missing = rec.status == PersistedStatus::Completed && !rec.dest_path.is_file();
                Ok((rec, missing))
            })
            .await?;
            if record.status != PersistedStatus::Completed {
                enum EnqueueResult {
                    Cancelled,
                    Paused,
                    Queued,
                }
                let enq = {
                    let mut guard = state.lock_inner();
                    if guard.cancelled_starting.contains(&id) {
                        EnqueueResult::Cancelled
                    } else if guard.paused_starting.contains_key(&id) {
                        EnqueueResult::Paused
                    } else {
                        guard.finish_starting(&id);
                        start_guard.disarm();
                        if !guard.active.contains_key(&id) && !guard.queue.iter().any(|q| q == &id)
                        {
                            guard.queue.push_back(id.clone());
                        }
                        EnqueueResult::Queued
                    }
                };
                match enq {
                    EnqueueResult::Cancelled => {
                        drop(start_guard);
                        return Err(ApiError::not_found("download was cancelled"));
                    }
                    EnqueueResult::Paused => {
                        drop(start_guard);
                        return load_item_response(&state, &id, StatusCode::OK, None).await;
                    }
                    EnqueueResult::Queued => {
                        emit_status_frame(&state, &record, PersistedStatus::Queued);
                        promote_queued(&state);
                    }
                }
            } else {
                drop(start_guard);
            }
            return Ok((
                StatusCode::OK,
                Json(build_download_item(&state, record, None, file_missing)),
            )
                .into_response());
        }
    };

    match start_persisted_download(&state, &id, engine, override_spec, start_guard, abort_rx)
        .await?
    {
        StartPersistedOutcome::Active(handle) => {
            load_item_response(&state, &id, StatusCode::OK, Some(handle.progress())).await
        }
        StartPersistedOutcome::Paused => {
            load_item_response(&state, &id, StatusCode::OK, None).await
        }
        StartPersistedOutcome::Cancelled => Err(ApiError::not_found("download was cancelled")),
    }
}

pub(super) async fn cancel_download(
    State(state): State<AppState>,
    Extension(scope): Extension<AuthScope>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Result<(StatusCode, Json<CancelResponse>), ApiError> {
    let delete_file = if body.is_empty() {
        false
    } else {
        serde_json::from_slice::<CancelDownloadRequest>(&body)
            .map_err(|err| ApiError::bad_request(format!("invalid JSON body: {err}")))?
            .delete_file
    };
    if delete_file && scope != AuthScope::Master {
        return Err(ApiError::forbidden(
            "master token required to delete files from disk",
        ));
    }
    let (active_pair, starting_done_rx, _cancel_guard) = {
        let mut guard = state.lock_inner();
        guard.cancelling.insert(id.clone());
        let cancel_guard = CancelGuard::new(state.inner.clone(), id.clone());
        guard.queue.retain(|q| q != &id);
        let starting_done = if guard.starting.contains(&id) {
            guard.cancelled_starting.insert(id.clone());
            guard.starting_controls.get(&id).map(|ctrl| {
                let _ = ctrl.abort_tx.send(StartAbort::Cancel);
                ctrl.done_rx.clone()
            })
        } else {
            None
        };
        let active = guard
            .active
            .get(&id)
            .map(|a| (a.handle.clone(), a.done_rx.clone()));
        (active, starting_done, cancel_guard)
    };

    let was_starting = starting_done_rx.is_some();
    if let Some((handle, mut done_rx)) = active_pair {
        handle.pause();
        let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, done_rx.wait_for(|done| *done)).await;
    }
    if let Some(mut done_rx) = starting_done_rx {
        let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, done_rx.wait_for(|done| *done)).await;
    }

    let id_for_cancel = id.clone();
    let cancelled = run_store(&state.store, move |store| {
        match store.load_download(&id_for_cancel) {
            Ok(rec) => {
                let _ = remove_file_if_exists(&rec.part_path);
                let deleted = if delete_file && rec.status == PersistedStatus::Completed {
                    remove_completed_regular_file(&rec.dest_path)?
                } else {
                    false
                };
                let _ = store.delete_download(&id_for_cancel)?;
                Ok(Some((rec, deleted)))
            }
            Err(CoreError::DownloadNotFound(_)) if was_starting => Ok(None),
            Err(err) => Err(err),
        }
    })
    .await?;

    {
        let mut guard = state.lock_inner();
        guard.active.remove(&id);
        guard.queue.retain(|q| q != &id);
        guard.extra_headers.remove(&id);
    }

    promote_queued(&state);
    let deleted_from_disk = if let Some((record, deleted)) = cancelled {
        emit_record_frame(&state, &record, "cancelled", false);
        deleted
    } else {
        false
    };

    Ok((
        StatusCode::OK,
        Json(CancelResponse {
            id,
            status: "cancelled".to_string(),
            deleted_from_disk,
        }),
    ))
}

pub(super) async fn delete_download_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<DownloadItem>), ApiError> {
    let id_for_delete = id.clone();
    let (record, file_missing) = run_store(&state.store, move |store| {
        let rec = store.load_download(&id_for_delete)?;
        if rec.status != PersistedStatus::Completed {
            return Err(CoreError::InvalidState(
                "only completed download files can be deleted while keeping history".to_string(),
            ));
        }
        let _ = remove_completed_regular_file(&rec.dest_path)?;
        let missing = !rec.dest_path.is_file();
        Ok((rec, missing))
    })
    .await?;

    emit_record_frame(&state, &record, "completed", file_missing);
    let item = build_download_item(&state, record, None, file_missing);
    Ok((StatusCode::OK, Json(item)))
}

pub(super) async fn update_download_url(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateDownloadUrlRequest>,
) -> Result<(StatusCode, Json<DownloadItem>), ApiError> {
    let trimmed = req.url.trim().to_string();
    validate_download_url(&trimmed)?;
    let _edit_guard = {
        let mut guard = state.lock_inner();
        if guard.active.contains_key(&id)
            || guard.starting.contains(&id)
            || guard.queue.iter().any(|q| q == &id)
        {
            return Err(ApiError::conflict(
                "URL cannot be edited while download is active or queued",
            ));
        }
        let _abort_rx = guard.begin_starting(&id);
        StartGuard::new(state.inner.clone(), id.clone())
    };
    let id_owned = id.clone();
    let trimmed_for_store = trimmed.clone();
    let (old_url, record) = run_store(&state.store, move |store| {
        let old_url = store.load_download(&id_owned)?.url;
        let updated = store.update_download_url(&id_owned, &trimmed_for_store)?;
        Ok((old_url, updated))
    })
    .await?;
    if !same_origin(&old_url, &trimmed) {
        state.lock_inner().extra_headers.remove(&id);
    }
    let item = build_download_item(&state, record, None, false);
    Ok((StatusCode::OK, Json(item)))
}

pub(super) async fn update_download_options(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<DownloadOptions>,
) -> Result<(StatusCode, Json<DownloadItem>), ApiError> {
    let normalized = req.normalized();
    normalized.validate()?;

    let id_for_store = id.clone();
    let opts_for_store = normalized.clone();
    let (record, file_missing) = run_store(&state.store, move |store| {
        let updated = store.update_download_options(&id_for_store, &opts_for_store)?;
        let missing = updated.status == PersistedStatus::Completed && !updated.dest_path.is_file();
        Ok((updated, missing))
    })
    .await?;

    let live = {
        let guard = state.lock_inner();
        let eff_conns = normalized
            .max_connections
            .unwrap_or(guard.settings.general.max_connections);
        if let Some(active) = guard.active.get(&id) {
            active
                .handle
                .set_bandwidth_limit_kbps(normalized.bandwidth_limit_kbps.unwrap_or(0));
            active.handle.set_max_connections(eff_conns);
            Some(active.handle.progress())
        } else {
            None
        }
    };

    let item = build_download_item(&state, record, live, file_missing);
    Ok((StatusCode::OK, Json(item)))
}

enum StartPersistedOutcome {
    Active(DownloadHandle),
    Paused,
    Cancelled,
}

async fn finish_started_download(
    state: &AppState,
    id: &str,
    status: StatusCode,
    handle: DownloadHandle,
    join_handle: tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
    start_guard: StartGuard,
) -> Result<Response, ApiError> {
    let outcome = register_active_or_abort(state, handle.clone(), join_handle, start_guard).await;
    match outcome {
        RegisterOutcome::Active => {
            load_item_response(state, id, status, Some(handle.progress())).await
        }
        RegisterOutcome::Paused => {
            promote_queued(state);
            load_item_response(state, id, status, None).await
        }
        RegisterOutcome::Cancelled => {
            promote_queued(state);
            Err(ApiError::not_found("download was cancelled"))
        }
    }
}

async fn start_persisted_download(
    state: &AppState,
    id: &str,
    engine: DownloadEngine,
    override_spec: Option<DownloadTaskSpec>,
    start_guard: StartGuard,
    abort_rx: watch::Receiver<StartAbort>,
) -> Result<StartPersistedOutcome, CoreError> {
    match engine
        .start_persisted_with_abort(id, override_spec, abort_rx)
        .await
    {
        Ok(Some((handle, join_handle))) => {
            let outcome =
                register_active_or_abort(state, handle.clone(), join_handle, start_guard).await;
            match outcome {
                RegisterOutcome::Active => Ok(StartPersistedOutcome::Active(handle)),
                RegisterOutcome::Paused => {
                    promote_queued(state);
                    Ok(StartPersistedOutcome::Paused)
                }
                RegisterOutcome::Cancelled => {
                    promote_queued(state);
                    Ok(StartPersistedOutcome::Cancelled)
                }
            }
        }
        Ok(None) => {
            let cancelled = {
                let mut guard = state.lock_inner();
                let is_cancelled = guard.cancelled_starting.contains(id);
                if is_cancelled {
                    guard.extra_headers.remove(id);
                }
                is_cancelled
            };
            drop(start_guard);
            promote_queued(state);
            if cancelled {
                Ok(StartPersistedOutcome::Cancelled)
            } else {
                Ok(StartPersistedOutcome::Paused)
            }
        }
        Err(err) => {
            let (cancelled, paused_emitted) = {
                let mut guard = state.lock_inner();
                let is_cancelled = guard.cancelled_starting.remove(id);
                if is_cancelled {
                    guard.extra_headers.remove(id);
                }
                (is_cancelled, guard.paused_starting.remove(id))
            };
            if let Some(already_emitted) = paused_emitted {
                if !cancelled && !already_emitted {
                    let (store, id_pause) = (state.store.clone(), id.to_string());
                    let paused_rec = tokio::task::spawn_blocking(move || {
                        let mut rec = store.load_download(&id_pause)?;
                        if rec.status != PersistedStatus::Completed {
                            store.save_segments_and_status(
                                &id_pause,
                                PersistedStatus::Paused,
                                &[],
                            )?;
                            rec.status = PersistedStatus::Paused;
                        }
                        Ok::<PersistedDownload, CoreError>(rec)
                    })
                    .await;
                    if let Ok(Ok(rec)) = paused_rec {
                        emit_status_frame(state, &rec, rec.status);
                    }
                }
            } else if !cancelled {
                let (store, id_fail, err_msg) =
                    (state.store.clone(), id.to_string(), err.to_string());
                let failed = tokio::task::spawn_blocking(move || {
                    let mut rec = store.load_download(&id_fail)?;
                    store.save_failed_download(&id_fail, &[], &err_msg)?;
                    rec.last_error = Some(err_msg);
                    Ok::<PersistedDownload, CoreError>(rec)
                })
                .await;
                if let Ok(Ok(rec)) = failed {
                    emit_status_frame(state, &rec, PersistedStatus::Failed);
                }
            }
            drop(start_guard);
            promote_queued(state);
            Err(err)
        }
    }
}

pub(super) fn promote_queued(state: &AppState) {
    let to_start = {
        let mut guard = state.lock_inner();
        let cap = usize::from(guard.settings.general.max_concurrent_downloads);
        let mut batch = Vec::new();
        while guard.active.len() + guard.starting.len() < cap {
            let Some(next_id) = guard.queue.pop_front() else {
                break;
            };
            if guard.active.contains_key(&next_id) || guard.starting.contains(&next_id) {
                continue;
            }
            let abort_rx = guard.begin_starting(&next_id);
            let spec = guard.override_spec_for(&next_id);
            batch.push((
                next_id.clone(),
                guard.engine.clone(),
                spec,
                StartGuard::new(state.inner.clone(), next_id),
                abort_rx,
            ));
        }
        batch
    };

    for (id, engine, override_spec, start_guard, abort_rx) in to_start {
        let state_clone = state.clone();
        tokio::spawn(async move {
            let _ = start_persisted_download(
                &state_clone,
                &id,
                engine,
                override_spec,
                start_guard,
                abort_rx,
            )
            .await;
        });
    }
}

async fn register_active_or_abort(
    state: &AppState,
    handle: DownloadHandle,
    join_handle: tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
    mut start_guard: StartGuard,
) -> RegisterOutcome {
    let id = handle.download_id().to_string();
    let initial = handle.progress();
    let now = Instant::now();
    let (done_tx, done_rx) = watch::channel(false);

    // Keep `id` in `starting` (and `start_guard` armed) across async cleanup so concurrent
    // resume calls cannot launch a second worker on the same `.part` file.
    let outcome = {
        let mut guard = state.lock_inner();
        if guard.cancelled_starting.contains(&id) {
            RegisterOutcome::Cancelled
        } else if guard.paused_starting.contains_key(&id) {
            RegisterOutcome::Paused
        } else {
            guard.finish_starting(&id);
            start_guard.disarm();
            guard.active.insert(
                id.clone(),
                ActiveDownload {
                    handle: handle.clone(),
                    done_rx,
                    started_at: now,
                    initial_bytes: initial.downloaded_bytes,
                    last_bytes: initial.downloaded_bytes,
                    last_sample: now,
                    ewma_speed_bps: None,
                    last_speed_bps: 0,
                },
            );
            RegisterOutcome::Active
        }
    };

    if outcome == RegisterOutcome::Cancelled {
        handle.pause();
        let _ = join_handle.await;
        let store = state.store.clone();
        let id_del = id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(rec) = store.load_download(&id_del) {
                let _ = remove_file_if_exists(&rec.part_path);
            }
            let _ = store.delete_download(&id_del);
        })
        .await;
        drop(start_guard);
        return RegisterOutcome::Cancelled;
    }

    if outcome == RegisterOutcome::Paused {
        handle.pause();
        let _ = join_handle.await;
        if state.lock_inner().cancelled_starting.contains(&id) {
            let store = state.store.clone();
            let id_del = id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(rec) = store.load_download(&id_del) {
                    let _ = remove_file_if_exists(&rec.part_path);
                }
                let _ = store.delete_download(&id_del);
            })
            .await;
            drop(start_guard);
            return RegisterOutcome::Cancelled;
        }
        let store = state.store.clone();
        let id_for_pause = id.clone();
        let paused_record = tokio::task::spawn_blocking(move || {
            let mut rec = store.load_download(&id_for_pause)?;
            if rec.status != PersistedStatus::Completed {
                store.save_segments_and_status(&id_for_pause, PersistedStatus::Paused, &[])?;
                rec.status = PersistedStatus::Paused;
            }
            Ok::<PersistedDownload, CoreError>(rec)
        })
        .await;
        let already_emitted = state
            .lock_inner()
            .paused_starting
            .get(&id)
            .copied()
            .unwrap_or(false);
        if let Ok(Ok(rec)) = paused_record {
            if rec.status == PersistedStatus::Completed || !already_emitted {
                emit_status_frame(state, &rec, rec.status);
            }
        }
        drop(start_guard);
        return RegisterOutcome::Paused;
    }

    state.active_notify.notify_one();

    let watcher_state = state.clone();
    tokio::spawn(async move {
        let outcome = join_handle.await;
        let has_subscribers = watcher_state.events_tx.receiver_count() > 0;
        let (status, last_error) = match outcome {
            Ok(Ok(DownloadOutcome::Completed(_))) => (PersistedStatus::Completed, None),
            Ok(Ok(DownloadOutcome::Paused(_))) => (PersistedStatus::Paused, None),
            Ok(Err(err)) => (PersistedStatus::Failed, Some(err.to_string())),
            Err(err) => {
                let err_msg = format!("download worker task failed: {err}");
                let store = watcher_state.store.clone();
                let id_fail = id.clone();
                let msg_db = err_msg.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(rec) = store.load_download(&id_fail) {
                        if rec.status == PersistedStatus::Downloading {
                            let _ = store.save_failed_download(&id_fail, &rec.segments, &msg_db);
                        }
                    }
                })
                .await;
                (PersistedStatus::Failed, Some(err_msg))
            }
        };

        let (removed, is_cancelling) = {
            let mut guard = watcher_state.lock_inner();
            let cancelling = guard.cancelling.contains(&id);
            if status == PersistedStatus::Completed || cancelling {
                guard.extra_headers.remove(&id);
            }
            (guard.active.remove(&id), cancelling)
        };

        if has_subscribers && !is_cancelling {
            let progress = handle.progress();
            let total_speed_bps = match removed {
                Some(entry) => completion_speed_bps(
                    entry.last_speed_bps,
                    progress.downloaded_bytes,
                    entry.initial_bytes,
                    entry.started_at.elapsed().as_secs_f64(),
                ),
                None => 0,
            };

            let eta_seconds = if status == PersistedStatus::Completed {
                Some(0)
            } else {
                None
            };

            publish_ws_event(
                &watcher_state,
                &WsEvent::Progress(ProgressFrame {
                    download_id: id,
                    status: status.as_str().to_string(),
                    downloaded_bytes: progress.downloaded_bytes,
                    total_bytes: progress.total_bytes,
                    total_speed_bps,
                    eta_seconds,
                    segments: progress.segments,
                    last_error,
                    file_missing: false,
                    adaptive_concurrency_cap: progress.adaptive_concurrency_cap,
                }),
            );
        }

        promote_queued(&watcher_state);
        let _ = done_tx.send(true);
    });
    RegisterOutcome::Active
}

pub(super) async fn pause_all_active(state: &AppState) {
    let receivers: Vec<watch::Receiver<bool>> = {
        let mut guard = state.lock_inner();

        guard.queue.clear();
        let starting_ids: Vec<String> = guard.starting.iter().cloned().collect();
        let mut rxs: Vec<watch::Receiver<bool>> = Vec::new();
        for id in starting_ids {
            guard.paused_starting.entry(id.clone()).or_insert(false);
            if let Some(ctrl) = guard.starting_controls.get(&id) {
                let _ = ctrl.abort_tx.send_if_modified(|v| {
                    if *v == StartAbort::None {
                        *v = StartAbort::Pause;
                        true
                    } else {
                        false
                    }
                });
                rxs.push(ctrl.done_rx.clone());
            }
        }
        rxs.extend(guard.active.values().map(|entry| {
            entry.handle.pause();
            entry.done_rx.clone()
        }));
        rxs
    };

    let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, async move {
        for mut done_rx in receivers {
            let _ = done_rx.wait_for(|done| *done).await;
        }
        while !state.lock_inner().starting.is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
}

pub(super) fn build_download_item(
    state: &AppState,
    record: PersistedDownload,
    live: Option<DownloadProgress>,
    file_missing: bool,
) -> DownloadItem {
    let speed_bps = state
        .lock_inner()
        .active
        .get(&record.id)
        .map_or(0, |a| a.last_speed_bps);
    merge_download_item(record, live, speed_bps, file_missing)
}

fn merge_download_item(
    record: PersistedDownload,
    live: Option<DownloadProgress>,
    speed_bps: u64,
    file_missing: bool,
) -> DownloadItem {
    let (
        status,
        downloaded_bytes,
        total_bytes,
        speed_bps,
        active_workers,
        segments,
        last_error,
        adaptive_concurrency_cap,
    ) = match live {
        Some(progress) => {
            let segments = if progress.segments.is_empty() {
                record.segments
            } else {
                progress.segments
            };
            let last_error = if progress.status == PersistedStatus::Failed {
                record.last_error
            } else {
                None
            };
            (
                progress.status,
                progress.downloaded_bytes,
                progress.total_bytes.or(record.total_size),
                speed_bps,
                progress.active_workers,
                segments,
                last_error,
                progress.adaptive_concurrency_cap,
            )
        }
        None => {
            let downloaded_bytes = if record.status == PersistedStatus::Completed {
                record
                    .total_size
                    .unwrap_or_else(|| sum_segment_bytes(&record.segments))
            } else {
                sum_segment_bytes(&record.segments)
            };
            (
                record.status,
                downloaded_bytes,
                record.total_size,
                0,
                0,
                record.segments,
                record.last_error,
                None,
            )
        }
    };
    let temp_path =
        if status == PersistedStatus::Completed || record.part_path.as_os_str().is_empty() {
            None
        } else {
            Some(record.part_path)
        };
    let file_missing = status == PersistedStatus::Completed && file_missing;
    DownloadItem {
        id: record.id,
        url: record.url,
        filename: record.filename,
        dest_path: record.dest_path,
        category: record.category,
        referer: record.referer,
        resumable: record.accept_ranges,
        temp_path,
        created_at: record.created_at,
        updated_at: record.updated_at,
        status,
        downloaded_bytes,
        total_bytes,
        speed_bps,
        active_workers,
        segments,
        last_error,
        file_missing,
        options: record.options,
        adaptive_concurrency_cap,
    }
}

fn remove_file_if_exists(path: &Path) -> std::io::Result<()> {
    match rustdownload_core::retry_transient_fs(|| fs::remove_file(path)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn remove_completed_regular_file(path: &Path) -> Result<bool, CoreError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(CoreError::Io(err)),
    };
    if !meta.file_type().is_file() {
        return Ok(false);
    }
    match rustdownload_core::retry_transient_fs(|| fs::remove_file(path)) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(CoreError::Io(err)),
    }
}
