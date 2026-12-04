use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::header::{
    ACCEPT_RANGES, AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, HOST, RANGE,
    TRANSFER_ENCODING,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{oneshot, RwLock};
use tokio::task::JoinHandle;

use crate::identity::identity_key;
use crate::sanitize::urlencode;

pub const DEFAULT_TOKEN: &str = "demo-token";
pub const DEMO_EMAIL: &str = "desktop@picstome.test";

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn photo_bytes(_seed: &str, _size: usize) -> Vec<u8> {
    // A real 1x1 JPEG so rating tests can exercise exiftool against the fake API.
    include_bytes!("../assets/pixel.jpg").to_vec()
}

#[derive(Debug, Clone)]
pub struct PhotoRecord {
    pub id: String,
    pub filename: String,
    pub identity_key: String,
    pub data: Arc<Vec<u8>>,
    pub hash: String,
    pub version_count: u64,
    pub version_number: u64,
    pub updated_at: String,
    pub favorited_at: Option<String>,
    pub rating: Option<u8>,
    pub archived_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GalleryRecord {
    pub id: String,
    pub name: String,
    pub rev: u64,
    pub photos: Vec<PhotoRecord>,
    pub photoshoot_id: Option<i64>,
    pub expiration_date: Option<String>,
    pub is_public: bool,
    /// Server-side processing setting: false resizes photos to 2048 px.
    pub keep_original_size: bool,
}

/// Bytes uploaded to a pre-signed URL, waiting for `POST /photos/complete`.
#[derive(Debug, Clone)]
struct PendingUpload {
    gallery_id: String,
    filename: String,
    content_type: String,
    data: Option<Vec<u8>>,
}

#[derive(Debug)]
pub struct MockState {
    pub galleries: RwLock<HashMap<String, GalleryRecord>>,
    pub token: String,
    codes: RwLock<HashMap<String, u64>>,
    rev: AtomicU64,
    next_id: AtomicU64,
    photo_size: usize,
    pending: RwLock<HashMap<String, PendingUpload>>,
    direct_uploads: DirectUploadMode,
    /// Number of PUTs that will answer 500 InternalError before recovering.
    pub fail_next_puts: AtomicU32,
    /// Number of completes that will answer 422 upload_integrity_error.
    pub fail_next_completes_with_integrity_error: AtomicU32,
    pub sign_calls: AtomicU64,
    pub put_calls: AtomicU64,
    pub complete_calls: AtomicU64,
    pub multipart_calls: AtomicU64,
}

impl MockState {
    fn new(photo_size: usize, token: String, direct_uploads: DirectUploadMode) -> Self {
        Self {
            galleries: RwLock::new(seed_galleries(photo_size)),
            token,
            codes: RwLock::new(HashMap::new()),
            rev: AtomicU64::new(1),
            next_id: AtomicU64::new(1000),
            photo_size,
            pending: RwLock::new(HashMap::new()),
            direct_uploads,
            fail_next_puts: AtomicU32::new(0),
            fail_next_completes_with_integrity_error: AtomicU32::new(0),
            sign_calls: AtomicU64::new(0),
            put_calls: AtomicU64::new(0),
            complete_calls: AtomicU64::new(0),
            multipart_calls: AtomicU64::new(0),
        }
    }

    fn touch(&self, gallery: &mut GalleryRecord) {
        gallery.rev += 1;
        self.rev.fetch_add(1, Ordering::SeqCst);
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }
}

fn make_photo(id: String, filename: String, seed: &str, size: usize, version: u64) -> PhotoRecord {
    let data = Arc::new(photo_bytes(&format!("{seed}:{version}"), size));
    let hash = sha256_hex(&data);
    PhotoRecord {
        id,
        identity_key: identity_key(&filename).unwrap_or_default(),
        filename,
        data,
        hash,
        version_count: version,
        version_number: version,
        updated_at: iso_now(),
        favorited_at: None,
        rating: None,
        archived_at: None,
    }
}

fn iso_now() -> String {
    // RFC3339-ish timestamp without extra deps; stable enough for fixtures.
    let seconds = unix_now();
    format!("{seconds}")
}

pub fn seed_galleries(photo_size: usize) -> HashMap<String, GalleryRecord> {
    let mut galleries = HashMap::new();

    let mut weddings = Vec::new();
    for index in 1..=50 {
        let filename = format!("1Z8A43{index:02}.jpg");
        let mut photo = make_photo(
            format!("p{index:03}"),
            filename,
            &format!("wedding-{index}"),
            photo_size,
            1,
        );
        if index % 10 == 0 {
            photo.favorited_at = Some(format!("2026-01-{:02}T12:00:00Z", index));
            // Legacy favourite: heart but no rating. The photographer is asked
            // once which stars to apply to these.
            if index != 20 {
                photo.rating = Some(5);
            }
        } else if index % 7 == 0 {
            // Rated without a heart: 1-4 stars only.
            photo.rating = Some(((index % 4) + 1) as u8);
        }
        if index == 30 {
            photo.archived_at = Some("2026-02-01T10:00:00Z".to_string());
        }
        weddings.push(photo);
    }

    let mut portraits = Vec::new();
    for index in 1..=8 {
        let filename = format!("IMG_{index:04}.jpg");
        portraits.push(make_photo(
            format!("s{index:03}"),
            filename,
            &format!("portrait-{index}"),
            photo_size,
            1,
        ));
    }

    galleries.insert(
        "G123".to_string(),
        GalleryRecord {
            id: "G123".into(),
            name: "MiBoda".into(),
            rev: 1,
            photos: weddings,
            photoshoot_id: Some(123),
            expiration_date: Some("2026-12-27".into()),
            is_public: false,
            keep_original_size: true,
        },
    );
    galleries.insert(
        "G456".to_string(),
        GalleryRecord {
            id: "G456".into(),
            name: "Retrato Estudio".into(),
            rev: 1,
            photos: portraits,
            photoshoot_id: None,
            expiration_date: None,
            is_public: false,
            keep_original_size: true,
        },
    );

    galleries
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DirectUploadMode {
    /// `sign` hands out pre-signed URLs and `complete` accepts the upload.
    #[default]
    Direct,
    /// `sign` answers `direct: false` (storage unavailable): clients fall back
    /// to multipart.
    Unavailable,
    /// Old server: the direct-upload routes are not registered at all.
    Unsupported,
}

#[derive(Debug, Clone)]
pub struct MockServerOptions {
    pub host: String,
    pub port: u16,
    pub photo_size: usize,
    pub token: String,
    pub latency_ms: u64,
    pub direct_uploads: DirectUploadMode,
}

impl Default for MockServerOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 0,
            photo_size: 32 * 1024,
            token: DEFAULT_TOKEN.into(),
            latency_ms: 0,
            direct_uploads: DirectUploadMode::default(),
        }
    }
}

pub struct MockServer {
    pub url: String,
    pub token: String,
    pub state: Arc<MockState>,
    shutdown: Option<oneshot::Sender<()>>,
    handle: JoinHandle<()>,
}

impl MockServer {
    pub async fn close(mut self) {
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
        let _ = self.handle.await;
    }
}

fn is_authorized(headers: &HeaderMap, state: &MockState) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .map(|value| value == format!("Bearer {}", state.token))
        .unwrap_or(false)
}

