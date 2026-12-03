use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

use picstome_sync_core::atomic::write_bytes;
use picstome_sync_core::config::Store;
use picstome_sync_core::covers::CoverCache;
use picstome_sync_core::error::ErrorPayload;
use picstome_sync_core::ignored::GalleryIgnores;
use picstome_sync_core::localfiles::{
    is_edited_gallery_folder_name, scan_local_photos, MAX_PHOTO_BYTES,
};
use picstome_sync_core::mock::MockServer;
use picstome_sync_core::model::{
    AppState as AppStateView, AuthState, ConfigView, CreatedGallery, FavoritePhoto, GalleryEntry,
    GalleryPage, GallerySummary, GalleryView, Progress, RawMode, SyncErrorItem, SyncReport,
    DEFAULT_API_BASE,
};
use picstome_sync_core::plan::{
    apply_sync, child_gallery_name, create_edited_galleries, plan_sync, EditedFolderProposal,
    PlanSelection, PlannedSync, SyncPlan,
};
use picstome_sync_core::sanitize::{sanitize_file_names, sanitize_gallery_id};
use picstome_sync_core::sync::{
    adopt_local_changes, folder_exists, mark_favorites_rated, mark_ratings_applied,
    rating_plan_from_snapshot, SyncOptions,
};
use picstome_sync_core::ApiClient;

use crate::auth;
use crate::rate::{self, RateResult};
use crate::strings;

pub struct AppState {
    pub store: Store,
    pub api: tokio::sync::RwLock<ApiClient>,
    pub mock: AtomicBool,
    pub lang: String,
    pub token_store: auth::TokenStore,
    pub app_version: String,
    pub build_profile: String,
    pub exiftool: Option<PathBuf>,
    pub auth_nonce: std::sync::Mutex<Option<String>>,
    pending_link: std::sync::Mutex<Option<String>>,
    last_link: std::sync::Mutex<Option<(String, Instant)>>,
    frontend_ready: AtomicBool,
    /// Serialises every command that rewrites gallery state (snapshot,
    /// fingerprint cache, ignore list) or the files in a gallery folder.
    /// Two of them interleaving, e.g. a sync started from a deep link while
    /// another one runs, would overwrite each other's snapshot.
    gallery_ops: tokio::sync::Mutex<()>,
    /// Reviews waiting for Apply, one per gallery. Applying or discarding
    /// removes it; a new review replaces it.
    reviews: std::sync::Mutex<std::collections::HashMap<String, PlannedSync>>,
    pub _mock_server: std::sync::Mutex<Option<MockServer>>,
}