fn unauthorized() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        json!({"message": "Unauthorized", "code": "unauthorized"}),
    )
}

fn json_response<T: Serialize>(status: StatusCode, value: T) -> Response {
    (status, Json(value)).into_response()
}

fn host_base(headers: &HeaderMap) -> String {
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("127.0.0.1");
    format!("http://{host}")
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn gallery_summary(gallery: &GalleryRecord, base: &str) -> Value {
    // Like Picstome: the cover (here, a generated SVG) only exists for
    // galleries with photos.
    let cover_url = (!gallery.photos.is_empty())
        .then(|| format!("{base}/covers/{}.svg?sig={}", gallery.id, unix_now()));
    json!({
        "id": gallery.id,
        "name": gallery.name,
        "cover_url": cover_url,
        "photo_count": gallery.photos.len(),
        "rev": gallery.rev,
        "updated_at": gallery.photos.iter().map(|photo| photo.updated_at.clone()).max(),
        "photoshoot_id": gallery.photoshoot_id,
        "expiration_date": gallery.expiration_date,
        "is_public": gallery.is_public,
    })
}

fn manifest_photo(photo: &PhotoRecord, base: &str, gallery_id: &str) -> Value {
    let expires = unix_now() + 15 * 60;
    let sig = sha256_hex(format!("{gallery_id}:{}:{expires}", photo.id).as_bytes());
    json!({
        "id": photo.id,
        "filename": photo.filename,
        "size": photo.data.len(),
        "hash": photo.hash,
        "download_hash": photo.hash,
        "hash_algo": "sha256",
        "url": format!("{base}/files/{gallery_id}/{}?expires={expires}&sig={sig}", photo.id),
        "updated_at": photo.updated_at,
        "version_count": photo.version_count,
        "version_number": photo.version_number,
        "identity_key": photo.identity_key,
        "favorited_at": photo.favorited_at,
        "is_favorite": photo.favorited_at.is_some() || photo.rating == Some(5),
        "rating": photo.rating,
        "archived_at": photo.archived_at,
    })
}

async fn home(State(state): State<Arc<MockState>>, headers: HeaderMap) -> Response {
    let base = host_base(&headers);
    let galleries = state.galleries.read().await;
    let mut rows = String::new();
    for gallery in galleries.values() {
        let link = format!(
            "picstome://sync?gallery={}&name={}",
            urlencode(&gallery.id),
            urlencode(&gallery.name)
        );
        rows.push_str(&format!(
            "<tr><td><strong>{}</strong><br><code>{}</code></td><td>{}</td><td><a class=\"btn\" href=\"{}\">Open in Picstome Sync</a></td><td class=\"actions\"><button data-gallery=\"{}\" data-action=\"add\">+ Add remote photo</button><button data-gallery=\"{}\" data-action=\"bump\">~ Change remote photo</button><button data-gallery=\"{}\" data-action=\"remove\">- Delete remote photo</button></td></tr>",
            escape_html(&gallery.name),
            escape_html(&gallery.id),
            gallery.photos.len(),
            escape_html(&link),
            escape_html(&gallery.id),
            escape_html(&gallery.id),
            escape_html(&gallery.id),
        ));
    }

    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Fake Picstome web — Picstome Sync demo</title>
<style>
:root{{--pine:#316d61;--graphite:#322f30;--coral:#ee6958;--tea:#c6d8af;--floral:#fff9ec}}
*{{box-sizing:border-box}}body{{margin:0;padding:32px;background:linear-gradient(180deg,#fffdf8,#fff9ec);color:var(--graphite);font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif}}
main{{max-width:980px;margin:0 auto;background:rgba(255,249,236,.94);border:1px solid rgba(49,109,97,.12);border-radius:26px;padding:28px;box-shadow:0 18px 56px rgba(50,47,48,.08)}}
h1{{margin:0 0 6px;color:var(--pine)}}p{{color:#5f5b5c}}table{{width:100%;border-collapse:collapse;margin-top:20px}}th,td{{text-align:left;padding:12px 10px;border-bottom:1px solid rgba(49,109,97,.14);vertical-align:middle}}th{{font-size:12px;text-transform:uppercase;letter-spacing:.12em;color:var(--pine)}}code{{background:rgba(198,216,175,.35);padding:2px 6px;border-radius:6px}}.btn,button{{display:inline-block;padding:10px 14px;border-radius:12px;border:0;background:var(--pine);color:#fff;text-decoration:none;font-weight:700;cursor:pointer;font-size:14px}}button{{background:#fff;color:var(--graphite);border:1.5px solid rgba(50,47,48,.12)}}.actions{{display:flex;gap:6px;flex-wrap:wrap}}.note{{margin-top:24px;padding:14px 16px;border-radius:14px;background:rgba(238,105,88,.08);border:1px solid rgba(238,105,88,.25);color:#8f3f34}}.ok{{color:var(--pine);font-weight:700;margin-top:14px;min-height:20px}}
</style></head><body><main><h1>Fake Picstome web</h1><p>Local mock of Picstome running at <code>{base}</code> with fake photos. Use it to test Picstome Sync without the real API.</p>
<table><thead><tr><th>Gallery</th><th>Photos</th><th>Sync</th><th>Simulate remote changes</th></tr></thead><tbody>{rows}</tbody></table>
<div class="note">Deep links work when Picstome Sync is installed (or running from a dev build). After changing a remote gallery, open the app and press <strong>Update</strong>.</div><div class="ok" id="status"></div></main>
<script>
const status=document.getElementById('status');
for(const button of document.querySelectorAll('button[data-gallery]')){{
  button.addEventListener('click',async()=>{{
    status.textContent='Working…';
    const res=await fetch('/api/v1/dev/'+button.dataset.action,{{method:'POST',headers:{{'Content-Type':'application/json'}},body:JSON.stringify({{gallery_id:button.dataset.gallery}})}});
    const data=await res.json();
    status.textContent=res.ok?'Remote gallery updated: '+JSON.stringify(data):'Error: '+JSON.stringify(data);
    if(res.ok)setTimeout(()=>location.reload(),700);
  }});
}}
</script></body></html>"#,
        base = escape_html(&base)
    );
    Html(html).into_response()
}

async fn authorize(
    State(state): State<Arc<MockState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let nonce = params.get("nonce").cloned().unwrap_or_default();
    let client_name = params
        .get("client_name")
        .cloned()
        .unwrap_or_else(|| "unknown".into());
    let code: String = {
        let random: u128 = rand::random();
        format!("{random:032x}")
    };
    state.codes.write().await.insert(code.clone(), unix_now());
    let deep_link = format!(
        "picstome://auth?code={}&state={}",
        urlencode(&code),
        urlencode(&nonce)
    );
    let html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Authorize {client}</title></head><body style="font-family:sans-serif;padding:40px;background:#fff9ec;color:#322f30"><h1 style="color:#316d61">Authorize {client} on this PC?</h1><p>This is the fake Picstome authorization page.</p><p><a href="{link}" style="display:inline-block;padding:14px 18px;border-radius:12px;background:#316d61;color:#fff;text-decoration:none;font-weight:700">Authorize and open Picstome Sync</a></p><p style="color:#5f5b5c">If nothing happens, the app is not registered for the <code>picstome://</code> protocol.</p></body></html>"#,
        client = escape_html(&client_name),
        link = escape_html(&deep_link)
    );
    Html(html).into_response()
}

async fn dev_login(State(state): State<Arc<MockState>>) -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "token": state.token,
            "email": DEMO_EMAIL,
            "expires_at": (unix_now() + 30 * 24 * 3600).to_string(),
        }),
    )
}

async fn exchange(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> Response {
    let code = body.get("code").and_then(Value::as_str).unwrap_or_default();
    let created = state.codes.write().await.remove(code);
    let Some(created) = created else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"message": "Invalid code", "code": "invalid_code"}),
        );
    };
    if unix_now().saturating_sub(created) > 5 * 60 {
        return json_response(
            StatusCode::GONE,
            json!({"message": "Expired code", "code": "expired_code"}),
        );
    }
    json_response(
        StatusCode::OK,
        json!({
            "token": state.token,
            "email": DEMO_EMAIL,
            "expires_at": (unix_now() + 30 * 24 * 3600).to_string(),
        }),
    )
}

async fn revoke(State(state): State<Arc<MockState>>, headers: HeaderMap) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    json_response(StatusCode::OK, json!({"ok": true}))
}

async fn me(State(state): State<Arc<MockState>>, headers: HeaderMap) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    json_response(
        StatusCode::OK,
        json!({
            "email": DEMO_EMAIL,
            "display_name": "Desktop Demo",
            "avatar_url": format!("{}/covers/G456.svg?avatar=1", host_base(&headers)),
        }),
    )
}

async fn galleries(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    let search = params
        .get("search")
        .map(|value| value.trim().to_lowercase())
        .unwrap_or_default();
    let photoshoot = params
        .get("photoshoot_id")
        .and_then(|value| value.parse::<i64>().ok());
    let page = params
        .get("page")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let per_page = params
        .get("per_page")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(25)
        .clamp(1, 100);
    let galleries = state.galleries.read().await;
    let mut items: Vec<Value> = galleries
        .values()
        .filter(|gallery| search.is_empty() || gallery.name.to_lowercase().contains(&search))
        .filter(|gallery| photoshoot.is_none_or(|id| gallery.photoshoot_id == Some(id)))
        .map(|gallery| gallery_summary(gallery, &host_base(&headers)))
        .collect();
    items.sort_by(|a, b| {
        b.get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(
                a.get("updated_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
    });
    let total = items.len();
    let last_page = total.div_ceil(per_page).max(1);
    let start = (page - 1) * per_page;
    let data: Vec<Value> = items.into_iter().skip(start).take(per_page).collect();
    json_response(
        StatusCode::OK,
        json!({
            "data": data,
            "meta": {
                "current_page": page,
                "per_page": per_page,
                "last_page": last_page,
                "total": total,
            }
        }),
    )
}

/// Create a private gallery, optionally in a photoshoot. Mirrors
/// `POST /api/v1/galleries` from the v1 contract.
async fn create_gallery(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Untitled")
        .trim()
        .to_string();
    if name.is_empty() || name.chars().count() > 255 {
        return json_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "message": "The given data was invalid.",
                "errors": {"name": ["The name field is required."]},
                "code": "validation_error",
            }),
        );
    }
    let photoshoot_id = body.get("photoshoot_id").and_then(Value::as_i64);
    if let Some(id) = photoshoot_id {
        let galleries = state.galleries.read().await;
        if !galleries
            .values()
            .any(|gallery| gallery.photoshoot_id == Some(id))
        {
            return json_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "message": "The given data was invalid.",
                    "errors": {"photoshoot_id": ["The selected photoshoot id is invalid."]},
                    "code": "validation_error",
                }),
            );
        }
    }
    let expiration_date = match body.get("expiration_date") {
        Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        _ => Some("2026-12-27".to_string()),
    };
    let keep_original_size = body
        .get("keep_original_size")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let id = format!("G{}", state.next_id());
    let record = GalleryRecord {
        id: id.clone(),
        name,
        rev: 1,
        photos: Vec::new(),
        photoshoot_id,
        expiration_date,
        is_public: false,
        keep_original_size,
    };
    let summary = gallery_summary(&record, &host_base(&headers));
    state.galleries.write().await.insert(id, record);
    json_response(StatusCode::CREATED, json!({ "data": summary }))
}

/// A deterministic SVG cover: a colour band derived from the gallery id with
/// the gallery initial, so demo galleries are recognisable at a glance.
async fn cover(
    State(state): State<Arc<MockState>>,
    axum::extract::Path(cover): axum::extract::Path<String>,
) -> Response {
    let gallery_id = cover.trim_end_matches(".svg").to_string();
    let galleries = state.galleries.read().await;
    let Some(gallery) = galleries.get(&gallery_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let hue = sha256_hex(gallery.id.as_bytes())
        .bytes()
        .fold(0u32, |acc, byte| (acc * 31 + byte as u32) % 360);
    let initial = escape_html(&gallery.name.chars().next().unwrap_or('?').to_string());
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 120 120'>\
         <rect width='120' height='120' fill='hsl({hue},38%,52%)'/>\
         <circle cx='88' cy='34' r='16' fill='hsl({hue},60%,85%)'/>\
         <path d='M0 96 L38 58 L66 84 L84 68 L120 100 L120 120 L0 120Z' fill='hsl({hue},35%,30%)'/>\
         <text x='14' y='34' font-family='sans-serif' font-size='22' font-weight='700' fill='white'>{initial}</text></svg>"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "image/svg+xml")
        .body(axum::body::Body::from(svg))
        .unwrap()
}

async fn manifest(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    let gallery_id = params.get("gallery").cloned().unwrap_or_default();
    let galleries = state.galleries.read().await;
    let Some(gallery) = galleries.get(&gallery_id) else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
        );
    };
    let base = host_base(&headers);
    let photos: Vec<Value> = gallery
        .photos
        .iter()
        .map(|photo| manifest_photo(photo, &base, &gallery.id))
        .collect();
    json_response(
        StatusCode::OK,
        json!({
            "gallery_id": gallery.id,
            "name": gallery.name,
            "web_url": format!("{base}/galleries/{}", gallery.id),
            "rev": gallery.rev,
            "photos": photos,
        }),
    )
}

/// Common registration for both multipart and direct uploads. The caller holds
/// the galleries lock and passes the already-stored bytes and hash (multipart
/// recomputes it, direct uploads trust the client hash like the real server).
/// Returns the JSON body and whether a photo was created or a version added.
fn register_photo(
    state: &MockState,
    gallery: &mut GalleryRecord,
    filename: String,
    data: Vec<u8>,
    hash: String,
    include_unchanged: bool,
) -> (Value, bool) {
    let key = identity_key(&filename).unwrap_or_default();
    let existing = gallery
        .photos
        .iter()
        .position(|photo| photo.identity_key == key);

    if let Some(index) = existing {
        if gallery.photos[index].hash == hash {
            let photo = &gallery.photos[index];
            let mut response = json!({
                "id": photo.id,
                "filename": photo.filename,
                "rev": gallery.rev,
                "hash": photo.hash,
                "size": photo.data.len(),
                "version_count": photo.version_count,
                "version_number": photo.version_number,
            });
            // Direct uploads mirror the real server, which omits the flag.
            if include_unchanged {
                response["unchanged"] = json!(true);
            }
            return (response, false);
        }
        // Like Picstome: the new upload becomes the current version, name
        // included (a RAW uploaded after its JPEG would become what clients
        // see).
        let photo = &mut gallery.photos[index];
        photo.data = Arc::new(data);
        photo.hash = hash;
        photo.filename = filename;
        photo.version_count += 1;
        photo.version_number = photo.version_count;
        photo.updated_at = iso_now();
        let response = json!({
            "id": photo.id,
            "filename": photo.filename,
            "rev": gallery.rev + 1,
            "hash": photo.hash,
            "size": photo.data.len(),
            "version_count": photo.version_count,
            "version_number": photo.version_number,
        });
        state.touch(gallery);
        return (response, true);
    }

    let id = state.next_id();
    let mut photo = make_photo(
        format!("p{id}"),
        filename,
        &format!("upload-{id}"),
        data.len(),
        1,
    );
    photo.data = Arc::new(data);
    photo.hash = hash;
    let response = json!({
        "id": photo.id,
        "filename": photo.filename,
        "rev": gallery.rev + 1,
        "hash": photo.hash,
        "size": photo.data.len(),
        "version_count": 1,
        "version_number": 1,
    });
    gallery.photos.push(photo);
    state.touch(gallery);
    (response, true)
}