/// Proof that the caller holds [`AppState::gallery_ops`].
pub type GalleryOpsGuard<'a> = tokio::sync::MutexGuard<'a, ()>;

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Store,
        api: ApiClient,
        mock: bool,
        token_store: auth::TokenStore,
        app_version: String,
        build_profile: String,
        exiftool: Option<PathBuf>,
        mock_server: Option<MockServer>,
    ) -> Self {
        Self {
            store,
            api: tokio::sync::RwLock::new(api),
            mock: AtomicBool::new(mock),
            lang: strings::language(),
            token_store,
            app_version,
            build_profile,
            exiftool,
            auth_nonce: std::sync::Mutex::new(None),
            pending_link: std::sync::Mutex::new(None),
            last_link: std::sync::Mutex::new(None),
            frontend_ready: AtomicBool::new(false),
            gallery_ops: tokio::sync::Mutex::new(()),
            reviews: std::sync::Mutex::new(std::collections::HashMap::new()),
            _mock_server: std::sync::Mutex::new(mock_server),
        }
    }

    /// Start an operation that must not overlap a sync. Fails immediately
    /// instead of queueing: a second sync request while one runs is a
    /// double-click or a repeated deep link, never something to replay later.
    pub fn try_gallery_ops(&self) -> Result<GalleryOpsGuard<'_>, ErrorPayload> {
        self.gallery_ops.try_lock().map_err(|_| sync_in_progress())
    }

    /// Wait for the running operation (if any) and then run exclusively.
    /// Used by short follow-up actions such as applying ratings.
    pub async fn gallery_ops(&self) -> GalleryOpsGuard<'_> {
        self.gallery_ops.lock().await
    }

    pub async fn api(&self) -> ApiClient {
        self.api.read().await.clone()
    }

    pub async fn replace_api(&self, api: ApiClient) {
        *self.api.write().await = api;
    }

    pub fn is_mock(&self) -> bool {
        self.mock.load(Ordering::Relaxed)
    }

    pub fn set_mock(&self, value: bool) {
        self.mock.store(value, Ordering::Relaxed);
    }

    pub fn frontend_is_ready(&self) -> bool {
        self.frontend_ready.load(Ordering::SeqCst)
    }

    pub fn defer_link(&self, raw: &str) {
        *self
            .pending_link
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(raw.to_string());
    }

    pub fn mark_frontend_ready(&self) -> Option<String> {
        self.frontend_ready.store(true, Ordering::SeqCst);
        self.pending_link
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    pub fn mark_frontend_closed(&self) {
        self.frontend_ready.store(false, Ordering::SeqCst);
    }

    pub fn should_process_link(&self, raw: &str) -> bool {
        let now = Instant::now();
        let mut last = self
            .last_link
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((previous, at)) = last.as_ref() {
            if previous == raw && now.duration_since(*at) < Duration::from_secs(2) {
                return false;
            }
        }
        *last = Some((raw.to_string(), now));
        true
    }

    /// Drop a pending review (folder changed, RAW choice changed, unlinked).
    /// Returns whether there was one.
    pub fn forget_review(&self, gallery_id: &str) -> bool {
        self.reviews
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(gallery_id)
            .is_some()
    }

    /// Drop every pending review (logout, API target change): they were
    /// computed against an account that is no longer signed in.
    pub fn clear_reviews(&self) {
        self.reviews
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

pub fn api_base_from_env() -> String {
    std::env::var("PICSTOME_API_BASE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_API_BASE.to_string())
}

pub fn exiftool_path(app: &AppHandle) -> Option<PathBuf> {
    let binary = if cfg!(windows) {
        "exiftool.exe"
    } else {
        "exiftool"
    };

    let mut candidates = Vec::new();
    if let Ok(dir) = app.path().resource_dir() {
        candidates.push(dir.join("resources").join(binary));
        candidates.push(dir.join(binary));
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        candidates.push(
            Path::new(manifest_dir)
                .join("..")
                .join("resources")
                .join(binary),
        );
    }

    candidates.into_iter().find(|path| path.is_file())
}

pub async fn build_state(state: &AppState) -> AppStateView {
    let config = state.store.load_config();
    let api = state.api().await;
    let connected = api.has_token().await;
    let email = if state.is_mock() && connected {
        Some("desktop@picstome.test".to_string())
    } else {
        config.account_email.clone()
    };
    let name = if state.is_mock() && connected {
        Some("Picstome Sync Demo".to_string())
    } else {
        config
            .account_name
            .clone()
            .or_else(|| config.account_email.clone())
    };

    let galleries = state
        .store
        .load_index()
        .into_iter()
        .map(|entry| {
            let (photo_count, local_bytes) = state
                .store
                .load_snapshot(&entry.gallery_id)
                .map(|snapshot| {
                    if snapshot.local_photo_count == 0 && snapshot.local_bytes == 0 {
                        let local: Vec<_> = snapshot
                            .files
                            .iter()
                            .filter(|file| file.local_present)
                            .collect();
                        (
                            local.len() as u64,
                            local
                                .iter()
                                .filter_map(|file| file.local_size.or(file.size))
                                .sum(),
                        )
                    } else {
                        (snapshot.local_photo_count, snapshot.local_bytes)
                    }
                })
                .unwrap_or((0, 0));
            GalleryView {
                exists: folder_exists(&entry.local_path),
                attention: gallery_attention(&state.store, &entry.gallery_id),
                entry,
                photo_count,
                local_bytes,
            }
        })
        .collect();

    AppStateView {
        lang: state.lang.clone(),
        strings: strings::strings(&state.lang),
        config: ConfigView {
            api_base: api.base_url().to_string(),
            api_kind: picstome_sync_core::model::api_kind(api.base_url(), state.is_mock())
                .to_string(),
            photos_dir: config.photos_dir.filter(|dir| folder_exists(dir)),
            last_rating: match config.last_rating.as_deref() {
                Some("2") => "2",
                Some("3") => "3",
                Some("4") => "4",
                Some("5") => "5",
                _ => "1",
            }
            .to_string(),
            app_version: state.app_version.clone(),
            build_profile: state.build_profile.clone(),
        },
        mock: state.is_mock(),
        auth: AuthState {
            connected,
            email,
            name,
            account_email: config.account_email.clone(),
        },
        galleries,
    }
}

async fn emit_state(app: &AppHandle, state: &AppState) {
    let view = build_state(state).await;
    let _ = app.emit("app-state", view);
}

fn gallery_web_url(base: &str, web_url: Option<&str>) -> String {
    match web_url.map(str::trim) {
        Some(url) if url.starts_with("https://") || url.starts_with("http://") => url.to_string(),
        _ => format!("{}/galleries", base.trim_end_matches('/')),
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn command_error(message: impl Into<String>, code: &str) -> ErrorPayload {
    ErrorPayload {
        message: message.into(),
        code: code.to_string(),
        status: 0,
    }
}

fn invalid_gallery() -> ErrorPayload {
    command_error("Invalid gallery", "invalid_gallery")
}

fn folder_missing() -> ErrorPayload {
    command_error("Folder not found", "folder_missing")
}

fn not_linked() -> ErrorPayload {
    command_error("Gallery is not linked", "not_linked")
}

fn sync_in_progress() -> ErrorPayload {
    command_error(
        "A sync is already running; wait for it to finish",
        "sync_in_progress",
    )
}

const LOG_MAX_BYTES: u64 = 512 * 1024;
const LOG_KEEP_LINES: usize = 500;

fn logs_dir(store: &Store) -> std::path::PathBuf {
    store.root().join("logs")
}

fn gallery_log_path(store: &Store, gallery_id: &str) -> std::path::PathBuf {
    logs_dir(store).join(format!("{gallery_id}.log"))
}

fn legacy_log_path(store: &Store) -> std::path::PathBuf {
    store.root().join("sync.log")
}

fn write_log_file(path: &std::path::Path, lines: &[String]) -> std::io::Result<()> {
    let mut data = String::new();
    for line in lines {
        data.push_str(line);
        data.push('\n');
    }
    write_bytes(path, data.as_bytes())
}

fn rotate_log_if_needed(path: &std::path::Path) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    if metadata.len() <= LOG_MAX_BYTES {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(LOG_KEEP_LINES);
    let lines: Vec<String> = all[start..]
        .iter()
        .map(|line| (*line).to_string())
        .collect();
    let _ = write_log_file(path, &lines);
}

fn append_log_line(path: std::path::PathBuf, entry: serde_json::Value) {
    append_raw_log_lines(&path, &[entry.to_string()]);
}

fn append_rating_log(
    store: &Store,
    gallery_id: Option<&str>,
    rating: &str,
    result: &RateResult,
    source: &str,
) {
    let entry = json!({
        "kind": "rating",
        "at": now_millis(),
        "galleryId": gallery_id,
        "rating": rating,
        "source": source,
        "rated": result.rated,
        "notFound": result.not_found,
        "errors": result.errors,
        "files": result.details.iter().map(|detail| json!({
            "name": detail.name,
            "file": detail.file,
            "status": detail.status,
            "message": detail.msg,
        })).collect::<Vec<_>>(),
    });
    let path = match gallery_id {
        Some(id) => gallery_log_path(store, id),
        None => logs_dir(store).join("_unlinked.log"),
    };
    append_log_line(path, entry);
}

fn append_sync_log(store: &Store, report: &SyncReport) {
    let entry = json!({
        "kind": "sync",
        "at": now_millis(),
        "galleryId": report.gallery_id,
        "counts": report.counts,
        "uploaded": report.uploaded.iter().map(|item| json!({
            "filename": item.filename,
            "versionNumber": item.version_number,
            "reason": item.reason,
            "size": item.size,
        })).collect::<Vec<_>>(),
        "downloaded": report.downloaded.iter().map(|item| item.filename.clone()).collect::<Vec<_>>(),
        "localDeletedProposed": report.proposals.delete_remote.iter().map(|item| json!({
            "id": item.id,
            "filename": item.filename,
        })).collect::<Vec<_>>(),
        "remoteDeleted": report.remote_deleted.iter().map(|item| json!({
            "id": item.id,
            "filename": item.filename,
            "relativePath": item.relative_path,
        })).collect::<Vec<_>>(),
        "conflicts": report.conflicts.iter().map(|item| json!({
            "filename": item.local.filename,
            "remoteFilename": item.remote.filename,
        })).collect::<Vec<_>>(),
        "errors": report.errors.iter().map(|item| item.message.clone()).collect::<Vec<_>>(),
        "errorItems": report.errors.iter().map(|item| json!({
            "filename": item.filename,
            "path": item.path,
            "message": item.message,
        })).collect::<Vec<_>>(),
        "warnings": report.warnings.iter().map(|item| json!({
            "kind": item.kind,
            "filename": item.filename,
            "preferred": item.preferred,
            "path": item.path,
            "message": item.message,
        })).collect::<Vec<_>>(),
        "ignoredLocal": report.ignored_local,
        "ignoredRemote": report.ignored_remote,
        "timings": report.timings,
        "scanStats": report.scan_stats,
        "planId": report.plan_id,
        "deletedRemote": report.deleted_remote,
        "remoteDeletedResolved": report.remote_deleted_resolved,
        "skippedChanged": report.skipped_changed,
        "uploadedRaw": report.uploaded_raw.iter().map(|item| item.filename.clone()).collect::<Vec<_>>(),
        "trashedLocal": report.trashed_local.iter().map(|item| json!({
            "filename": item.filename,
            "location": item.location,
            "trashPath": item.trash_path,
        })).collect::<Vec<_>>(),
    });
    append_log_line(gallery_log_path(store, &report.gallery_id), entry);
}

fn append_sync_error_log(store: &Store, gallery_id: &str, message: &str) {
    let entry = json!({
        "kind": "sync_error",
        "at": now_millis(),
        "galleryId": gallery_id,
        "message": message,
    });
    append_log_line(gallery_log_path(store, gallery_id), entry);
}

/// Bytes read from the end of a gallery log to find its latest sync outcome.
/// One sync entry is a single line; a huge first sync can exceed this, and
/// the whole file is read then.
const LOG_TAIL_BYTES: u64 = 256 * 1024;

/// The last lines of a log, newest first, without reading the whole file.
fn tail_log_entries(path: &std::path::Path) -> Vec<serde_json::Value> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    let mut text = String::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_string(&mut text).is_err() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.lines().collect();
    // The first line of a tail read may be cut in half.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let entries: Vec<serde_json::Value> = lines
        .iter()
        .rev()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    if entries.is_empty() && start > 0 {
        return read_log_entries(path, usize::MAX)
            .into_iter()
            .rev()
            .collect();
    }
    entries
}

/// What the latest apply of a gallery left for the photographer: files that
/// failed and files that changed after the review. `None` when it went fine,
/// when the photographer dismissed it, or when nothing was applied yet.
fn gallery_attention(store: &Store, gallery_id: &str) -> Option<serde_json::Value> {
    let id = sanitize_gallery_id(gallery_id)?;
    for entry in tail_log_entries(&gallery_log_path(store, &id)) {
        match entry.get("kind").and_then(serde_json::Value::as_str) {
            Some("dismissed") => return None,
            Some("sync_error") => {
                return Some(json!({
                    "at": entry.get("at"),
                    "error": entry.get("message"),
                    "failed": [],
                    "changed": [],
                }));
            }
            Some("sync") => {
                let names = |key: &str| -> Vec<serde_json::Value> {
                    entry
                        .get(key)
                        .and_then(serde_json::Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                };
                let failed: Vec<serde_json::Value> = if entry.get("errorItems").is_some() {
                    names("errorItems")
                        .into_iter()
                        .map(|item| {
                            item.get("filename")
                                .filter(|name| !name.is_null())
                                .or_else(|| item.get("message"))
                                .cloned()
                                .unwrap_or_default()
                        })
                        .collect()
                } else {
                    names("errors")
                };
                let changed = names("skippedChanged");
                if failed.is_empty() && changed.is_empty() {
                    return None;
                }
                return Some(json!({
                    "at": entry.get("at"),
                    "failed": failed,
                    "changed": changed,
                }));
            }
            // Ratings and deletions do not settle a sync outcome.
            _ => continue,
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn read_log_entries(path: &std::path::Path, max_lines: usize) -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..]
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect()
}

fn append_raw_log_lines(path: &std::path::Path, lines: &[String]) {
    use std::io::Write;
    if lines.is_empty() {
        return;
    }
    rotate_log_if_needed(path);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(path) {
        for line in lines {
            let _ = writeln!(file, "{line}");
        }
    }
}

/// Moves the old single sync.log into the per-gallery logs once, then removes it.
/// Existing lines are deduplicated, so an interrupted migration can be retried safely.
pub fn migrate_legacy_log(store: &Store) {
    let legacy = legacy_log_path(store);
    let Ok(text) = std::fs::read_to_string(&legacy) else {
        return;
    };
    let mut groups: std::collections::HashMap<std::path::PathBuf, Vec<String>> =
        std::collections::HashMap::new();
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let target = match entry.get("galleryId").and_then(serde_json::Value::as_str) {
            Some(id) if sanitize_gallery_id(id).is_some() => gallery_log_path(store, id),
            _ => logs_dir(store).join("_unlinked.log"),
        };
        groups.entry(target).or_default().push(line.to_string());
    }
    for (path, mut lines) in groups {
        let existing: std::collections::HashSet<String> = std::fs::read_to_string(&path)
            .map(|text| text.lines().map(str::to_string).collect())
            .unwrap_or_default();
        lines.retain(|line| !existing.contains(line));
        append_raw_log_lines(&path, &lines);
    }
    let _ = std::fs::remove_file(legacy);
}

/// Review a linked gallery: scan, compare and keep the plan until the
/// photographer applies or discards it. Taking the [`GalleryOpsGuard`] keeps
/// a review from running while another gallery operation writes state.
async fn review_linked(
    app: &AppHandle,
    state: &AppState,
    _ops: &GalleryOpsGuard<'_>,
    id: &str,
) -> Result<SyncPlan, ErrorPayload> {
    let Some(gallery) = state.store.get_gallery(id) else {
        return Err(not_linked());
    };
    if !folder_exists(&gallery.local_path) {
        append_sync_error_log(&state.store, id, "Folder not found");
        return Err(folder_missing());
    }
    show_main(app);
    let api = state.api().await;
    let options = SyncOptions {
        raw_mode: gallery.raw_mode,
        ..Default::default()
    };
    let planned = match plan_sync(
        &api,
        &state.store,
        &gallery,
        &options,
        progress_emitter(app.clone()),
    )
    .await
    {
        Ok(planned) => planned,
        Err(error) => {
            append_sync_error_log(&state.store, id, &error.to_string());
            return Err(error.into());
        }
    };
    let plan = planned.plan.clone();
    state
        .reviews
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(id.to_string(), planned);
    Ok(plan)
}

async fn patch_linked_folder(
    app: &AppHandle,
    state: &AppState,
    gallery_id: &str,
    reset_snapshot: bool,
) -> Result<Value, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(gallery_id) else {
        return Err(invalid_gallery());
    };
    let _ops = state.try_gallery_ops()?;
    let Some(folder) = pick_folder(app).await else {
        return Ok(json!({"ok": false, "canceled": true}));
    };
    let old_path = state.store.get_gallery(&id).map(|entry| entry.local_path);
    state.store.patch_gallery(&id, |entry| {
        entry.local_path = folder.clone();
    })?;
    // A review computed against the old folder must never be applied.
    state.forget_review(&id);
    if reset_snapshot {
        let _ = state.store.delete_snapshot(&id);
        let _ = state.store.delete_fingerprints(&id);
        if let Some(old_path) = old_path {
            let _ = GalleryIgnores::clear(Path::new(&old_path));
        }
        let _ = GalleryIgnores::clear(Path::new(&folder));
    }
    Ok(json!({"ok": true, "localPath": folder}))
}

/// Opens the native folder picker without blocking Tauri's main thread.
/// The dialog callback sends the selected path through a oneshot channel so
/// async commands can await it safely on every desktop platform.
pub async fn pick_folder(app: &AppHandle) -> Option<String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |path| {
        let _ = sender.send(path);
    });
    receiver
        .await
        .ok()
        .flatten()
        .and_then(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().to_string())
}

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[tauri::command]
pub async fn get_state(state: State<'_, AppState>) -> Result<AppStateView, ErrorPayload> {
    Ok(build_state(&state).await)
}

#[tauri::command]
pub async fn get_config(state: State<'_, AppState>) -> Result<Value, ErrorPayload> {
    serde_json::to_value(state.store.load_config())
        .map_err(|err| command_error(err.to_string(), "invalid_data"))
}

#[tauri::command]
pub async fn choose_folder(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, ErrorPayload> {
    let Some(dir) = pick_folder(&app).await else {
        return Ok(None);
    };
    let _ = state.store.update_config(|config| {
        config.photos_dir = Some(dir.clone());
    });
    show_main(&app);
    Ok(Some(dir))
}

#[tauri::command]
pub async fn connect(app: AppHandle, state: State<'_, AppState>) -> Result<Value, ErrorPayload> {
    let api = state.api().await;
    if state.is_mock() {
        api.dev_login().await?;
        let _ = state.store.update_config(|config| {
            config.account_email = Some("desktop@picstome.test".into());
            config.account_name = Some("Picstome Sync Demo".into());
        });
        emit_state(&app, &state).await;
        return Ok(json!({"ok": true, "mock": true}));
    }

    let nonce = auth::new_nonce();
    *state
        .auth_nonce
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(nonce.clone());
    let url = api.authorize_url(&nonce)?;
    if std::env::var("PICSTOME_DISABLE_BROWSER_OPEN")
        .map(|value| value == "1")
        .unwrap_or(false)
    {
        return Ok(json!({"ok": true, "url": url, "opened": false, "disabled": true}));
    }
    match app.opener().open_url(url.clone(), None::<&str>) {
        Ok(()) => Ok(json!({"ok": true, "url": url, "opened": true})),
        Err(err) => {
            // Headless/test environments may not have a browser handler. The
            // URL is still returned so the UI or a test can open it manually.
            eprintln!("Could not open the authorization URL: {err}");
            Ok(json!({
                "ok": true,
                "url": url,
                "opened": false,
                "warning": err.to_string()
            }))
        }
    }
}

#[tauri::command]
pub async fn logout(app: AppHandle, state: State<'_, AppState>) -> Result<Value, ErrorPayload> {
    // Never revoke the token under a running transfer: the sync would start
    // failing halfway through and leave a partial apply.
    let _ops = state.gallery_ops().await;
    let api = state.api().await;
    if api.has_token().await {
        let _ = api.revoke().await;
    }
    api.set_token(None).await;
    let _ = state.token_store.save_async(None).await;
    let _ = state.store.update_config(|config| config.clear_account());
    state.clear_reviews();
    CoverCache::new(state.store.root()).remove(ACCOUNT_AVATAR_KEY);
    emit_state(&app, &state).await;
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub async fn list_remote_galleries(
    state: State<'_, AppState>,
) -> Result<Vec<GallerySummary>, ErrorPayload> {
    Ok(state.api().await.galleries().await?)
}

/// Cache key of the signed-in photographer's profile photo. `@` cannot occur
/// in a gallery id, so it never collides with a gallery cover.
const ACCOUNT_AVATAR_KEY: &str = "@account";

/// Encode an image as a `data:` URL the webview can show under its CSP.
fn data_url(cover: &picstome_sync_core::covers::Cover) -> String {
    use base64::Engine;
    format!(
        "data:{};base64,{}",
        cover.mime,
        base64::engine::general_purpose::STANDARD.encode(&cover.bytes)
    )
}

/// The photographer's profile photo as a `data:` URL, or `null` when
/// Picstome has none (the UI then shows no avatar at all rather than an
/// initial). Cached on disk so it also shows offline.
#[tauri::command]
pub async fn get_account_avatar(
    state: State<'_, AppState>,
) -> Result<Option<String>, ErrorPayload> {
    let cache = CoverCache::new(state.store.root());
    let Some(url) = state.store.load_config().account_avatar_url else {
        cache.remove(ACCOUNT_AVATAR_KEY);
        return Ok(None);
    };
    let api = state.api().await;
    let cover = picstome_sync_core::covers::cached_or_fetch(
        &api.http(),
        &cache,
        ACCOUNT_AVATAR_KEY,
        &url,
        now_millis(),
    )
    .await;
    Ok(cover.as_ref().map(data_url))
}

/// Cover thumbnails of the linked galleries, as `data:` URLs keyed by
/// gallery id. Galleries without a cover (no photos yet, or Picstome
/// unreachable on first use) are simply absent; the UI then shows the
/// gallery initial.
#[tauri::command]
pub async fn get_gallery_covers(
    state: State<'_, AppState>,
) -> Result<std::collections::HashMap<String, String>, ErrorPayload> {
    use futures::StreamExt;
    use picstome_sync_core::covers::resolve_cover;

    let api = state.api().await;
    let cache = CoverCache::new(state.store.root());
    let now = now_millis();
    let covers: Vec<(String, Option<String>)> = futures::stream::iter(state.store.load_index())
        .map(|gallery| {
            let api = api.clone();
            let cache = cache.clone();
            async move {
                let cover = resolve_cover(
                    &api,
                    &cache,
                    &gallery.gallery_id,
                    &gallery.name,
                    Path::new(&gallery.local_path),
                    now,
                )
                .await;
                let url = cover.as_ref().map(data_url);
                (gallery.gallery_id, url)
            }
        })
        .buffer_unordered(4)
        .collect()
        .await;
    Ok(covers
        .into_iter()
        .filter_map(|(id, url)| url.map(|url| (id, url)))
        .collect())
}

#[tauri::command]
pub async fn search_remote_galleries(
    state: State<'_, AppState>,
    search: String,
    page: Option<u32>,
    per_page: Option<u32>,
) -> Result<GalleryPage, ErrorPayload> {
    let page = page.unwrap_or(1).max(1);
    let per_page = per_page.unwrap_or(25).clamp(1, 100);
    Ok(state
        .api()
        .await
        .galleries_page(Some(&search), page, per_page)
        .await?)
}

#[tauri::command]
pub async fn get_gallery_favorites(
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Vec<FavoritePhoto>, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let manifest = state.api().await.manifest(&id).await?;
    Ok(manifest.export_photos())
}

/// Write the Picstome ratings of a gallery into its local files, limited to
/// the photo ids in `only` (the rows ticked in the review).
///
/// `favourites_without_rating` is the star value chosen for favourites that
/// have a heart but no rating; it applies to all of them. Runs as part of
/// Apply, after the downloads, so new photos get their stars too.
async fn write_ratings(
    state: &AppState,
    _ops: &GalleryOpsGuard<'_>,
    id: &str,
    favourites_without_rating: Option<u8>,
    only: &std::collections::HashSet<String>,
) -> Result<RateResult, ErrorPayload> {
    let id = id.to_string();
    let Some(gallery) = state.store.get_gallery(&id) else {
        return Err(not_linked());
    };
    let Some(snapshot) = state.store.load_snapshot(&id) else {
        return Err(command_error(
            "Sync this gallery before applying ratings",
            "invalid_request",
        ));
    };
    let fallback = favourites_without_rating.filter(|value| (1..=5).contains(value));
    // Photos the prompt asked about, so a chosen value also marks them
    // answered and the question is not repeated on the next sync.
    let asked = rating_plan_from_snapshot(&snapshot, None).needs_rating;
    let mut plan = rating_plan_from_snapshot(&snapshot, fallback);
    // Only the photos the photographer saw and ticked in the review.
    plan.items.retain(|item| only.contains(&item.id));
    if plan.items.is_empty() {
        return Ok(RateResult {
            rated: 0,
            not_found: 0,
            errors: 0,
            details: Vec::new(),
        });
    }

    let ratings: Vec<(String, Option<u8>)> = plan
        .items
        .iter()
        .map(|item| (item.filename.clone(), item.rating))
        .collect();
    let result = rate::apply_ratings(
        state.exiftool.as_deref(),
        &ratings,
        Path::new(&gallery.local_path),
    )
    .await;

    // The write rewrites the files. Adopt the new bytes as the sync baseline so
    // the next run does not upload every rated photo as a new version.
    let rated_files: Vec<String> = result
        .details
        .iter()
        .filter(|detail| detail.status == "ok")
        .filter_map(|detail| detail.file.clone())
        .collect();
    if !rated_files.is_empty() {
        let _ = adopt_local_changes(&state.store, &id, &rated_files).await;
    }

    let rated_keys: std::collections::HashSet<String> = result
        .details
        .iter()
        .filter(|detail| detail.status == "ok")
        .filter_map(|detail| {
            Path::new(detail.file.as_deref()?)
                .file_stem()?
                .to_str()
                .map(str::to_lowercase)
        })
        .collect();
    let mut applied: Vec<(String, Option<u8>)> = Vec::new();
    let mut answered_for: Vec<(String, String)> = Vec::new();
    for item in &plan.items {
        let Some(key) = item.identity_key.clone() else {
            continue;
        };
        let Some(stem) = Path::new(&item.filename)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_lowercase)
        else {
            continue;
        };
        if !rated_keys.contains(&stem) {
            continue;
        }
        applied.push((key.clone(), item.rating));
        if let Some(favorited_at) = asked
            .iter()
            .find(|photo| photo.identity_key.as_deref() == Some(key.as_str()))
            .and_then(|photo| photo.favorited_at.clone())
        {
            answered_for.push((key, favorited_at));
        }
    }
    let _ = mark_ratings_applied(&state.store, &id, &applied, &answered_for);

    // Log what was actually written, not the prompt answer: a sync can write
    // 1-5 stars in one go. `mixed` renders as a star range in the log.
    let mut values: Vec<u8> = applied.iter().filter_map(|(_, rating)| *rating).collect();
    values.sort_unstable();
    values.dedup();
    let log_rating = match values.as_slice() {
        [] => String::new(),
        [single] => single.to_string(),
        _ => "mixed".to_string(),
    };
    append_rating_log(&state.store, Some(&id), &log_rating, &result, "picstome");
    Ok(result)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartSyncResult {
    pub canceled: bool,
    #[serde(default)]
    pub plan: Option<SyncPlan>,
}

fn progress_emitter(app: AppHandle) -> Arc<dyn Fn(Progress) + Send + Sync> {
    Arc::new(move |progress| {
        let _ = app.emit("sync-progress", progress);
    })
}

#[tauri::command]
pub async fn start_sync(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
    name: Option<String>,
) -> Result<StartSyncResult, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let ops = state.try_gallery_ops()?;

    if state.store.get_gallery(&id).is_none() {
        let Some(folder) = pick_folder(&app).await else {
            return Ok(StartSyncResult {
                canceled: true,
                plan: None,
            });
        };
        let Some(_) = state.store.upsert_gallery(GalleryEntry {
            gallery_id: id.clone(),
            name: name.unwrap_or_else(|| "Gallery".into()),
            local_path: folder,
            last_sync_at: None,
            remote_rev: None,
            parent_gallery_id: None,
            raw_mode: None,
        })?
        else {
            return Err(invalid_gallery());
        };
        emit_state(&app, &state).await;
    }

    Ok(StartSyncResult {
        canceled: false,
        plan: Some(review_linked(&app, &state, &ops, &id).await?),
    })
}

/// Review a gallery: work out every change without applying any.
#[tauri::command]
pub async fn review_gallery(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<SyncPlan, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let ops = state.try_gallery_ops()?;
    review_linked(&app, &state, &ops, &id).await
}

/// Forget a pending review without applying anything.
#[tauri::command]
pub fn discard_review(state: State<'_, AppState>, gallery_id: String) -> bool {
    state.forget_review(&gallery_id)
}

/// Ratings part of an Apply.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RatingSelection {
    /// Write Picstome's stars into the local files.
    pub apply: bool,
    /// Stars for favourites that have a heart but no rating (1-5).
    pub favourites_stars: Option<u8>,
    /// Photo ids whose stars may be written (the ticked rows).
    pub ids: Vec<String>,
}

/// What an Apply did: the sync report and, if requested, the ratings.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyResult {
    pub report: SyncReport,
    #[serde(default)]
    pub ratings: Option<RateResult>,
}

/// Apply the ticked actions of the pending review.
#[tauri::command]
pub async fn apply_review(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
    plan_id: String,
    selection: PlanSelection,
    ratings: Option<RatingSelection>,
) -> Result<ApplyResult, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let ops = state.try_gallery_ops()?;
    let planned = {
        let mut reviews = state
            .reviews
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match reviews.remove(&id) {
            Some(planned) if planned.id() == plan_id => planned,
            Some(other) => {
                reviews.insert(id.clone(), other);
                return Err(command_error(
                    "This review is out of date; review the changes again",
                    "plan_outdated",
                ));
            }
            None => {
                return Err(command_error(
                    "This review is out of date; review the changes again",
                    "plan_outdated",
                ))
            }
        }
    };
    let api = state.api().await;
    let report = match apply_sync(
        &api,
        &state.store,
        planned,
        &selection,
        &SyncOptions::default(),
        progress_emitter(app.clone()),
    )
    .await
    {
        Ok(report) => report,
        Err(error) => {
            append_sync_error_log(&state.store, &id, &error.to_string());
            return Err(error.into());
        }
    };
    append_sync_log(&state.store, &report);
    let ratings = match ratings {
        Some(choice) if choice.apply && !choice.ids.is_empty() => Some(
            write_ratings(
                &state,
                &ops,
                &id,
                choice
                    .favourites_stars
                    .filter(|stars| (1..=5).contains(stars)),
                &choice.ids.iter().cloned().collect(),
            )
            .await?,
        ),
        _ => None,
    };
    emit_state(&app, &state).await;
    Ok(ApplyResult { report, ratings })
}