async fn upload_photo(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    state.multipart_calls.fetch_add(1, Ordering::SeqCst);

    let mut gallery_id = String::new();
    let mut filename = String::new();
    let mut data: Vec<u8> = Vec::new();

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or_default().to_string();
        if name == "gallery_id" {
            gallery_id = field.text().await.unwrap_or_default();
        } else if name == "file" {
            filename = field.file_name().unwrap_or_default().to_string();
            data = field
                .bytes()
                .await
                .map(|bytes| bytes.to_vec())
                .unwrap_or_default();
        }
    }

    if identity_key(&filename).is_none() {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"message": "Invalid filename", "code": "invalid_filename"}),
        );
    }

    let hash = sha256_hex(&data);
    let mut galleries = state.galleries.write().await;
    let Some(gallery) = galleries.get_mut(&gallery_id) else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
        );
    };

    let (response, _) = register_photo(&state, gallery, filename, data, hash, true);
    json_response(StatusCode::OK, response)
}

fn mime_for(filename: &str) -> &'static str {
    match crate::identity::extension_of(filename).as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "tiff" => "image/tiff",
        "dng" => "image/x-adobe-dng",
        "cr3" => "image/x-canon-cr3",
        "cr2" => "image/x-canon-cr2",
        "arw" => "image/x-sony-arw",
        "nef" => "image/x-nikon-nef",
        "raf" => "image/x-fuji-raf",
        "orf" => "image/x-olympus-orf",
        "rw2" => "image/x-panasonic-rw2",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "ogg" => "video/ogg",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Consume one injected failure, if any are queued.
fn take_failure(counter: &AtomicU32) -> bool {
    let mut current = counter.load(Ordering::SeqCst);
    loop {
        if current == 0 {
            return false;
        }
        match counter.compare_exchange(current, current - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
}

fn xml_error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = format!(
        "<Error><Code>{}</Code><Message>{}</Message></Error>",
        escape_html(code),
        escape_html(message)
    );
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/xml")
        .body(Body::from(body))
        .unwrap()
}

fn validation_error(field: &str) -> Response {
    json_response(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({
            "message": "The given data was invalid.",
            "errors": {field: ["The field is invalid."]},
            "code": "validation_error",
        }),
    )
}

fn validation_body(body: &Value) -> Option<String> {
    let gallery_id = body.get("gallery_id").and_then(Value::as_str);
    let filename = body.get("filename").and_then(Value::as_str);
    let size = body.get("size").and_then(Value::as_u64);
    let hash = body.get("hash").and_then(Value::as_str);
    if gallery_id.is_none_or(str::is_empty) {
        return Some("gallery_id".into());
    }
    if filename.is_none_or(str::is_empty) {
        return Some("filename".into());
    }
    match size {
        Some(size) if size > 0 => {}
        _ => return Some("size".into()),
    }
    match hash {
        Some(hash) if hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) => {}
        _ => return Some("hash".into()),
    }
    None
}

/// `complete` has no filename, but does have the storage `path`.
fn validation_complete(body: &Value) -> Option<String> {
    let gallery_id = body.get("gallery_id").and_then(Value::as_str);
    let path = body.get("path").and_then(Value::as_str);
    let size = body.get("size").and_then(Value::as_u64);
    let hash = body.get("hash").and_then(Value::as_str);
    if gallery_id.is_none_or(str::is_empty) {
        return Some("gallery_id".into());
    }
    if path.is_none_or(str::is_empty) {
        return Some("path".into());
    }
    match size {
        Some(size) if size > 0 => {}
        _ => return Some("size".into()),
    }
    match hash {
        Some(hash) if hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) => {}
        _ => return Some("hash".into()),
    }
    None
}

/// `POST /api/v1/photos/sign`: hand out a pre-signed URL for a direct upload.
async fn sign_upload(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    state.sign_calls.fetch_add(1, Ordering::SeqCst);

    if let Some(field) = validation_body(&body) {
        return validation_error(&field);
    }
    let gallery_id = body["gallery_id"].as_str().unwrap_or_default().to_string();
    let filename = body["filename"].as_str().unwrap_or_default().to_string();
    let size = body["size"].as_u64().unwrap_or_default();
    let hash = body["hash"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();

    let base = host_base(&headers);
    {
        let galleries = state.galleries.read().await;
        let Some(gallery) = galleries.get(&gallery_id) else {
            return json_response(
                StatusCode::NOT_FOUND,
                json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
            );
        };
        if identity_key(&filename).is_none() {
            return json_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"message": "Invalid filename", "code": "invalid_filename"}),
            );
        }
        let key = identity_key(&filename).unwrap_or_default();
        if let Some(photo) = gallery
            .photos
            .iter()
            .find(|photo| photo.identity_key == key && photo.hash == hash)
        {
            return json_response(
                StatusCode::OK,
                json!({
                    "id": photo.id,
                    "filename": photo.filename,
                    "rev": gallery.rev,
                    "hash": photo.hash,
                    "size": photo.data.len(),
                    "version_count": photo.version_count,
                    "version_number": photo.version_number,
                    "unchanged": true,
                }),
            );
        }
    }

    // Storage unavailable: nothing left to sign, clients fall back to multipart.
    if state.direct_uploads == DirectUploadMode::Unavailable {
        return json_response(StatusCode::OK, json!({"unchanged": false, "direct": false}));
    }

    if size > 5 * 1024 * 1024 * 1024 {
        return json_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"message": "File too large", "code": "file_too_large"}),
        );
    }

    let token = format!("{:032x}", rand::random::<u128>());
    let content_type = mime_for(&filename);
    state.pending.write().await.insert(
        token.clone(),
        PendingUpload {
            gallery_id,
            filename: filename.clone(),
            content_type: content_type.to_string(),
            data: None,
        },
    );
    json_response(
        StatusCode::OK,
        json!({
            "unchanged": false,
            "direct": true,
            "method": "PUT",
            "url": format!("{base}/s3-tmp/{token}?X-Amz-Signature=fake"),
            "headers": {"Content-Type": content_type},
            "path": token,
            "expires_in": 3600,
        }),
    )
}

/// `PUT /s3-tmp/:path`: the fake pre-signed storage endpoint. It intentionally
/// skips Bearer auth (and, like S3, rejects requests that carry one).
async fn put_storage(
    State(state): State<Arc<MockState>>,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    state.put_calls.fetch_add(1, Ordering::SeqCst);

    if headers.contains_key(AUTHORIZATION) {
        return xml_error(
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            "Unsupported Authorization header",
        );
    }
    if headers
        .get(TRANSFER_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        return xml_error(
            StatusCode::LENGTH_REQUIRED,
            "MissingContentLength",
            "You must provide the Content-Length HTTP header.",
        );
    }

    let mut pending = state.pending.write().await;
    let Some(upload) = pending.get_mut(&path) else {
        return xml_error(StatusCode::FORBIDDEN, "AccessDenied", "Request has expired");
    };

    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if content_type != upload.content_type {
        return xml_error(
            StatusCode::FORBIDDEN,
            "SignatureDoesNotMatch",
            "The request signature we calculated does not match the signature you provided.",
        );
    }

    if take_failure(&state.fail_next_puts) {
        return xml_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            "We encountered an internal error. Please try again.",
        );
    }

    upload.data = Some(body.to_vec());
    StatusCode::OK.into_response()
}

/// `POST /api/v1/photos/complete`: register the bytes uploaded to storage.
async fn complete_upload(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    state.complete_calls.fetch_add(1, Ordering::SeqCst);

    if let Some(field) = validation_complete(&body) {
        return validation_error(&field);
    }
    let gallery_id = body["gallery_id"].as_str().unwrap_or_default().to_string();
    let path = body["path"].as_str().unwrap_or_default().to_string();
    let size = body["size"].as_u64().unwrap_or_default();
    let hash = body["hash"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();

    {
        let galleries = state.galleries.read().await;
        if !galleries.contains_key(&gallery_id) {
            return json_response(
                StatusCode::NOT_FOUND,
                json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
            );
        }
    }

    let mut pending = state.pending.write().await;
    let Some(upload) = pending.get(&path) else {
        return json_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"message": "Invalid upload", "code": "invalid_upload"}),
        );
    };
    if upload.gallery_id != gallery_id {
        return json_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"message": "Invalid upload", "code": "invalid_upload"}),
        );
    }
    let Some(data) = upload.data.clone() else {
        return json_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"message": "Upload missing", "code": "upload_missing"}),
        );
    };
    let filename = upload.filename.clone();

    if take_failure(&state.fail_next_completes_with_integrity_error) || data.len() as u64 != size {
        pending.remove(&path);
        return json_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"message": "Upload integrity error", "code": "upload_integrity_error"}),
        );
    }

    let status = {
        let mut galleries = state.galleries.write().await;
        let Some(gallery) = galleries.get_mut(&gallery_id) else {
            return json_response(
                StatusCode::NOT_FOUND,
                json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
            );
        };
        let (response, changed) = register_photo(&state, gallery, filename, data, hash, false);
        (
            if changed {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            response,
        )
    };
    pending.remove(&path);
    json_response(status.0, status.1)
}

async fn delete_photos(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    let gallery_id = body
        .get("gallery_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ids: Vec<String> = body
        .get("photo_ids")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut galleries = state.galleries.write().await;
    let Some(gallery) = galleries.get_mut(&gallery_id) else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
        );
    };

    let mut deleted = Vec::new();
    let mut not_found = Vec::new();
    for id in ids {
        if let Some(index) = gallery.photos.iter().position(|photo| photo.id == id) {
            gallery.photos.remove(index);
            deleted.push(id);
        } else {
            not_found.push(id);
        }
    }
    if !deleted.is_empty() {
        state.touch(gallery);
    }
    json_response(
        StatusCode::OK,
        json!({"deleted": deleted, "not_found": not_found, "rev": gallery.rev}),
    )
}

async fn file(
    State(state): State<Arc<MockState>>,
    AxumPath((gallery_id, photo_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let (data, hash) = {
        let galleries = state.galleries.read().await;
        let Some(gallery) = galleries.get(&gallery_id) else {
            return (StatusCode::NOT_FOUND, "Not found").into_response();
        };
        let Some(photo) = gallery.photos.iter().find(|photo| photo.id == photo_id) else {
            return (StatusCode::NOT_FOUND, "Not found").into_response();
        };
        (photo.data.clone(), photo.hash.clone())
    };

    if let Some(expires) = params
        .get("expires")
        .and_then(|value| value.parse::<u64>().ok())
    {
        if let Some(sig) = params.get("sig") {
            let expected = sha256_hex(format!("{gallery_id}:{photo_id}:{expires}").as_bytes());
            if sig != &expected {
                return (StatusCode::FORBIDDEN, "Bad signature").into_response();
            }
        }
    }

    let total = data.len();
    let etag = format!("\"{hash}\"");

    if let Some(range) = headers.get(RANGE).and_then(|value| value.to_str().ok()) {
        let range = range.trim_start_matches("bytes=");
        let mut parts = range.split('-');
        let start = parts
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let end = parts
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(total.saturating_sub(1))
            .min(total.saturating_sub(1));
        if start > end {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            response.headers_mut().insert(
                CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{total}")).unwrap(),
            );
            return response;
        }
        let chunk = data[start..=end].to_vec();
        let length = chunk.len();
        let mut response = Response::new(Body::from(chunk));
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        let headers = response.headers_mut();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        headers.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&length.to_string()).unwrap(),
        );
        headers.insert(
            CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")).unwrap(),
        );
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(ETAG, HeaderValue::from_str(&etag).unwrap());
        return response;
    }

    let mut response = Response::new(Body::from((*data).clone()));
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&total.to_string()).unwrap(),
    );
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(ETAG, HeaderValue::from_str(&etag).unwrap());
    response
}

async fn dev_reset(State(state): State<Arc<MockState>>) -> Response {
    *state.galleries.write().await = seed_galleries(state.photo_size);
    json_response(StatusCode::OK, json!({"ok": true}))
}

async fn dev_add(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> Response {
    let gallery_id = body
        .get("gallery_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut galleries = state.galleries.write().await;
    let Some(gallery) = galleries.get_mut(&gallery_id) else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
        );
    };
    let id = state.next_id();
    let filename = body
        .get("filename")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("NEW_{id:04}.jpg"));
    let photo = make_photo(
        format!("p{id}"),
        filename.clone(),
        &format!("remote-new-{id}"),
        state.photo_size,
        1,
    );
    gallery.photos.push(photo);
    state.touch(gallery);
    json_response(
        StatusCode::OK,
        json!({"ok": true, "photo": {"filename": filename}}),
    )
}

async fn dev_bump(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> Response {
    let gallery_id = body
        .get("gallery_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let photo_id = body.get("photo_id").and_then(Value::as_str);
    let mut galleries = state.galleries.write().await;
    let Some(gallery) = galleries.get_mut(&gallery_id) else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
        );
    };
    let Some(photo) = gallery
        .photos
        .iter_mut()
        .find(|photo| photo_id.map(|id| id == photo.id).unwrap_or(true))
    else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "No photos", "code": "not_found"}),
        );
    };
    let next_version = photo.version_count + 1;
    let size = photo.data.len();
    let data = Arc::new(photo_bytes(&format!("{}:{next_version}", photo.id), size));
    photo.hash = sha256_hex(&data);
    photo.data = data;
    photo.version_count = next_version;
    photo.version_number = next_version;
    photo.updated_at = iso_now();
    let response = json!({
        "ok": true,
        "photo": {
            "id": photo.id,
            "filename": photo.filename,
            "version_count": photo.version_count,
        }
    });
    state.touch(gallery);
    json_response(StatusCode::OK, response)
}