/// Result of creating an edited-folder gallery and uploading its photos in one
/// go, after the single confirmation dialog.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateEditedResult {
    pub created: Vec<CreatedGallery>,
    pub uploaded: usize,
    pub downloaded: usize,
    pub errors: Vec<SyncErrorItem>,
}

/// Create one gallery per edited subfolder and sync it immediately.
///
/// This is the "single question" flow: the UI asks once, then this command
/// creates/links the gallery in the parent's photoshoot and runs the new
/// gallery's normal review+apply without asking again. It holds the gallery
/// lock for the whole operation.
#[tauri::command]
pub async fn create_edited_gallery(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
    folders: Vec<String>,
) -> Result<CreateEditedResult, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let _ops = state.try_gallery_ops()?;
    let Some(gallery) = state.store.get_gallery(&id) else {
        return Err(not_linked());
    };
    if !folder_exists(&gallery.local_path) {
        return Err(folder_missing());
    }
    let api = state.api().await;
    let manifest = api.manifest(&id).await?;
    let parent_name = if manifest.name.trim().is_empty() {
        gallery.name.clone()
    } else {
        manifest.name.clone()
    };
    let root = PathBuf::from(&gallery.local_path);

    let wanted: Vec<String> = folders
        .into_iter()
        .filter(|folder| {
            Path::new(folder).components().count() == 1 && is_edited_gallery_folder_name(folder)
        })
        .collect();
    if wanted.is_empty() {
        return Err(command_error(
            "No edited folder to create",
            "invalid_request",
        ));
    }

    let scan_root = root.clone();
    let scan_name = parent_name.clone();
    let proposals = tokio::task::spawn_blocking(move || {
        let mut proposals = Vec::new();
        for folder in wanted {
            let path = scan_root.join(&folder);
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.file_type().is_dir() {
                continue;
            }
            let (files, _) = scan_local_photos(&path, 8, true, MAX_PHOTO_BYTES);
            if files.is_empty() {
                continue;
            }
            proposals.push(EditedFolderProposal {
                folder: folder.clone(),
                relative_path: folder.clone(),
                gallery_name: child_gallery_name(&scan_name, &folder),
                photo_count: files.len() as u64,
                // The creator reads the fresh photoshoot from the parent.
                photoshoot_id: None,
            });
        }
        proposals
    })
    .await
    .map_err(|error| command_error(error.to_string(), "error"))?;
    if proposals.is_empty() {
        return Err(command_error(
            "The edited folder no longer contains photos",
            "invalid_request",
        ));
    }

    let progress: Arc<dyn Fn(Progress) + Send + Sync> = {
        let parent = id.clone();
        let app = app.clone();
        Arc::new(move |mut event| {
            // The UI is showing the parent gallery while this runs; keep the
            // progress bar in the same operation.
            event.gallery_id = parent.clone();
            let _ = app.emit("sync-progress", event);
        })
    };

    let selected: Vec<String> = proposals
        .iter()
        .map(|proposal| proposal.relative_path.clone())
        .collect();
    let (created, mut errors) = create_edited_galleries(
        &api,
        &state.store,
        &gallery,
        &parent_name,
        &proposals,
        &selected,
        &root,
    )
    .await;

    let mut uploaded = 0usize;
    let mut downloaded = 0usize;
    for item in &created {
        let Some(child) = state.store.get_gallery(&item.id) else {
            errors.push(SyncErrorItem {
                phase: "edited_gallery".into(),
                filename: Some(item.name.clone()),
                path: None,
                message: "The new gallery is not linked locally".into(),
            });
            continue;
        };
        let options = SyncOptions {
            raw_mode: child.raw_mode,
            ..Default::default()
        };
        match plan_sync(&api, &state.store, &child, &options, progress.clone()).await {
            Ok(child_plan) => {
                let selection = PlanSelection::transfers(&child_plan.plan);
                match apply_sync(
                    &api,
                    &state.store,
                    child_plan,
                    &selection,
                    &options,
                    progress.clone(),
                )
                .await
                {
                    Ok(report) => {
                        uploaded += report.uploaded.len();
                        downloaded += report.downloaded.len();
                        append_sync_log(&state.store, &report);
                        errors.extend(report.errors);
                    }
                    Err(error) => errors.push(SyncErrorItem {
                        phase: "edited_gallery".into(),
                        filename: Some(item.name.clone()),
                        path: None,
                        message: error.to_string(),
                    }),
                }
            }
            Err(error) => errors.push(SyncErrorItem {
                phase: "edited_gallery".into(),
                filename: Some(item.name.clone()),
                path: None,
                message: error.to_string(),
            }),
        }
    }

    if created.is_empty() && errors.is_empty() {
        return Err(command_error(
            "The edited folder is already linked",
            "invalid_request",
        ));
    }

    emit_state(&app, &state).await;
    Ok(CreateEditedResult {
        created,
        uploaded,
        downloaded,
        errors,
    })
}