async fn dev_remove(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> Response {
    let gallery_id = body
        .get("gallery_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let photo_id = body.get("photo_id").and_then(Value::as_str);
    let mut galleries = state.galleries.write().await;
    let Some(gallery) = galleries.get_mut(&gallery_id) else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
        );
    };
    let index = match photo_id {
        Some(id) => gallery.photos.iter().position(|photo| photo.id == id),
        None => gallery.photos.len().checked_sub(1),
    };
    let Some(index) = index else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "No photos", "code": "not_found"}),
        );
    };
    let removed = gallery.photos.remove(index);
    state.touch(gallery);
    json_response(
        StatusCode::OK,
        json!({"ok": true, "photo": {"id": removed.id, "filename": removed.filename}}),
    )
}

async fn dev_remove_gallery(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    let gallery_id = body
        .get("gallery_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let removed = state.galleries.write().await.remove(&gallery_id);
    if removed.is_some() {
        json_response(StatusCode::OK, json!({"removed": gallery_id}))
    } else {
        json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
        )
    }
}

/// Read-only view of a gallery's stored settings, for end-to-end checks.
/// The real API does not expose `keep_original_size`, so this is dev-only.
async fn dev_gallery(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if !is_authorized(&headers, &state) {
        return unauthorized();
    }
    let gallery_id = params.get("gallery").cloned().unwrap_or_default();
    let galleries = state.galleries.read().await;
    let Some(gallery) = galleries.get(&gallery_id) else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message": "Unknown gallery", "code": "unknown_gallery"}),
        );
    };
    json_response(
        StatusCode::OK,
        json!({
            "id": gallery.id,
            "name": gallery.name,
            "photoshoot_id": gallery.photoshoot_id,
            "keep_original_size": gallery.keep_original_size,
        }),
    )
}

pub async fn start_mock_server(options: MockServerOptions) -> std::io::Result<MockServer> {
    let state = Arc::new(MockState::new(
        options.photo_size,
        options.token.clone(),
        options.direct_uploads,
    ));

    let mut app = Router::new()
        .route("/", get(home))
        .route("/authorize", get(authorize))
        .route("/api/v1/dev/login", post(dev_login))
        .route("/api/v1/dev/reset", post(dev_reset))
        .route("/api/v1/dev/add", post(dev_add))
        .route("/api/v1/dev/bump", post(dev_bump))
        .route("/api/v1/dev/remove", post(dev_remove))
        .route("/api/v1/dev/remove-gallery", post(dev_remove_gallery))
        .route("/api/v1/dev/gallery", get(dev_gallery))
        .route("/api/v1/tokens/exchange", post(exchange))
        .route("/api/v1/tokens/revoke", post(revoke))
        .route("/api/v1/me", get(me))
        .route("/api/v1/galleries", get(galleries).post(create_gallery))
        .route("/api/v1/manifest", get(manifest))
        .route("/api/v1/photos", post(upload_photo).delete(delete_photos))
        .route("/files/:gallery/:photo", get(file))
        .route("/covers/:cover", get(cover));
    if options.direct_uploads != DirectUploadMode::Unsupported {
        app = app
            .route("/api/v1/photos/sign", post(sign_upload))
            .route("/api/v1/photos/complete", post(complete_upload))
            .route(
                "/s3-tmp/:path",
                put(put_storage).layer(DefaultBodyLimit::disable()),
            );
    }
    let app = app.with_state(state.clone());

    let listener = tokio::net::TcpListener::bind((options.host.as_str(), options.port)).await?;
    let address = listener.local_addr()?;
    let url = format!("http://{}", address);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    Ok(MockServer {
        url,
        token: options.token,
        state,
        shutdown: Some(shutdown_tx),
        handle,
    })
}

#[cfg(test)]
mod direct_upload_tests {
    use super::*;
    use reqwest::Client;

    async fn start(mode: DirectUploadMode) -> MockServer {
        start_mock_server(MockServerOptions {
            direct_uploads: mode,
            ..Default::default()
        })
        .await
        .expect("mock server")
    }