#[tauri::command]
pub fn clear_sync_ignores(
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Value, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let _ops = state.try_gallery_ops()?;
    let Some(gallery) = state.store.get_gallery(&id) else {
        return Err(not_linked());
    };
    GalleryIgnores::clear(Path::new(&gallery.local_path))?;
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub async fn locate_gallery(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Value, ErrorPayload> {
    patch_linked_folder(&app, &state, &gallery_id, false).await
}

#[tauri::command]
pub async fn change_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Value, ErrorPayload> {
    patch_linked_folder(&app, &state, &gallery_id, true).await
}

/// Parse the RAW choice sent by the UI (`"jpeg_only"` / `"jpeg_and_raw"`).
fn parse_raw_mode(value: &str) -> Result<RawMode, ErrorPayload> {
    match value {
        "jpeg_only" => Ok(RawMode::JpegOnly),
        "jpeg_and_raw" => Ok(RawMode::JpegAndRaw),
        _ => Err(command_error("Unknown RAW option", "invalid_request")),
    }
}

/// Remember what to upload for photos with a RAW file in this gallery.
/// Applies from the next sync; photos already in Picstome are not changed.
#[tauri::command]
pub async fn set_gallery_raw_mode(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
    mode: String,
) -> Result<Value, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let mode = parse_raw_mode(&mode)?;
    let _ops = state.try_gallery_ops()?;
    if state
        .store
        .patch_gallery(&id, |entry| entry.raw_mode = Some(mode))?
        .is_none()
    {
        return Err(not_linked());
    }
    // The review's upload units were computed with the old RAW choice.
    state.forget_review(&id);
    emit_state(&app, &state).await;
    Ok(json!({"ok": true}))
}

/// Quick check, run when a gallery is opened, that its linked folder is still
/// there (it may have been moved, renamed, deleted or be on an unplugged
/// drive since the app started). Only a `stat`; nothing is scanned.
#[tauri::command]
pub fn check_gallery_folder(
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<bool, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let Some(gallery) = state.store.get_gallery(&id) else {
        return Err(not_linked());
    };
    Ok(folder_exists(&gallery.local_path))
}

#[tauri::command]
pub fn unlink_gallery(
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Value, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let _ops = state.try_gallery_ops()?;
    let local_path = state.store.get_gallery(&id).map(|entry| entry.local_path);
    state.store.remove_gallery(&id)?;
    state.forget_review(&id);
    CoverCache::new(state.store.root()).remove(&id);
    let _ = state.store.delete_snapshot(&id);
    let _ = state.store.delete_fingerprints(&id);
    if let Some(local_path) = local_path {
        let _ = GalleryIgnores::clear(Path::new(&local_path));
    }
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub fn open_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Value, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let Some(gallery) = state.store.get_gallery(&id) else {
        return Err(not_linked());
    };
    if !folder_exists(&gallery.local_path) {
        return Err(folder_missing());
    }
    app.opener()
        .open_path(gallery.local_path, None::<&str>)
        .map_err(|err| command_error(err.to_string(), "open_folder_failed"))?;
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub async fn rate_files(
    state: State<'_, AppState>,
    files: Vec<String>,
    rating: String,
    photos_dir: Option<String>,
    gallery_id: Option<String>,
    favorites: Option<Vec<FavoritePhoto>>,
) -> Result<RateResult, ErrorPayload> {
    let _ops = state.gallery_ops().await;
    let config = state.store.load_config();
    let has_gallery = gallery_id.is_some();
    let gallery_for_marks = gallery_id.clone();
    let trusted = match gallery_id {
        Some(gallery_id) => {
            let Some(id) = sanitize_gallery_id(&gallery_id) else {
                return Err(invalid_gallery());
            };
            let Some(gallery) = state.store.get_gallery(&id) else {
                return Err(not_linked());
            };
            Some(gallery.local_path)
        }
        None => config.photos_dir.clone(),
    };
    let Some(trusted) = trusted else {
        return Ok(rate::rate_files(None, &files, &rating, Path::new(".")).await);
    };

    let trusted_path = std::fs::canonicalize(&trusted)
        .map_err(|err| command_error(err.to_string(), "folder_error"))?;
    let requested_path = match photos_dir {
        Some(requested) if !has_gallery => std::fs::canonicalize(&requested)
            .map_err(|err| command_error(err.to_string(), "folder_error"))?,
        _ => trusted_path.clone(),
    };
    if trusted_path != requested_path {
        return Err(command_error("Folder not accessible", "folder_error"));
    }

    if sanitize_file_names(&files).is_none() {
        return Err(command_error("Invalid request", "invalid_request"));
    }

    let _ = state.store.update_config(|config| {
        config.last_rating = Some(rating.clone());
    });

    let result = rate::rate_files(state.exiftool.as_deref(), &files, &rating, &trusted_path).await;

    // Rating rewrites the files' EXIF metadata. Adopt those new bytes as the
    // sync baseline so the next sync does not upload every rated photo as a
    // modified version. When a link does not name a gallery, update every
    // linked gallery that points at the rated folder.
    let baseline_galleries: Vec<String> = match gallery_for_marks.clone() {
        Some(gallery_id) => vec![gallery_id],
        None => state
            .store
            .load_index()
            .into_iter()
            .filter(|gallery| {
                std::fs::canonicalize(&gallery.local_path)
                    .map(|path| path == trusted_path)
                    .unwrap_or(false)
            })
            .map(|gallery| gallery.gallery_id)
            .collect(),
    };
    if !baseline_galleries.is_empty() {
        let rated_files: Vec<String> = result
            .details
            .iter()
            .filter(|detail| detail.status == "ok")
            .filter_map(|detail| detail.file.clone())
            .collect();
        for gallery_id in &baseline_galleries {
            let _ = adopt_local_changes(&state.store, gallery_id, &rated_files).await;
        }
    }

    let has_favorites = favorites.is_some();
    if let (Some(gallery_id), Some(favorites)) = (gallery_for_marks.clone(), favorites) {
        let successful: std::collections::HashSet<String> = result
            .details
            .iter()
            .filter(|detail| detail.status == "ok")
            .filter_map(|detail| detail.file.as_deref())
            .map(|filename| {
                Path::new(filename)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("")
                    .to_lowercase()
            })
            .collect();
        let marks: Vec<(String, String)> = favorites
            .into_iter()
            .filter_map(|favorite| {
                let key = favorite.identity_key?;
                let favorited_at = favorite.favorited_at?;
                let stem = Path::new(&favorite.filename)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                successful.contains(&stem).then_some((key, favorited_at))
            })
            .collect();
        let _ = mark_favorites_rated(&state.store, &gallery_id, &marks);
    }

    let source = if has_favorites { "favorites" } else { "link" };
    append_rating_log(
        &state.store,
        gallery_for_marks.as_deref(),
        &rating,
        &result,
        source,
    );

    Ok(result)
}
#[tauri::command]
pub async fn open_gallery_in_picstome(
    app: AppHandle,
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Value, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let api = state.api().await;
    let base = api.base_url().to_string();
    let manifest = api.manifest(&id).await?;
    let url = gallery_web_url(&base, manifest.web_url.as_deref());
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|err| command_error(err.to_string(), "open_url_failed"))?;
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub async fn open_galleries_page(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Value, ErrorPayload> {
    let base = state.api().await.base_url().to_string();
    let url = format!("{base}/galleries?create=1");
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|err| command_error(err.to_string(), "open_url_failed"))?;
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub async fn open_account_profile(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Value, ErrorPayload> {
    let base = state.api().await.base_url().to_string();
    let url = format!("{base}/settings/profile");
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|err| command_error(err.to_string(), "open_url_failed"))?;
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub async fn set_test_mode(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<AppStateView, ErrorPayload> {
    // Switching the API target revokes the token and replaces the client.
    // Do it only when no sync is writing gallery state.
    let _ops = state.gallery_ops().await;
    let base = if enabled {
        "https://devel.picstome.com".to_string()
    } else {
        DEFAULT_API_BASE.to_string()
    };
    let old_api = state.api().await;
    if old_api.has_token().await {
        let _ = old_api.revoke().await;
    }
    let _ = state.token_store.save_async(None).await;

    let new_api = ApiClient::new(Some(&base), None)?;
    state.replace_api(new_api).await;
    state.set_mock(false);
    state.clear_reviews();
    let _ = state.store.update_config(|config| {
        config.api_base = None;
        config.clear_account();
    });

    let view = build_state(&state).await;
    let _ = app.emit("app-state", view.clone());
    let _ = app.emit(
        "auth-status",
        json!({"connected": false, "reason": "api_changed"}),
    );
    Ok(view)
}

/// Tell the photographer a long operation finished while the app was in the
/// background: one system notification. Titles and bodies come from the UI
/// (already translated); they are trimmed so a huge gallery name cannot
/// produce an unreadable banner.
#[tauri::command]
pub async fn notify(app: AppHandle, title: String, body: String) -> Result<(), ErrorPayload> {
    let clip = |text: &str, max: usize| text.chars().take(max).collect::<String>();
    app.notification()
        .builder()
        .title(clip(&title, 120))
        .body(clip(&body, 240))
        .show()
        .map_err(|err| command_error(err.to_string(), "notification_failed"))
}

/// Hide a gallery's "needs your attention" notice without reviewing again.
/// The outcome stays in the gallery's history.
#[tauri::command]
pub async fn dismiss_attention(
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<serde_json::Value, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    append_log_line(
        gallery_log_path(&state.store, &id),
        json!({ "kind": "dismissed", "at": now_millis(), "galleryId": id }),
    );
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub async fn get_sync_log(
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Vec<serde_json::Value>, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let mut entries = read_log_entries(&gallery_log_path(&state.store, &id), 50);
    // Backwards compatibility if migration could not remove the old file yet.
    entries.extend(
        read_log_entries(&legacy_log_path(&state.store), 200)
            .into_iter()
            .filter(|entry| {
                entry.get("galleryId").and_then(serde_json::Value::as_str) == Some(id.as_str())
            }),
    );
    entries.sort_by_key(|entry| {
        std::cmp::Reverse(
            entry
                .get("at")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
        )
    });
    entries.truncate(50);
    Ok(entries)
}

#[tauri::command]
pub async fn clear_sync_log(
    state: State<'_, AppState>,
    gallery_id: String,
) -> Result<Value, ErrorPayload> {
    let Some(id) = sanitize_gallery_id(&gallery_id) else {
        return Err(invalid_gallery());
    };
    let _ = std::fs::remove_file(gallery_log_path(&state.store, &id));
    let legacy = legacy_log_path(&state.store);
    if legacy.exists() {
        let kept: Vec<String> = read_log_entries(&legacy, usize::MAX)
            .into_iter()
            .filter(|entry| {
                entry.get("galleryId").and_then(serde_json::Value::as_str) != Some(id.as_str())
            })
            .map(|entry| entry.to_string())
            .collect();
        let _ = write_log_file(&legacy, &kept);
    }
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub fn frontend_ready(app: AppHandle, state: State<'_, AppState>) -> bool {
    if let Some(raw) = state.mark_frontend_ready() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::deep_link::handle_url(app, raw).await;
        });
    }
    true
}

#[tauri::command]
pub async fn dev_handle_deep_link(app: AppHandle, url: String) -> Result<Value, ErrorPayload> {
    if !cfg!(debug_assertions) {
        return Err(command_error(
            "Deep-link injection is disabled in release builds",
            "not_allowed",
        ));
    }
    crate::deep_link::handle_url(app, url).await;
    Ok(json!({"ok": true}))
}

const UPDATE_CHECK_INTERVAL_SECONDS: i64 = 15 * 24 * 60 * 60;
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/picstome/picstome-sync/releases/latest";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    pub available: bool,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
}

fn version_parts(version: &str) -> Vec<u64> {
    version
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .take(3)
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

fn is_newer_version(latest: &str, current: &str) -> bool {
    let latest = version_parts(latest);
    let current = version_parts(current);
    for index in 0..latest.len().max(current.len()) {
        let latest_part = latest.get(index).copied().unwrap_or(0);
        let current_part = current.get(index).copied().unwrap_or(0);
        if latest_part != current_part {
            return latest_part > current_part;
        }
    }
    false
}

fn no_update(current_version: String, error: Option<String>) -> UpdateCheck {
    UpdateCheck {
        available: false,
        current_version,
        latest_version: None,
        url: None,
        error,
    }
}

#[tauri::command]
pub fn install_update() -> Value {
    json!({"ok": false, "reason": "updater_not_configured"})
}

#[tauri::command]
pub async fn check_updates(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<UpdateCheck, ErrorPayload> {
    // `force` comes from the "Check for updates" button: the photographer
    // asked, so the 15-day throttle of the automatic check does not apply.
    let force = force.unwrap_or(false);
    let current_version = state.app_version.clone();
    let now = now_millis() / 1000;
    let config = state.store.load_config();
    let due = config
        .last_update_check_at
        .map(|last| last > now || now.saturating_sub(last) >= UPDATE_CHECK_INTERVAL_SECONDS)
        .unwrap_or(true);
    let disabled = state.is_mock()
        || std::env::var("PICSTOME_DISABLE_UPDATE_CHECK")
            .map(|value| value == "1")
            .unwrap_or(false);
    if disabled || (!due && !force) {
        return Ok(no_update(current_version, None));
    }

    let result = async {
        let client = reqwest::Client::builder()
            .user_agent("Picstome-Sync")
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|error| error.to_string())?;
        let response = client
            .get(LATEST_RELEASE_URL)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(format!(
                "GitHub returned HTTP {}",
                response.status().as_u16()
            ));
        }
        response
            .json::<GithubRelease>()
            .await
            .map(Some)
            .map_err(|error| error.to_string())
    }
    .await;

    if result.is_ok() {
        let _ = state.store.update_config(|config| {
            config.last_update_check_at = Some(now);
        });
    }

    match result {
        Ok(Some(release)) => {
            let latest_version = release.tag_name.trim_start_matches(['v', 'V']);
            if is_newer_version(latest_version, &current_version) {
                Ok(UpdateCheck {
                    available: true,
                    current_version,
                    latest_version: Some(latest_version.to_string()),
                    url: Some(release.html_url),
                    error: None,
                })
            } else {
                Ok(no_update(current_version, None))
            }
        }
        Ok(None) => Ok(no_update(current_version, None)),
        Err(error) => Ok(no_update(current_version, Some(error))),
    }
}

#[tauri::command]
pub fn open_update_page(app: AppHandle, url: String) -> Result<Value, ErrorPayload> {
    if !url.starts_with("https://github.com/picstome/picstome-sync/releases/") {
        return Err(command_error("Invalid update URL", "invalid_url"));
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|err| command_error(err.to_string(), "open_url_failed"))?;
    Ok(json!({"ok": true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attention_follows_the_latest_sync_until_dismissed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path()).unwrap();
        let log = gallery_log_path(&store, "G1");
        assert!(
            gallery_attention(&store, "G1").is_none(),
            "no history, nothing to show"
        );

        append_log_line(
            log.clone(),
            json!({"kind": "sync", "at": 1, "errors": ["boom"],
                   "errorItems": [{"filename": "A.jpg", "message": "boom"}],
                   "skippedChanged": ["B.jpg"]}),
        );
        // A later rating does not settle the sync outcome.
        append_log_line(log.clone(), json!({"kind": "rating", "at": 2, "rated": 3}));
        let attention = gallery_attention(&store, "G1").expect("failed and changed files");
        assert_eq!(attention["failed"], json!(["A.jpg"]));
        assert_eq!(attention["changed"], json!(["B.jpg"]));

        append_log_line(log.clone(), json!({"kind": "dismissed", "at": 3}));
        assert!(gallery_attention(&store, "G1").is_none(), "dismissed");

        append_log_line(
            log.clone(),
            json!({"kind": "sync_error", "at": 4, "message": "offline"}),
        );
        assert_eq!(
            gallery_attention(&store, "G1").unwrap()["error"],
            json!("offline")
        );

        append_log_line(
            log,
            json!({"kind": "sync", "at": 5, "errors": [], "skippedChanged": []}),
        );
        assert!(
            gallery_attention(&store, "G1").is_none(),
            "a clean apply settles it"
        );
    }

    #[test]
    fn compares_update_versions() {
        assert!(is_newer_version("v0.2.0", "0.1.33"));
        assert!(is_newer_version("0.1.34", "0.1.33"));
        assert!(!is_newer_version("v0.1.33", "0.1.33"));
        assert!(!is_newer_version("0.1.32", "0.1.33"));
        assert!(!is_newer_version("not-a-version", "0.1.33"));
    }

    #[test]
    fn gallery_web_url_uses_only_http_links_and_falls_back_to_galleries() {
        assert_eq!(
            gallery_web_url(
                "https://app.picstome.com/",
                Some("https://app.picstome.com/galleries/1")
            ),
            "https://app.picstome.com/galleries/1"
        );
        assert_eq!(
            gallery_web_url("https://app.picstome.com/", Some("javascript:alert(1)")),
            "https://app.picstome.com/galleries"
        );
        assert_eq!(
            gallery_web_url("https://app.picstome.com/", None),
            "https://app.picstome.com/galleries"
        );
    }

    #[test]
    fn defers_links_until_frontend_ready_and_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path()).unwrap();
        let api = ApiClient::new(Some("http://127.0.0.1:1"), None).unwrap();
        let token_store = auth::TokenStore::new(dir.path().join("auth.json"));
        let state = AppState::new(
            store,
            api,
            false,
            token_store,
            "test".into(),
            "debug".into(),
            None,
            None,
        );

        assert!(!state.frontend_is_ready());
        state.defer_link("picstome://sync?gallery=G1&name=Test");
        assert_eq!(
            state.mark_frontend_ready().as_deref(),
            Some("picstome://sync?gallery=G1&name=Test")
        );
        assert!(state.frontend_is_ready());
        assert!(state.should_process_link("picstome://sync?gallery=G1&name=Test"));
        assert!(!state.should_process_link("picstome://sync?gallery=G1&name=Test"));
        state.mark_frontend_closed();
        assert!(!state.frontend_is_ready());
    }

    fn legacy_entry(at: i64, gallery: Option<&str>) -> String {
        json!({
            "kind": "sync",
            "at": at,
            "galleryId": gallery,
            "counts": {},
            "uploaded": [],
            "downloaded": [],
            "errors": [],
        })
        .to_string()
    }

    #[test]
    fn migrates_legacy_log_into_per_gallery_logs_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path()).unwrap();
        let legacy = store.root().join("sync.log");
        let g1 = legacy_entry(1, Some("G1"));
        let g2 = legacy_entry(2, Some("G2"));
        let unlinked = legacy_entry(3, None);
        let unsafe_gallery = legacy_entry(4, Some("../escape"));
        std::fs::write(
            &legacy,
            [
                g1.as_str(),
                g2.as_str(),
                unlinked.as_str(),
                unsafe_gallery.as_str(),
            ]
            .join("\n"),
        )
        .unwrap();

        migrate_legacy_log(&store);
        assert!(!legacy.exists());
        let logs = store.root().join("logs");
        let g1_log = std::fs::read_to_string(logs.join("G1.log")).unwrap();
        assert_eq!(g1_log.lines().collect::<Vec<_>>(), vec![g1.as_str()]);
        assert!(std::fs::read_to_string(logs.join("G2.log"))
            .unwrap()
            .contains(&g2));
        assert!(std::fs::read_to_string(logs.join("_unlinked.log"))
            .unwrap()
            .contains(&unlinked));
        assert!(!store.root().join("escape.log").exists());

        // Recreating the legacy file must not duplicate imported entries.
        std::fs::write(&legacy, g1.as_str()).unwrap();
        migrate_legacy_log(&store);
        let g1_log = std::fs::read_to_string(logs.join("G1.log")).unwrap();
        assert_eq!(g1_log.lines().count(), 1);
        assert!(!legacy.exists());
    }

    #[test]
    fn reads_only_the_requested_log_tail() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path()).unwrap();
        let logs = store.root().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("G1.log");
        let lines: Vec<String> = (0..60).map(|at| legacy_entry(at, Some("G1"))).collect();
        std::fs::write(&path, lines.join("\n")).unwrap();

        let entries = read_log_entries(&path, 50);
        assert_eq!(entries.len(), 50);
        assert_eq!(entries[0].get("at").unwrap().as_i64(), Some(10));
        assert_eq!(entries[49].get("at").unwrap().as_i64(), Some(59));
    }
}