    fn client(mock: &MockServer) -> Client {
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", mock.token)).unwrap(),
        );
        Client::builder().default_headers(headers).build().unwrap()
    }

    fn sha256_hex_str(data: &[u8]) -> String {
        sha256_hex(data)
    }

    fn payload(size: usize) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF];
        bytes.resize(size, 7);
        bytes
    }

    async fn sign(
        client: &Client,
        mock: &MockServer,
        gallery_id: &str,
        filename: &str,
        size: usize,
        hash: &str,
    ) -> reqwest::Response {
        client
            .post(format!("{}/api/v1/photos/sign", mock.url))
            .json(&json!({
                "gallery_id": gallery_id,
                "filename": filename,
                "size": size,
                "hash": hash,
            }))
            .send()
            .await
            .unwrap()
    }

    async fn complete(
        client: &Client,
        mock: &MockServer,
        gallery_id: &str,
        path: &str,
        size: usize,
        hash: &str,
    ) -> reqwest::Response {
        client
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({
                "gallery_id": gallery_id,
                "path": path,
                "size": size,
                "hash": hash,
            }))
            .send()
            .await
            .unwrap()
    }

    async fn sign_and_put(
        client: &Client,
        mock: &MockServer,
        gallery_id: &str,
        filename: &str,
        data: &[u8],
        hash: &str,
    ) -> String {
        let signed = sign(client, mock, gallery_id, filename, data.len(), hash)
            .await
            .json::<Value>()
            .await
            .unwrap();
        let response = put(
            signed["url"].as_str().unwrap(),
            signed["headers"]["Content-Type"].as_str().unwrap(),
            data,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        signed["path"].as_str().unwrap().to_string()
    }

    fn body_code(body: &Value) -> String {
        body["code"].as_str().unwrap_or_default().to_string()
    }

    /// The pre-signed PUT must not carry the API Bearer token.
    async fn put(url: &str, content_type: &str, data: &[u8]) -> reqwest::Response {
        Client::new()
            .put(url)
            .header(CONTENT_TYPE, content_type)
            .body(data.to_vec())
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn direct_upload_flow_creates_photo_and_is_unchanged_on_repeat() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(1024);
        let hash = sha256_hex_str(&data);

        let signed: Value = sign(&http, &mock, "G123", "DIRECT_0001.jpg", data.len(), &hash)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(signed["direct"], true);
        assert_eq!(signed["method"], "PUT");
        assert_eq!(signed["headers"]["Content-Type"], "image/jpeg");
        assert_eq!(signed["expires_in"], 3600);
        let url = signed["url"].as_str().unwrap().to_string();
        let path = signed["path"].as_str().unwrap().to_string();

        let response = put(&url, "image/jpeg", &data).await;
        assert_eq!(response.status(), StatusCode::OK);

        let completed = http
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({
                "gallery_id": "G123",
                "path": path,
                "size": data.len(),
                "hash": hash,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(completed.status(), StatusCode::CREATED);
        let body: Value = completed.json().await.unwrap();
        assert_eq!(body["hash"], hash);

        let manifest: Value = http
            .get(format!("{}/api/v1/manifest?gallery=G123", mock.url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let photo = manifest["photos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|photo| photo["filename"] == "DIRECT_0001.jpg")
            .expect("uploaded photo in manifest");
        assert_eq!(photo["hash"], hash);
        assert_eq!(photo["size"], data.len());

        // Signing again with the same name and hash reports nothing to do.
        let again: Value = sign(&http, &mock, "G123", "DIRECT_0001.jpg", data.len(), &hash)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(again["unchanged"], true);
        assert_eq!(again["direct"], Value::Null);

        assert_eq!(mock.state.sign_calls.load(Ordering::SeqCst), 2);
        assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 1);
        assert_eq!(mock.state.complete_calls.load(Ordering::SeqCst), 1);
        mock.close().await;
    }

    #[tokio::test]
    async fn put_rejects_authorization_header() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(64);
        let hash = sha256_hex_str(&data);
        let signed: Value = sign(&http, &mock, "G123", "AUTH_0001.jpg", data.len(), &hash)
            .await
            .json()
            .await
            .unwrap();
        let response = Client::new()
            .put(signed["url"].as_str().unwrap())
            .header(CONTENT_TYPE, "image/jpeg")
            .header(AUTHORIZATION, format!("Bearer {}", mock.token))
            .body(data)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        mock.close().await;
    }

    #[tokio::test]
    async fn put_rejects_chunked_body() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(64);
        let hash = sha256_hex_str(&data);
        let signed: Value = sign(&http, &mock, "G123", "CHUNK_0001.jpg", data.len(), &hash)
            .await
            .json()
            .await
            .unwrap();
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![Ok(Bytes::from(data))];
        let body = reqwest::Body::wrap_stream(futures::stream::iter(chunks));
        let response = Client::new()
            .put(signed["url"].as_str().unwrap())
            .header(CONTENT_TYPE, "image/jpeg")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::LENGTH_REQUIRED);
        let text = response.text().await.unwrap();
        assert!(text.contains("MissingContentLength"), "{text}");
        mock.close().await;
    }

    #[tokio::test]
    async fn complete_rejects_unknown_path_and_missing_bytes() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(128);
        let hash = sha256_hex_str(&data);

        let unknown = http
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({
                "gallery_id": "G123",
                "path": "does-not-exist",
                "size": data.len(),
                "hash": hash,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: Value = unknown.json().await.unwrap();
        assert_eq!(body["code"], "invalid_upload");

        let signed: Value = sign(&http, &mock, "G123", "MISSING_0001.jpg", data.len(), &hash)
            .await
            .json()
            .await
            .unwrap();
        let path = signed["path"].as_str().unwrap();
        let missing = http
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({
                "gallery_id": "G123",
                "path": path,
                "size": data.len(),
                "hash": hash,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: Value = missing.json().await.unwrap();
        assert_eq!(body["code"], "upload_missing");

        // The pending upload was not discarded: a PUT can still complete it.
        assert_eq!(mock.state.pending.read().await.len(), 1);
        mock.close().await;
    }

    #[tokio::test]
    async fn complete_size_mismatch_removes_pending_upload() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(256);
        let hash = sha256_hex_str(&data);
        let signed: Value = sign(&http, &mock, "G123", "SIZE_0001.jpg", data.len(), &hash)
            .await
            .json()
            .await
            .unwrap();
        let url = signed["url"].as_str().unwrap().to_string();
        let path = signed["path"].as_str().unwrap().to_string();
        put(&url, "image/jpeg", &data).await;

        let completed = http
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({
                "gallery_id": "G123",
                "path": path,
                "size": data.len() + 1,
                "hash": hash,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(completed.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: Value = completed.json().await.unwrap();
        assert_eq!(body["code"], "upload_integrity_error");

        let retry = http
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({
                "gallery_id": "G123",
                "path": path,
                "size": data.len(),
                "hash": sha256_hex_str(&data),
            }))
            .send()
            .await
            .unwrap();
        let body: Value = retry.json().await.unwrap();
        assert_eq!(body["code"], "invalid_upload");
        mock.close().await;
    }

    #[tokio::test]
    async fn unavailable_mode_answers_direct_false() {
        let mock = start(DirectUploadMode::Unavailable).await;
        let http = client(&mock);
        let data = payload(16);
        let hash = sha256_hex_str(&data);
        let response = sign(&http, &mock, "G123", "OFF_0001.jpg", data.len(), &hash).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["direct"], false);
        assert_eq!(body["unchanged"], false);
        mock.close().await;
    }

    #[tokio::test]
    async fn unavailable_mode_still_reports_unchanged_photos() {
        let mock = start(DirectUploadMode::Unavailable).await;
        let http = client(&mock);
        let manifest: Value = http
            .get(format!("{}/api/v1/manifest?gallery=G123", mock.url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let photo = &manifest["photos"][0];
        let filename = photo["filename"].as_str().unwrap().to_string();
        let hash = photo["hash"].as_str().unwrap().to_string();
        let size = photo["size"].as_u64().unwrap();

        let response = sign(&http, &mock, "G123", &filename, size as usize, &hash).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["unchanged"], true);
        assert_eq!(body["hash"], hash);
        assert_eq!(body["direct"], Value::Null);
        mock.close().await;
    }

    #[tokio::test]
    async fn unsupported_mode_has_no_direct_upload_routes() {
        let mock = start(DirectUploadMode::Unsupported).await;
        let http = client(&mock);
        let data = payload(16);
        let hash = sha256_hex_str(&data);
        let response = sign(&http, &mock, "G123", "OLD_0001.jpg", data.len(), &hash).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        mock.close().await;
    }

    #[tokio::test]
    async fn injected_failures_decrement_and_recover() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(64);
        let hash = sha256_hex_str(&data);
        mock.state.fail_next_puts.store(1, Ordering::SeqCst);

        let signed: Value = sign(&http, &mock, "G123", "FAIL_0001.jpg", data.len(), &hash)
            .await
            .json()
            .await
            .unwrap();
        let url = signed["url"].as_str().unwrap().to_string();
        let path = signed["path"].as_str().unwrap().to_string();

        let failed = put(&url, "image/jpeg", &data).await;
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(mock.state.fail_next_puts.load(Ordering::SeqCst), 0);

        let missing = http
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({"gallery_id": "G123", "path": path, "size": data.len(), "hash": hash}))
            .send()
            .await
            .unwrap();
        let body: Value = missing.json().await.unwrap();
        assert_eq!(body["code"], "upload_missing");

        // A retried PUT now succeeds.
        assert_eq!(
            put(&url, "image/jpeg", &data).await.status(),
            StatusCode::OK
        );

        mock.state
            .fail_next_completes_with_integrity_error
            .store(1, Ordering::SeqCst);
        let failed_complete = http
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({"gallery_id": "G123", "path": path, "size": data.len(), "hash": hash}))
            .send()
            .await
            .unwrap();
        assert_eq!(failed_complete.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: Value = failed_complete.json().await.unwrap();
        assert_eq!(body["code"], "upload_integrity_error");
        assert_eq!(
            mock.state
                .fail_next_completes_with_integrity_error
                .load(Ordering::SeqCst),
            0
        );

        // The failed complete discarded the pending upload.
        let retry = complete(&http, &mock, "G123", &path, data.len(), &hash).await;
        assert_eq!(retry.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: Value = retry.json().await.unwrap();
        assert_eq!(body_code(&body), "invalid_upload");
        mock.close().await;
    }

    async fn photo_ref(mock: &MockServer, http: &Client, index: usize) -> (String, String, usize) {
        let manifest: Value = http
            .get(format!("{}/api/v1/manifest?gallery=G123", mock.url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let photo = &manifest["photos"][index];
        (
            photo["filename"].as_str().unwrap().to_string(),
            photo["hash"].as_str().unwrap().to_string(),
            photo["size"].as_u64().unwrap() as usize,
        )
    }

    #[tokio::test]
    async fn sign_and_complete_validation_errors() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(16);
        let hash = sha256_hex_str(&data);

        // Missing field.
        let response = http
            .post(format!("{}/api/v1/photos/sign", mock.url))
            .json(&json!({"gallery_id": "G123", "filename": "V.jpg", "size": 1}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "validation_error"
        );

        // Hash that is not 64 hex chars.
        let response = sign(&http, &mock, "G123", "V.jpg", data.len(), "abc").await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "validation_error"
        );

        // Size that is not a positive integer.
        let response = sign(&http, &mock, "G123", "V.jpg", 0, &hash).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "validation_error"
        );

        // complete: missing field and bad hash.
        let response = http
            .post(format!("{}/api/v1/photos/complete", mock.url))
            .json(&json!({"gallery_id": "G123", "path": "x", "size": 1}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "validation_error"
        );
        let response = complete(&http, &mock, "G123", "x", data.len(), "nope").await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "validation_error"
        );
        mock.close().await;
    }

    #[tokio::test]
    async fn sign_and_complete_reject_unknown_gallery() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(16);
        let hash = sha256_hex_str(&data);

        let response = sign(&http, &mock, "G_NOPE", "G.jpg", data.len(), &hash).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "unknown_gallery"
        );

        let response = complete(&http, &mock, "G_NOPE", "whatever", data.len(), &hash).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "unknown_gallery"
        );
        mock.close().await;
    }

    #[tokio::test]
    async fn sign_rejects_bad_filename_and_oversized_file() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(16);
        let hash = sha256_hex_str(&data);

        let response = sign(&http, &mock, "G123", ".hidden.jpg", data.len(), &hash).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "invalid_filename"
        );

        let too_big = 5 * 1024 * 1024 * 1024 + 1;
        let response = sign(&http, &mock, "G123", "BIG_0001.jpg", too_big, &hash).await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "file_too_large"
        );
        mock.close().await;
    }

    #[tokio::test]
    async fn put_rejects_unknown_path_and_wrong_content_type() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(16);
        let hash = sha256_hex_str(&data);

        let response = put(
            &format!("{}/s3-tmp/unknown?X-Amz-Signature=fake", mock.url),
            "image/jpeg",
            &data,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.text().await.unwrap().contains("AccessDenied"));

        let signed: Value = sign(&http, &mock, "G123", "SIG_0001.jpg", data.len(), &hash)
            .await
            .json()
            .await
            .unwrap();
        let response = put(signed["url"].as_str().unwrap(), "video/mp4", &data).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response
            .text()
            .await
            .unwrap()
            .contains("SignatureDoesNotMatch"));
        mock.close().await;
    }

    #[tokio::test]
    async fn complete_rejects_path_from_another_gallery() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(16);
        let hash = sha256_hex_str(&data);
        let path = sign_and_put(&http, &mock, "G123", "CROSS_0001.jpg", &data, &hash).await;

        let response = complete(&http, &mock, "G456", &path, data.len(), &hash).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_code(&response.json::<Value>().await.unwrap()),
            "invalid_upload"
        );
        mock.close().await;
    }

    #[tokio::test]
    async fn complete_creates_a_new_version_and_reports_unchanged_without_flag() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(300);
        let hash = sha256_hex_str(&data);
        let path = sign_and_put(&http, &mock, "G123", "VER_0001.jpg", &data, &hash).await;

        let created = complete(&http, &mock, "G123", &path, data.len(), &hash).await;
        assert_eq!(created.status(), StatusCode::CREATED);

        // Same identity key, new bytes/hash: a new version.
        let data2 = payload(400);
        let hash2 = sha256_hex_str(&data2);
        let path2 = sign_and_put(&http, &mock, "G123", "VER_0001.jpg", &data2, &hash2).await;
        let versioned = complete(&http, &mock, "G123", &path2, data2.len(), &hash2).await;
        assert_eq!(versioned.status(), StatusCode::CREATED);
        let body: Value = versioned.json().await.unwrap();
        assert_eq!(body["version_count"], 2);
        assert_eq!(body["hash"], hash2);

        // Same name and the current hash: 200 without `unchanged`. Sign with a
        // different hash to obtain a storage path, then complete with the
        // current hash (the server trusts the client hash).
        let other_hash = sha256_hex_str(b"another");
        let signed: Value = sign(
            &http,
            &mock,
            "G123",
            "VER_0001.jpg",
            data2.len(),
            &other_hash,
        )
        .await
        .json()
        .await
        .unwrap();
        let response = put(signed["url"].as_str().unwrap(), "image/jpeg", &data2).await;
        assert_eq!(response.status(), StatusCode::OK);
        let path3 = signed["path"].as_str().unwrap();
        let unchanged = complete(&http, &mock, "G123", path3, data2.len(), &hash2).await;
        assert_eq!(unchanged.status(), StatusCode::OK);
        let body: Value = unchanged.json().await.unwrap();
        assert_eq!(body["hash"], hash2);
        assert!(body.get("unchanged").is_none(), "{body}");
        mock.close().await;
    }

    #[tokio::test]
    async fn sign_accepts_an_uppercase_hash_for_an_existing_photo() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let (filename, hash, size) = photo_ref(&mock, &http, 0).await;
        let response = sign(
            &http,
            &mock,
            "G123",
            &filename,
            size,
            &hash.to_ascii_uppercase(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["unchanged"], true);
        assert_eq!(body["hash"], hash);
        mock.close().await;
    }

    #[tokio::test]
    async fn put_accepts_bodies_larger_than_the_default_limit() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(3 * 1024 * 1024);
        let hash = sha256_hex_str(&data);
        let path = sign_and_put(&http, &mock, "G123", "BIG_BODY_0001.jpg", &data, &hash).await;

        let completed = complete(&http, &mock, "G123", &path, data.len(), &hash).await;
        assert_eq!(completed.status(), StatusCode::CREATED);
        mock.close().await;
    }

    #[tokio::test]
    async fn multipart_upload_is_counted() {
        let mock = start(DirectUploadMode::Direct).await;
        let http = client(&mock);
        let data = payload(64);
        let response = http
            .post(format!("{}/api/v1/photos", mock.url))
            .multipart(
                reqwest::multipart::Form::new()
                    .text("gallery_id", "G123")
                    .part(
                        "file",
                        reqwest::multipart::Part::bytes(data)
                            .file_name("MULTI_0001.jpg")
                            .mime_str("image/jpeg")
                            .unwrap(),
                    ),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(mock.state.multipart_calls.load(Ordering::SeqCst), 1);
        mock.close().await;
    }
}
