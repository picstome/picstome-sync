use std::io::SeekFrom;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_LENGTH};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, Method, Response};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::RwLock;
use tokio_util::io::ReaderStream;
use url::Url;

use crate::error::{CoreError, CoreResult};
use crate::model::{
    DeleteResponse, GalleryPage, GallerySummary, Manifest, TokenResponse, UploadResponse,
    CLIENT_NAME, DEFAULT_API_BASE,
};
use crate::sanitize::urlencode;
use crate::transfer::ProgressFn;

/// Read size for streamed uploads. The default 4 KiB turns a 40 MB RAW into
/// ten thousand tiny reads and progress callbacks.
const UPLOAD_BUFFER_BYTES: usize = 256 * 1024;

/// Largest file the server accepts (same cap as the web uploader). Checked
/// before touching the disk so an oversized file is skipped without hashing it.
pub const MAX_UPLOAD_BYTES: u64 = 5 * 1024 * 1024 * 1024;
/// A presigned URL can expire or the PUT can fail transiently: sign again and
/// re-upload the bytes. Three attempts is enough for a flaky link without
/// turning a broken upload into a long loop.
const MAX_DIRECT_ATTEMPTS: u32 = 3;
/// `complete` has no body to re-send, so transient failures (network, 5xx) are
/// retried in place before falling back to a full re-sign.
const MAX_COMPLETE_ATTEMPTS: u32 = 3;

fn valid_image_header(filename: &str, header: &[u8]) -> bool {
    match crate::identity::extension_of(filename).as_str() {
        "jpg" | "jpeg" => header.starts_with(&[0xFF, 0xD8, 0xFF]),
        "png" => header.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "tiff" | "tif" | "dng" => header.starts_with(b"II*\0") || header.starts_with(b"MM\0*"),
        _ => true,
    }
}

/// Reject empty, truncated or mismatched files before they create a broken
/// version on the server. The size check also catches files being rewritten by
/// another application while a sync is running.
async fn open_upload_file(
    filename: &str,
    file_path: &Path,
    expected_size: u64,
) -> CoreResult<tokio::fs::File> {
    if expected_size == 0 {
        return Err(CoreError::InvalidData(format!(
            "{filename} is empty; upload skipped"
        )));
    }

    let mut file = tokio::fs::File::open(file_path).await?;
    let actual = file.metadata().await?.len();
    if actual != expected_size {
        return Err(CoreError::InvalidData(format!(
            "{filename} changed while syncing ({actual} bytes on disk, expected {expected_size}); sync again"
        )));
    }

    let mut header = [0u8; 12];
    let read = file.read(&mut header).await?;
    if !valid_image_header(filename, &header[..read]) {
        return Err(CoreError::InvalidData(format!(
            "{filename} is not a valid image; upload skipped"
        )));
    }
    file.seek(SeekFrom::Start(0)).await?;
    Ok(file)
}

/// Upper bound for a JSON API round trip (manifest, galleries, deletes...).
/// Transfers are *not* bounded by this: a 200 MB video on a slow uplink can
/// legitimately take many minutes.
pub const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// A download that receives no bytes for this long is considered dead. This is
/// what catches a stalled connection without capping the total duration.
///
/// Note that reqwest's `read_timeout` is not an idle timer on the response
/// body: the timer starts when the request is sent and is only reset once the
/// response headers arrive. Uploading a large body can therefore exceed it
/// before the server has replied, which is why uploads use a separate client
/// without it plus their own watchdog (see [`UPLOAD_STALL_TIMEOUT`]).
pub const TRANSFER_READ_TIMEOUT: Duration = Duration::from_secs(60);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// An upload that has gone this long without hyper pulling a new chunk from
/// disk is considered stalled. This tracks local progress (reads from the file
/// plus whatever hyper can push into the socket), not bytes acknowledged by
/// the server: a full socket buffer stops the reads and trips the timeout.
pub const UPLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// After the whole body has been handed to hyper, the request still has to
/// drain hyper's and the kernel's buffers, and the server may spend a while
/// hashing, validating and copying up to 500 MB to S3 before answering. A
/// connection that dies during that phase is reported by this timeout, not by
/// the stall timeout, which no longer applies once the body is complete.
pub const UPLOAD_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

/// Why a timed JSON call could not deliver a response. A timeout is separated
/// because the request may still be running server-side.
enum SendFailure {
    Timeout,
    Error(CoreError),
}

/// Failure of `complete`: a timeout must never be retried, since the first
/// request may still register the photo.
enum CompleteError {
    Timeout,
    Failed(CoreError),
}

#[derive(Debug, Clone)]
pub struct Me {
    pub email: String,
    pub display_name: Option<String>,
    /// Profile photo, only present when the photographer uploaded one
    /// (Picstome's generated initials avatar is not sent).
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ApiClient {
    base_url: String,
    token: Arc<RwLock<Option<String>>>,
    client: Client,
    /// Same as `client` but without `read_timeout`: uploads bound their own
    /// sending and waiting phases with a watchdog instead.
    upload_client: Client,
    /// Same as `upload_client` but without the JSON `Accept` default header:
    /// presigned storage requests must not send it to S3.
    storage_client: Client,
    upload_stall_timeout: Duration,
    upload_response_timeout: Duration,
    client_name: String,
}

/// Milliseconds elapsed since `start`, saturating into a `u64` used as the
/// shared clock for the upload watchdog.
fn millis_since(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The same as `millis_since`, for a known duration.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Whole seconds for a message, rounded up so a sub-second timeout never reads
/// as "0 s".
fn whole_secs(duration: Duration) -> u64 {
    let secs = duration.as_secs();
    if duration.subsec_nanos() > 0 {
        secs.saturating_add(1)
    } else {
        secs
    }
}

fn mime_for(filename: &str) -> &'static str {
    match crate::identity::extension_of(filename).as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "dng" => "image/x-adobe-dng",
        "cr3" => "image/x-canon-cr3",
        "cr2" => "image/x-canon-cr2",
        "arw" => "image/x-sony-arw",
        "nef" => "image/x-nikon-nef",
        "raf" => "image/x-fuji-raf",
        "orf" => "image/x-olympus-orf",
        "rw2" => "image/x-panasonic-rw2",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// `complete` codes meaning the stored object cannot be registered (temp file
/// gone, invalid bytes, quota...). Re-signing and re-uploading is the fix.
const COMPLETE_RERUN_CODES: &[&str] = &[
    "upload_integrity_error",
    "invalid_video",
    "invalid_image",
    "unsupported_type",
    "invalid_filename",
    "versions_disabled",
    "file_too_large",
    "storage_quota_exceeded",
    "storage_error",
    "invalid_upload",
    "upload_missing",
];

/// A parsed `sign` response: `(url, path, headers)` for the presigned PUT.
type DirectUploadTarget = (String, String, Vec<(String, String)>);

/// Extract the PUT target from a `sign` response: URL, path and headers.
///
/// Headers may be a string (one value) or an array of strings (one pair per
/// element), matching what the server sends to S3. Look-alike responses that
/// do not form a usable PUT are rejected as `InvalidData`.
fn direct_upload_target(signed: &Value) -> CoreResult<DirectUploadTarget> {
    let method = signed.get("method").and_then(Value::as_str).unwrap_or("");
    if !method.eq_ignore_ascii_case("PUT") {
        return Err(CoreError::InvalidData(format!(
            "unexpected sign response: method {method:?}"
        )));
    }
    let url = signed
        .get("url")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CoreError::InvalidData("unexpected sign response: missing url".to_string())
        })?;
    let path = signed
        .get("path")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CoreError::InvalidData("unexpected sign response: missing path".to_string())
        })?;

    let mut headers = Vec::new();
    let empty = serde_json::Map::new();
    let object = match signed.get("headers") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(object)) => object,
        Some(other) => {
            return Err(CoreError::InvalidData(format!(
                "unexpected sign response: headers {other}"
            )))
        }
    };
    for (name, value) in object {
        match value {
            Value::String(value) => headers.push((name.clone(), value.clone())),
            Value::Array(values) => {
                for value in values {
                    let value = value.as_str().ok_or_else(|| {
                        CoreError::InvalidData(format!(
                            "unexpected sign response: header {name} value {value}"
                        ))
                    })?;
                    headers.push((name.clone(), value.to_string()));
                }
            }
            other => {
                return Err(CoreError::InvalidData(format!(
                    "unexpected sign response: header {name} value {other}"
                )))
            }
        }
    }

    Ok((url.to_string(), path.to_string(), headers))
}

/// Stream a file for a request body, recording when hyper pulls each chunk and
/// reporting `(sent, total)` to `on_bytes`. Shared by the multipart upload and
/// the presigned PUT.
fn upload_body_stream(
    file: tokio::fs::File,
    size: u64,
    start: Instant,
    on_bytes: Option<ProgressFn>,
    last_progress: Arc<AtomicU64>,
    body_complete_at: Arc<AtomicU64>,
) -> impl futures::Stream<Item = Result<bytes::Bytes, std::io::Error>> {
    let mut sent = 0u64;
    ReaderStream::with_capacity(file, UPLOAD_BUFFER_BYTES).inspect(move |chunk| {
        let Ok(bytes) = chunk else { return };
        sent = sent.saturating_add(bytes.len() as u64);
        let now = millis_since(start);
        last_progress.store(now, Ordering::SeqCst);
        if sent >= size {
            body_complete_at.store(now, Ordering::SeqCst);
        }
        if let Some(report) = on_bytes.as_ref() {
            report(sent, size);
        }
    })
}

/// Extract the `<Message>` text from an S3 error XML body, if present.
fn storage_error_message(body: &str) -> Option<String> {
    let start = body.find("<Message>")? + "<Message>".len();
    let end = body[start..].find("</Message>")? + start;
    let message = body[start..end].trim();
    (!message.is_empty()).then(|| message.to_string())
}

impl ApiClient {
    /// The JSON client. `read_timeout` bounds sending the request until the
    /// response *headers* arrive; a call that legitimately waits longer (like
    /// `complete` moving a video) must use `upload_client` instead.
    fn json_client(read_timeout: Duration) -> CoreResult<Client> {
        let mut default_headers = HeaderMap::new();
        default_headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        Client::builder()
            .user_agent(concat!("Picstome Sync/", env!("CARGO_PKG_VERSION")))
            .default_headers(default_headers)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(read_timeout)
            .tcp_keepalive(Duration::from_secs(30))
            .build()
            .map_err(Into::into)
    }

    pub fn new(base_url: Option<&str>, token: Option<String>) -> CoreResult<Self> {
        let base_url = base_url
            .unwrap_or(DEFAULT_API_BASE)
            .trim_end_matches('/')
            .to_string();
        let mut default_headers = HeaderMap::new();
        default_headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        // No client-wide `timeout`: it bounds the *whole* request, which made
        // every upload or download slower than 60 s fail (large RAW files and
        // videos on a home connection). JSON calls set a per-request timeout in
        // `send`; downloads rely on `read_timeout` to detect a stall.
        //
        // Uploads cannot use `read_timeout` either: in reqwest it caps the time
        // from sending the request until the response *headers* arrive, so a
        // body that takes longer than 60 s to send (or a server that hashes and
        // copies a large video before replying) fails before any byte is read.
        // They get `upload_client`, without that limit, and a watchdog that
        // separates the sending phase from the waiting-for-the-response phase.
        let client = Self::json_client(TRANSFER_READ_TIMEOUT)?;
        let upload_client = Client::builder()
            .user_agent(concat!("Picstome Sync/", env!("CARGO_PKG_VERSION")))
            .default_headers(default_headers)
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_keepalive(Duration::from_secs(30))
            .build()?;
        let storage_client = Client::builder()
            .user_agent(concat!("Picstome Sync/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_keepalive(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            base_url,
            token: Arc::new(RwLock::new(token)),
            client,
            upload_client,
            storage_client,
            upload_stall_timeout: UPLOAD_STALL_TIMEOUT,
            upload_response_timeout: UPLOAD_RESPONSE_TIMEOUT,
            client_name: CLIENT_NAME.to_string(),
        })
    }

    /// Override the upload watchdog timeouts (used by tests with tiny values).
    #[doc(hidden)]
    pub fn with_upload_timeouts(mut self, stall: Duration, response: Duration) -> Self {
        self.upload_stall_timeout = stall;
        self.upload_response_timeout = response;
        self
    }

    /// Rebuild the JSON client with a shorter `read_timeout` (used by tests to
    /// prove that long-running calls do not go through it).
    #[doc(hidden)]
    pub fn with_api_read_timeout(mut self, read_timeout: Duration) -> Self {
        // The builder only fails on invalid configuration; the values here are
        // constants, so a failure would have hit `new` already.
        if let Ok(client) = Self::json_client(read_timeout) {
            self.client = client;
        }
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn http(&self) -> Client {
        self.client.clone()
    }

    pub async fn token(&self) -> Option<String> {
        self.token.read().await.clone()
    }

    pub async fn set_token(&self, token: Option<String>) {
        *self.token.write().await = token;
    }

    pub async fn has_token(&self) -> bool {
        self.token
            .read()
            .await
            .as_ref()
            .map(|token| !token.is_empty())
            .unwrap_or(false)
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}{}",
            self.base_url,
            if path.starts_with('/') {
                path.to_string()
            } else {
                format!("/{path}")
            }
        )
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> CoreResult<Response> {
        match self
            .send_timed(&self.client, method, path, body, API_REQUEST_TIMEOUT)
            .await
        {
            Ok(response) => Ok(response),
            Err(SendFailure::Timeout) => Err(CoreError::Network("request timed out".to_string())),
            Err(SendFailure::Error(error)) => Err(error),
        }
    }

    /// Prepare and send a JSON call with an explicit per-request timeout and
    /// client. The client matters: `complete` must not inherit the JSON
    /// client's `read_timeout`, which would cut it at 60 s regardless of the
    /// per-request timeout. The timeout stays distinguishable from other
    /// connection failures: a request that timed out may still be running on
    /// the server, so callers that must not duplicate work need to know.
    async fn send_timed(
        &self,
        client: &Client,
        method: Method,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Response, SendFailure> {
        let mut request = client.request(method, self.url(path)).timeout(timeout);
        if let Some(token) = self.token().await {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.map_err(|err| {
            if err.is_timeout() {
                SendFailure::Timeout
            } else {
                SendFailure::Error(CoreError::from(err))
            }
        })
    }

    async fn decode<T: DeserializeOwned>(response: Response) -> CoreResult<T> {
        let status = response.status();
        let text = response.text().await?;
        Self::decode_text(status.as_u16(), &text)
    }

    /// Shared JSON decoding for an already-read response body.
    fn decode_text<T: DeserializeOwned>(status: u16, text: &str) -> CoreResult<T> {
        if !(200..300).contains(&status) {
            let parsed: Option<ErrorBody> = serde_json::from_str(text).ok();
            let code = parsed
                .as_ref()
                .and_then(|body| body.code.clone())
                .unwrap_or_else(|| {
                    if status == 401 {
                        "unauthorized".to_string()
                    } else {
                        "api_error".to_string()
                    }
                });
            let message = parsed
                .and_then(|body| body.message)
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(CoreError::Api {
                status,
                code,
                message,
            });
        }
        if text.is_empty() {
            return serde_json::from_str("null").map_err(Into::into);
        }
        serde_json::from_str(text).map_err(Into::into)
    }

    pub fn authorize_url(&self, nonce: &str) -> CoreResult<String> {
        let mut url = Url::parse(&format!("{}/authorize", self.base_url))?;
        url.query_pairs_mut()
            .append_pair("nonce", nonce)
            .append_pair("client_name", &self.client_name);
        Ok(url.to_string())
    }

    pub async fn exchange_code(&self, code: &str) -> CoreResult<TokenResponse> {
        let response = self
            .send(
                Method::POST,
                "/api/v1/tokens/exchange",
                Some(serde_json::json!({
                    "code": code,
                    "client_name": self.client_name,
                })),
            )
            .await?;
        let token: TokenResponse = Self::decode(response).await?;
        self.set_token(Some(token.token.clone())).await;
        Ok(token)
    }

    pub async fn revoke(&self) -> CoreResult<Value> {
        let response = self
            .send(
                Method::POST,
                "/api/v1/tokens/revoke",
                Some(serde_json::json!({})),
            )
            .await?;
        let value: Value = Self::decode(response).await?;
        self.set_token(None).await;
        Ok(value)
    }

    pub async fn me(&self) -> CoreResult<Me> {
        let response = self.send(Method::GET, "/api/v1/me", None).await?;
        let value: Value = Self::decode(response).await?;
        Ok(Me {
            email: value
                .get("email")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            display_name: value
                .get("display_name")
                .and_then(Value::as_str)
                .map(str::to_string),
            avatar_url: value
                .get("avatar_url")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
                .map(str::to_string),
        })
    }

    pub async fn galleries(&self) -> CoreResult<Vec<GallerySummary>> {
        Ok(self.galleries_page(None, 1, 100).await?.data)
    }

    pub async fn galleries_page(
        &self,
        search: Option<&str>,
        page: u32,
        per_page: u32,
    ) -> CoreResult<GalleryPage> {
        let mut path = format!("/api/v1/galleries?per_page={per_page}&page={page}");
        if let Some(search) = search.map(str::trim).filter(|value| !value.is_empty()) {
            path.push_str("&search=");
            path.push_str(&urlencode(search));
        }
        let response = self.send(Method::GET, &path, None).await?;
        Self::decode(response).await
    }

    pub async fn manifest(&self, gallery_id: &str) -> CoreResult<Manifest> {
        let response = self
            .send(
                Method::GET,
                &format!("/api/v1/manifest?gallery={}", urlencode(gallery_id)),
                None,
            )
            .await?;
        Self::decode(response).await
    }

    /// Find one gallery in the team list, including its photoshoot id.
    ///
    /// The list is paginated and has no id filter, so search by name first and
    /// fall back to the first pages. Used for edited-folder proposals.
    pub async fn find_gallery(
        &self,
        gallery_id: &str,
        name: &str,
    ) -> CoreResult<Option<GallerySummary>> {
        let search = name.trim();
        let mut page = 1;
        loop {
            let result = self
                .galleries_page((!search.is_empty()).then_some(search), page, 100)
                .await?;
            if let Some(found) = result.data.iter().find(|gallery| gallery.id == gallery_id) {
                return Ok(Some(found.clone()));
            }
            if page >= result.meta.last_page || page >= 5 {
                break;
            }
            page += 1;
        }
        Ok(None)
    }

    /// Create a private gallery in the current team, optionally inside a
    /// photoshoot. The server applies the plan's default expiration date when
    /// `expiration_date` is omitted.
    pub async fn create_gallery(
        &self,
        name: &str,
        photoshoot_id: Option<i64>,
    ) -> CoreResult<GallerySummary> {
        let mut body = serde_json::json!({
            "name": name,
            // Keep the original files. Without this field the server applies
            // the photographer's saved "gallery defaults", which the web
            // remembers from the last gallery they created; if that toggle was
            // ever off, every photo lands resized to 2048 px.
            "keep_original_size": true,
        });
        if let Some(id) = photoshoot_id {
            body["photoshoot_id"] = serde_json::json!(id);
        }
        let response = self
            .send(Method::POST, "/api/v1/galleries", Some(body))
            .await?;

        #[derive(Deserialize)]
        struct CreatedGallery {
            data: GallerySummary,
        }
        let response: CreatedGallery = Self::decode(response).await?;
        Ok(response.data)
    }

    pub async fn upload_photo(
        &self,
        gallery_id: &str,
        filename: &str,
        file_path: &Path,
        size: u64,
        hash: Option<&str>,
    ) -> CoreResult<UploadResponse> {
        self.upload_photo_with_progress(gallery_id, filename, file_path, size, hash, None)
            .await
    }

    /// Same as [`ApiClient::upload_photo`], reporting `(sent, total)` bytes as
    /// the body is streamed so a large upload never looks frozen.
    ///
    /// Uploads go straight to storage: `sign`, a raw `PUT` of the bytes to the
    /// presigned URL, then `complete`. The file never passes through PHP, which
    /// is what lets multi-gigabyte videos upload at all. The client's real
    /// SHA-256 is sent because the server does not recompute it: it stores the
    /// value and uses it to deduplicate.
    ///
    /// A server without the new routes (404/405) is handled by falling back to
    /// the old multipart endpoint, so clients keep working with older servers.
    pub async fn upload_photo_with_progress(
        &self,
        gallery_id: &str,
        filename: &str,
        file_path: &Path,
        size: u64,
        hash: Option<&str>,
        on_bytes: Option<ProgressFn>,
    ) -> CoreResult<UploadResponse> {
        // Reject oversized files before opening, hashing or signing anything.
        if size > MAX_UPLOAD_BYTES {
            return Err(CoreError::InvalidData(format!(
                "{filename} is larger than the 5 GB upload limit; skipped"
            )));
        }

        // Preflight: fail early on empty, changing or invalid files. The handle
        // is dropped here; the streams reopen it per attempt.
        drop(open_upload_file(filename, file_path, size).await?);

        // The caller usually passes the hash from the sync scan. Normalize to
        // lower case so the server's deduplication matches.
        let hash = match hash {
            Some(value) if !value.is_empty() => value.to_ascii_lowercase(),
            _ => crate::localfiles::hash_file(file_path).await?,
        };

        let mut last_error = None;
        for _ in 0..MAX_DIRECT_ATTEMPTS {
            let signed = match self.sign_photo(gallery_id, filename, size, &hash).await {
                Ok(signed) => signed,
                // No direct-upload route (old server): 404 without a known
                // code, or 405. Only that case falls back; any real error is
                // returned as-is.
                Err(CoreError::Api { status, code, .. })
                    if (status == 404 && code != "unknown_gallery") || status == 405 =>
                {
                    return self
                        .upload_photo_multipart_with_progress(
                            gallery_id,
                            filename,
                            file_path,
                            size,
                            Some(&hash),
                            on_bytes,
                        )
                        .await;
                }
                Err(error) => return Err(error),
            };

            // Already known: the sign response *is* the photo.
            if signed.get("unchanged").and_then(Value::as_bool) == Some(true) {
                let mut response: UploadResponse = serde_json::from_value(signed)?;
                response.unchanged = true;
                return Ok(response);
            }

            // Direct uploads disabled/unavailable: use multipart.
            if signed.get("direct").and_then(Value::as_bool) != Some(true) {
                return self
                    .upload_photo_multipart_with_progress(
                        gallery_id,
                        filename,
                        file_path,
                        size,
                        Some(&hash),
                        on_bytes,
                    )
                    .await;
            }

            let (url, path, headers) = direct_upload_target(&signed)?;
            match self
                .put_to_storage(&url, &headers, filename, file_path, size, on_bytes.clone())
                .await
            {
                Ok(()) => {}
                // A bad local file or bad headers cannot be fixed by retrying.
                Err(error @ CoreError::InvalidData(_)) => return Err(error),
                // Storage hiccup: get a fresh presigned URL and PUT again.
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            }

            // `complete` moves the stored object into the gallery server-side,
            // which can take minutes for a large video: it gets the upload
            // response timeout, not the short JSON one. A timeout cannot be
            // retried safely (the first request may still finish and register
            // the photo), so it is returned and the next sync resolves it: sign
            // will report the photo as unchanged if it did land.
            //
            // Other transient failures (a dropped connection, a 5xx) retry the
            // same request in place; integrity/quota errors mean the stored
            // object is unusable and force a full re-sign + re-PUT.
            let mut complete_attempts = MAX_COMPLETE_ATTEMPTS;
            loop {
                match self.complete_photo(gallery_id, &path, size, &hash).await {
                    Ok(response) => return Ok(response),
                    Err(CompleteError::Timeout) => {
                        return Err(CoreError::Network(format!(
                            "the server did not answer within {} s after the upload",
                            whole_secs(self.upload_response_timeout)
                        )))
                    }
                    Err(CompleteError::Failed(error)) => {
                        if let CoreError::Api { code, .. } = &error {
                            if COMPLETE_RERUN_CODES.contains(&code.as_str()) {
                                last_error = Some(error);
                                break;
                            }
                        }
                        let transient = matches!(&error, CoreError::Network(_))
                            || matches!(&error, CoreError::Api { status, .. } if *status >= 500);
                        // validation_error, unknown_gallery, not_member, 401...
                        if !transient {
                            return Err(error);
                        }
                        complete_attempts -= 1;
                        if complete_attempts == 0 {
                            return Err(error);
                        }
                        let attempt = MAX_COMPLETE_ATTEMPTS - complete_attempts;
                        tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
                    }
                }
            }
        }

        Err(last_error
            .unwrap_or_else(|| CoreError::Other(format!("{filename} could not be uploaded"))))
    }

    /// `POST /api/v1/photos/sign`: asks whether the file is known and, if not,
    /// for a presigned URL. Uses the JSON client: no bytes travel in the body.
    async fn sign_photo(
        &self,
        gallery_id: &str,
        filename: &str,
        size: u64,
        hash: &str,
    ) -> CoreResult<Value> {
        let response = self
            .send(
                Method::POST,
                "/api/v1/photos/sign",
                Some(serde_json::json!({
                    "gallery_id": gallery_id,
                    "filename": filename,
                    "size": size,
                    "hash": hash,
                })),
            )
            .await?;
        Self::decode(response).await
    }

    /// `POST /api/v1/photos/complete`: registers the bytes already in storage.
    /// `path` is the exact value returned by `sign`.
    ///
    /// Uses the long upload-response timeout because the server may spend
    /// minutes moving the object into the gallery. The read is bounded too, so
    /// a response that stops mid-body still honours the same deadline.
    async fn complete_photo(
        &self,
        gallery_id: &str,
        path: &str,
        size: u64,
        hash: &str,
    ) -> Result<UploadResponse, CompleteError> {
        let timeout = self.upload_response_timeout;
        let response = self
            .send_timed(
                &self.upload_client,
                Method::POST,
                "/api/v1/photos/complete",
                Some(serde_json::json!({
                    "gallery_id": gallery_id,
                    "path": path,
                    "size": size,
                    "hash": hash,
                })),
                timeout,
            )
            .await
            .map_err(|failure| match failure {
                SendFailure::Timeout => CompleteError::Timeout,
                SendFailure::Error(error) => CompleteError::Failed(error),
            })?;
        let status = response.status().as_u16();
        let text = match tokio::time::timeout(timeout, response.text()).await {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => return Err(CompleteError::Failed(error.into())),
            Err(_) => return Err(CompleteError::Timeout),
        };
        Self::decode_text(status, &text).map_err(CompleteError::Failed)
    }

    /// Upload a photo/video as a multipart form, reporting `(sent, total)`
    /// bytes as the body is streamed.
    pub async fn upload_photo_multipart_with_progress(
        &self,
        gallery_id: &str,
        filename: &str,
        file_path: &Path,
        size: u64,
        hash: Option<&str>,
        on_bytes: Option<ProgressFn>,
    ) -> CoreResult<UploadResponse> {
        let file = open_upload_file(filename, file_path, size).await?;
        // Send the size and hash of the bytes we are about to stream. The
        // server verifies both before creating a photo/version, so a truncated
        // or mutating upload is rejected instead of leaving a broken photo.
        // The caller normally passes the hash from the sync scan; only compute
        // it here when no cached value exists.
        let expected_hash = match hash {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => crate::localfiles::hash_file(file_path).await?,
        };
        let token = self.token().await;
        // The watchdog clock starts once the request is prepared: hashing a
        // large video must not count as a stalled upload.
        let start = Instant::now();

        let last_progress = Arc::new(AtomicU64::new(0));
        let body_complete_at = Arc::new(AtomicU64::new(u64::MAX));
        let stream = upload_body_stream(
            file,
            size,
            start,
            on_bytes,
            Arc::clone(&last_progress),
            Arc::clone(&body_complete_at),
        );
        let part = Part::stream_with_length(reqwest::Body::wrap_stream(stream), size)
            .file_name(crate::sanitize::escape_header_value(filename))
            .mime_str(mime_for(filename))?;
        let form = Form::new()
            .text("gallery_id", gallery_id.to_string())
            .text("filename", filename.to_string())
            .text("hash", expected_hash)
            .text("size", size.to_string())
            .part("file", part);

        let mut request = self
            .upload_client
            .post(self.url("/api/v1/photos"))
            .multipart(form);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }

        let response = self
            .send_with_watchdog(request, start, last_progress, body_complete_at, false)
            .await?;
        match tokio::time::timeout(self.upload_response_timeout, Self::decode(response)).await {
            Ok(result) => result,
            Err(_) => Err(CoreError::Network(format!(
                "the server did not answer within {} s after the upload",
                whole_secs(self.upload_response_timeout)
            ))),
        }
    }

    /// PUT directly to a presigned storage URL (S3), streaming the file from
    /// disk with the given headers and no multipart wrapper. A 2xx response is
    /// success; anything else becomes a `storage_error`.
    pub async fn put_to_storage(
        &self,
        url: &str,
        headers: &[(String, String)],
        filename: &str,
        file_path: &Path,
        size: u64,
        on_bytes: Option<ProgressFn>,
    ) -> CoreResult<()> {
        let file = open_upload_file(filename, file_path, size).await?;

        let mut header_map = HeaderMap::new();
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| CoreError::InvalidData(format!("invalid header name: {name}")))?;
            let value = HeaderValue::from_str(value).map_err(|_| {
                CoreError::InvalidData(format!("invalid value for header {}", name.as_str()))
            })?;
            header_map.append(name, value);
        }
        // Sent explicitly so hyper does not fall back to chunked encoding,
        // which S3 rejects on presigned PUTs. The body itself is streamed.
        header_map.insert(CONTENT_LENGTH, HeaderValue::from(size));

        let start = Instant::now();
        let last_progress = Arc::new(AtomicU64::new(0));
        let body_complete_at = Arc::new(AtomicU64::new(u64::MAX));
        let stream = upload_body_stream(
            file,
            size,
            start,
            on_bytes,
            Arc::clone(&last_progress),
            Arc::clone(&body_complete_at),
        );
        let request = self
            .storage_client
            .put(url)
            .headers(header_map)
            .body(reqwest::Body::wrap_stream(stream));

        let response = self
            .send_with_watchdog(request, start, last_progress, body_complete_at, true)
            .await?;

        let status = response.status();
        if status.is_success() {
            // The body is irrelevant and reading it could block on a server
            // that keeps the connection open; drop it unread.
            drop(response);
            return Ok(());
        }
        let text = match tokio::time::timeout(self.upload_response_timeout, response.text()).await {
            Ok(Ok(text)) => text,
            // Known status: never turn a read failure into a network error.
            Ok(Err(_)) | Err(_) => String::new(),
        };
        let message = match storage_error_message(&text) {
            Some(detail) => format!("HTTP {}: {detail}", status.as_u16()),
            None => format!("HTTP {}", status.as_u16()),
        };
        Err(CoreError::Api {
            status: status.as_u16(),
            code: "storage_error".to_string(),
            message,
        })
    }

    /// Send a prepared request, failing if the body stops making progress or
    /// the server takes too long to answer once the body is complete.
    async fn send_with_watchdog(
        &self,
        request: reqwest::RequestBuilder,
        start: Instant,
        last_progress: Arc<AtomicU64>,
        body_complete_at: Arc<AtomicU64>,
        hide_url: bool,
    ) -> CoreResult<Response> {
        let stall_timeout = self.upload_stall_timeout;
        let response_timeout = self.upload_response_timeout;
        let tick = Duration::from_secs(1)
            .min(stall_timeout / 4)
            .max(Duration::from_millis(1));
        let mut interval = tokio::time::interval(tick);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // `interval` fires immediately once; skip it so the first check waits a
        // full tick.
        interval.tick().await;

        let send = request.send();
        tokio::pin!(send);
        loop {
            tokio::select! {
                biased;
                result = &mut send => {
                    // Storage URLs carry a signature: keep it out of errors.
                    let error = if hide_url {
                        result.map_err(|err| CoreError::from(err.without_url()))
                    } else {
                        result.map_err(CoreError::from)
                    };
                    break error;
                }
                _ = interval.tick() => {
                    let now = millis_since(start);
                    let complete_at = body_complete_at.load(Ordering::SeqCst);
                    // "Progress" means hyper pulled a chunk from disk; once the
                    // whole body has been read the remaining time belongs to
                    // draining buffers and waiting for the server, so only the
                    // response timeout can fail the upload.
                    if complete_at != u64::MAX {
                        if now.saturating_sub(complete_at) > millis(response_timeout) {
                            return Err(CoreError::Network(format!(
                                "the server did not answer within {} s after the upload",
                                whole_secs(response_timeout)
                            )));
                        }
                    } else if now.saturating_sub(last_progress.load(Ordering::SeqCst))
                        > millis(stall_timeout)
                    {
                        return Err(CoreError::Network(format!(
                            "upload stalled: no data sent for {} s",
                            whole_secs(stall_timeout)
                        )));
                    }
                }
            }
        }
    }

    pub async fn delete_photos(
        &self,
        gallery_id: &str,
        photo_ids: &[String],
    ) -> CoreResult<DeleteResponse> {
        let response = self
            .send(
                Method::DELETE,
                "/api/v1/photos",
                Some(serde_json::json!({
                    "gallery_id": gallery_id,
                    "photo_ids": photo_ids,
                })),
            )
            .await?;
        Self::decode(response).await
    }

    pub async fn dev_login(&self) -> CoreResult<TokenResponse> {
        let response = self
            .send(
                Method::POST,
                "/api/v1/dev/login",
                Some(serde_json::json!({})),
            )
            .await?;
        let token: TokenResponse = Self::decode(response).await?;
        self.set_token(Some(token.token.clone())).await;
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_upload_mime_types() {
        assert_eq!(mime_for("a.jpg"), "image/jpeg");
        assert_eq!(mime_for("a.jpeg"), "image/jpeg");
        assert_eq!(mime_for("a.png"), "image/png");
        assert_eq!(mime_for("a.dng"), "image/x-adobe-dng");
        assert_eq!(mime_for("a.cr3"), "image/x-canon-cr3");
        assert_eq!(mime_for("a.cr2"), "image/x-canon-cr2");
        assert_eq!(mime_for("a.arw"), "image/x-sony-arw");
        assert_eq!(mime_for("a.nef"), "image/x-nikon-nef");
        assert_eq!(mime_for("a.raf"), "image/x-fuji-raf");
        assert_eq!(mime_for("a.orf"), "image/x-olympus-orf");
        assert_eq!(mime_for("a.rw2"), "image/x-panasonic-rw2");
        assert_eq!(mime_for("a.mp4"), "video/mp4");
        assert_eq!(mime_for("a.mov"), "video/quicktime");
        assert_eq!(mime_for("a.pdf"), "application/pdf");
        assert_eq!(mime_for("a.bin"), "application/octet-stream");
    }

    #[test]
    fn builds_paths_with_and_without_slash() {
        let api = ApiClient::new(Some("https://example.test/"), None).unwrap();
        assert_eq!(api.base_url(), "https://example.test");
        assert_eq!(api.url("/api/v1/me"), "https://example.test/api/v1/me");
        assert_eq!(api.url("api/v1/me"), "https://example.test/api/v1/me");
        let default = ApiClient::new(None, None).unwrap();
        assert_eq!(default.base_url(), DEFAULT_API_BASE);
    }

    #[test]
    fn builds_authorize_url_with_nonce_and_client_name() {
        let api = ApiClient::new(Some("https://devel.picstome.com"), None).unwrap();
        let url = api.authorize_url("abc_123").unwrap();
        assert!(url.starts_with("https://devel.picstome.com/authorize?"));
        assert!(url.contains("nonce=abc_123"));
        assert!(url.contains("client_name=picstome-sync"));
    }

    #[tokio::test]
    async fn tracks_token_state() {
        let api = ApiClient::new(Some("https://example.test"), None).unwrap();
        assert!(!api.has_token().await);
        api.set_token(Some("tok".into())).await;
        assert!(api.has_token().await);
        assert_eq!(api.token().await.as_deref(), Some("tok"));
        api.set_token(Some(String::new())).await;
        assert!(!api.has_token().await);
        api.set_token(None).await;
        assert_eq!(api.token().await, None);
    }

    #[tokio::test]
    async fn upload_preflight_rejects_empty_or_changed_files() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.jpg");
        std::fs::write(&empty, b"").unwrap();
        let error = open_upload_file("empty.jpg", &empty, 0)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("empty"));

        let photo = dir.path().join("photo.jpg");
        std::fs::write(&photo, b"\xFF\xD8\xFF\xE0photo").unwrap();
        let error = open_upload_file("photo.jpg", &photo, 5)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("changed while syncing"));
    }

    #[tokio::test]
    async fn upload_preflight_rejects_invalid_images() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.jpg");
        std::fs::write(&fake, b"not an image").unwrap();
        let error = open_upload_file("fake.jpg", &fake, 12).await.err().unwrap();
        assert!(error.to_string().contains("not a valid image"));

        let heic = dir.path().join("photo.jpg");
        std::fs::write(&heic, b"\x00\x00\x00\x18ftypheic").unwrap();
        let error = open_upload_file("photo.jpg", &heic, 12)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("not a valid image"));
    }

    #[tokio::test]
    async fn upload_preflight_accepts_valid_headers_and_resets_position() {
        let dir = tempfile::tempdir().unwrap();

        let jpeg = dir.path().join("photo.jpg");
        std::fs::write(&jpeg, b"\xFF\xD8\xFF\xE0payload").unwrap();
        let mut file = open_upload_file("photo.jpg", &jpeg, 11).await.unwrap();
        let mut read = [0u8; 3];
        tokio::io::AsyncReadExt::read_exact(&mut file, &mut read)
            .await
            .unwrap();
        assert_eq!(read, [0xFF, 0xD8, 0xFF]);

        let png = dir.path().join("photo.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1A\npayload").unwrap();
        assert!(open_upload_file("photo.png", &png, 15).await.is_ok());

        let tiff = dir.path().join("photo.tif");
        std::fs::write(&tiff, b"II*\0payload").unwrap();
        assert!(open_upload_file("photo.tif", &tiff, 11).await.is_ok());

        let raw = dir.path().join("photo.cr3");
        std::fs::write(&raw, b"raw-bytes").unwrap();
        assert!(open_upload_file("photo.cr3", &raw, 9).await.is_ok());
    }

    /// Minimal HTTP server helper: read the request head up to the blank line.
    /// Returns the head plus any body bytes that arrived in the same read.
    async fn read_head(stream: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        loop {
            let n = tokio::io::AsyncReadExt::read(stream, &mut tmp)
                .await
                .unwrap();
            assert!(n > 0, "connection closed before the request headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos + 4]).to_string();
                return (head, buf[pos + 4..].to_vec());
            }
        }
    }

    fn content_length(head: &str) -> usize {
        head.lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0)
    }

    /// Read the request head and then discard the `Content-Length` body.
    async fn discard_body(stream: &mut tokio::net::TcpStream, head: &str, rest: &[u8]) {
        let expected = content_length(head);
        let mut read = rest.len();
        let mut tmp = [0u8; 64 * 1024];
        while read < expected {
            let n = tokio::io::AsyncReadExt::read(stream, &mut tmp)
                .await
                .unwrap();
            if n == 0 {
                break;
            }
            read += n;
        }
    }

    /// Read the whole request (headers plus the `Content-Length` body) and
    /// discard the body: no test needs its content, and buffering a large
    /// video would waste memory.
    async fn read_full_request(stream: &mut tokio::net::TcpStream) {
        let (head, rest) = read_head(stream).await;
        discard_body(stream, &head, &rest).await;
    }

    async fn write_response(stream: &mut tokio::net::TcpStream, status: u16, body: &str) {
        let response = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        tokio::io::AsyncWriteExt::write_all(stream, response.as_bytes())
            .await
            .unwrap();
        tokio::io::AsyncWriteExt::flush(stream).await.unwrap();
    }

    fn write_video(dir: &std::path::Path, size: usize) -> std::path::PathBuf {
        let path = dir.join("clip.mp4");
        let chunk = vec![0u8; 1024 * 1024];
        let mut file = std::fs::File::create(&path).unwrap();
        let mut left = size;
        while left > 0 {
            let n = left.min(chunk.len());
            std::io::Write::write_all(&mut file, &chunk[..n]).unwrap();
            left -= n;
        }
        path
    }

    /// Request path from the request line, e.g. `/api/v1/photos/sign`.
    fn request_path(head: &str) -> &str {
        head.lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or_default()
    }

    /// A `sign` response pointing the PUT back at the same fake server.
    fn sign_body(base: &str, size: u64, hash: &str) -> String {
        format!(
            r#"{{"unchanged":false,"direct":true,"method":"PUT","url":"{base}/s3-tmp/x","headers":{{"Content-Type":"video/mp4"}},"path":"x","expires_in":3600,"size":{size},"hash":"{hash}"}}"#
        )
    }

    fn upload_response_body(hash: &str, size: u64) -> String {
        format!(
            r#"{{"id":"1","filename":"clip.mp4","hash":"{hash}","size":{size},"version_count":1,"version_number":1}}"#
        )
    }

    /// Read requests until no new connection arrives for `idle`, returning the
    /// request paths seen. Used to prove that a call was not retried.
    async fn accept_until_idle(
        listener: &tokio::net::TcpListener,
        idle: Duration,
        mut paths: Vec<String>,
    ) -> Vec<String> {
        while let Ok(Ok((mut stream, _))) = tokio::time::timeout(idle, listener.accept()).await {
            let (head, _) = read_head(&mut stream).await;
            paths.push(request_path(&head).to_string());
        }
        paths
    }

    #[tokio::test]
    async fn complete_times_out_with_the_upload_timeout_and_never_retries() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let hash = "a".repeat(64);
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let server_base = base.clone();
            let server_hash = hash.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(
                    &mut stream,
                    200,
                    &sign_body(&server_base, size, &server_hash),
                )
                .await;

                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(&mut stream, 200, "").await;

                // The complete request is read but never answered. Keep it
                // open and check that no retry arrives.
                let (mut stream, _) = listener.accept().await.unwrap();
                let (head, _) = read_head(&mut stream).await;
                assert_eq!(request_path(&head), "/api/v1/photos/complete");
                let paths = accept_until_idle(
                    &listener,
                    Duration::from_millis(1500),
                    vec!["complete".to_string()],
                )
                .await;
                drop(stream);
                paths
            });

            let api = ApiClient::new(Some(&base), Some("tok".into()))
                .unwrap()
                .with_upload_timeouts(Duration::from_millis(200), Duration::from_millis(500));
            let error = api
                .upload_photo_with_progress("G123", "clip.mp4", &path, size, Some(&hash), None)
                .await
                .expect_err("an unanswered complete must fail");
            assert!(
                error.to_string().contains("did not answer"),
                "unexpected error: {error}"
            );
            let paths = server.await.unwrap();
            assert_eq!(paths, vec!["complete".to_string()], "complete was retried");
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn complete_retries_a_5xx_without_signing_or_uploading_again() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let hash = "a".repeat(64);
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let body = upload_response_body(&hash, size);
            let server_base = base.clone();
            let server_hash = hash.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(
                    &mut stream,
                    200,
                    &sign_body(&server_base, size, &server_hash),
                )
                .await;

                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(&mut stream, 200, "").await;

                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(&mut stream, 500, "{}").await;

                let (mut stream, _) = listener.accept().await.unwrap();
                let (head, _) = read_head(&mut stream).await;
                assert_eq!(request_path(&head), "/api/v1/photos/complete");
                write_response(&mut stream, 201, &body).await;
            });

            let api = ApiClient::new(Some(&base), Some("tok".into())).unwrap();
            let response = api
                .upload_photo_with_progress("G123", "clip.mp4", &path, size, Some(&hash), None)
                .await
                .expect("the second complete must succeed");
            assert_eq!(response.version_count, Some(1));
            server
                .await
                .expect("no additional sign or PUT after the failed complete");
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn complete_returns_a_validation_error_without_retrying() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let hash = "a".repeat(64);
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let server_base = base.clone();
            let server_hash = hash.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(
                    &mut stream,
                    200,
                    &sign_body(&server_base, size, &server_hash),
                )
                .await;

                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(&mut stream, 200, "").await;

                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(
                    &mut stream,
                    422,
                    r#"{"message":"The gallery id field is required.","code":"validation_error"}"#,
                )
                .await;

                accept_until_idle(
                    &listener,
                    Duration::from_millis(1500),
                    vec!["complete".to_string()],
                )
                .await
            });

            let api = ApiClient::new(Some(&base), Some("tok".into())).unwrap();
            let error = api
                .upload_photo_with_progress("G123", "clip.mp4", &path, size, Some(&hash), None)
                .await
                .expect_err("a validation error must be returned");
            match &error {
                CoreError::Api {
                    status,
                    code,
                    message,
                } => {
                    assert_eq!(*status, 422);
                    assert_eq!(code, "validation_error");
                    assert_eq!(message, "The gallery id field is required.");
                }
                other => panic!("unexpected error: {other:?}"),
            }
            let paths = server.await.unwrap();
            assert_eq!(paths, vec!["complete".to_string()], "complete was retried");
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn complete_ignores_the_json_read_timeout() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let hash = "a".repeat(64);
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let server_base = base.clone();
            let server_hash = hash.clone();
            let body = upload_response_body(&hash, size);
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(
                    &mut stream,
                    200,
                    &sign_body(&server_base, size, &server_hash),
                )
                .await;

                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                write_response(&mut stream, 200, "").await;

                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                // Well past the JSON client's 200 ms read timeout: only a
                // client without it can still receive this response.
                tokio::time::sleep(Duration::from_secs(1)).await;
                write_response(&mut stream, 201, &body).await;
            });

            let api = ApiClient::new(Some(&base), Some("tok".into()))
                .unwrap()
                .with_api_read_timeout(Duration::from_millis(200))
                .with_upload_timeouts(Duration::from_millis(200), Duration::from_secs(3));
            let response = api
                .upload_photo_with_progress("G123", "clip.mp4", &path, size, Some(&hash), None)
                .await
                .expect("complete must not use the JSON read timeout");
            assert_eq!(response.version_count, Some(1));
            server.await.unwrap();
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn the_api_read_timeout_still_applies_to_json_calls() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                write_response(&mut stream, 200, r#"{"email":"a@b.test"}"#).await;
            });

            let api = ApiClient::new(Some(&format!("http://{addr}")), Some("tok".into()))
                .unwrap()
                .with_api_read_timeout(Duration::from_millis(200));
            let error = api.me().await.expect_err("a slow JSON call must time out");
            assert!(
                matches!(error, CoreError::Network(_)),
                "unexpected error: {error:?}"
            );
            server.abort();
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn upload_waits_for_a_slow_server_response() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let hash = "a".repeat(64);
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server_hash = hash.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                let body = format!(
                    r#"{{"id":"1","filename":"clip.mp4","hash":"{server_hash}","size":{size},"version_count":1,"version_number":1}}"#
                );
                write_response(&mut stream, 201, &body).await;
            });

            let api = ApiClient::new(Some(&format!("http://{addr}")), Some("tok".into()))
                .unwrap()
                .with_upload_timeouts(Duration::from_millis(200), Duration::from_secs(3));
            let response = api
                .upload_photo_multipart_with_progress(
                    "g1",
                    "clip.mp4",
                    &path,
                    size,
                    Some(&hash),
                    None,
                )
                .await
                .expect("a slow but responding server must succeed");
            assert_eq!(response.id.as_deref(), Some("1"));
            server.await.unwrap();
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn upload_fails_when_the_server_never_answers() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let hash = "a".repeat(64);
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                // Keep the socket open without answering.
                tokio::time::sleep(Duration::from_secs(10)).await;
                drop(stream);
            });

            let api = ApiClient::new(Some(&format!("http://{addr}")), Some("tok".into()))
                .unwrap()
                .with_upload_timeouts(Duration::from_millis(200), Duration::from_millis(500));
            let error = api
                .upload_photo_multipart_with_progress(
                    "g1",
                    "clip.mp4",
                    &path,
                    size,
                    Some(&hash),
                    None,
                )
                .await
                .expect_err("an unanswered upload must fail");
            assert!(
                error.to_string().contains("did not answer"),
                "unexpected error: {error}"
            );
            server.abort();
        })
        .await
        .expect("test timed out");
    }

    // The stall relies on the client's write blocking once the server's tiny
    // receive buffer fills. Linux enforces the 4096-byte buffer closely; other
    // kernels (notably Windows) may buffer far more, so the 32 MB body could
    // finish and the upload would then wait for a response instead of stalling.
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "depends on Linux TCP buffer limits"
    )]
    #[tokio::test]
    async fn upload_fails_when_the_connection_stalls() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let hash = "a".repeat(64);
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 32 * 1024 * 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            // A tiny receive buffer makes the client's write stall once the
            // window fills. The server reads the headers and then stops.
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket.set_recv_buffer_size(4096).unwrap();
            socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let listener = socket.listen(1).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_head(&mut stream).await;
                tokio::time::sleep(Duration::from_secs(10)).await;
                drop(stream);
            });

            let api = ApiClient::new(Some(&format!("http://{addr}")), Some("tok".into()))
                .unwrap()
                .with_upload_timeouts(Duration::from_millis(300), Duration::from_secs(5));
            let error = api
                .upload_photo_multipart_with_progress(
                    "g1",
                    "clip.mp4",
                    &path,
                    size,
                    Some(&hash),
                    None,
                )
                .await
                .expect_err("a stalled upload must fail");
            assert!(
                error.to_string().contains("stalled"),
                "unexpected error: {error}"
            );
            server.abort();
        })
        .await
        .expect("test timed out");
    }

    /// Read the whole request: headers plus the full `Content-Length` body.
    async fn read_request(stream: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
        let (head, mut body) = read_head(stream).await;
        let expected = content_length(&head);
        let mut tmp = [0u8; 64 * 1024];
        while body.len() < expected {
            let n = tokio::io::AsyncReadExt::read(stream, &mut tmp)
                .await
                .unwrap();
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        (head, body)
    }

    fn header_value(head: &str, name: &str) -> Option<String> {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    }

    #[tokio::test]
    async fn put_to_storage_sends_the_file_and_signed_headers() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("clip.mp4");
            let content: Vec<u8> = (0..300 * 1024).map(|i| (i % 251) as u8).collect();
            std::fs::write(&path, &content).unwrap();
            let size = content.len() as u64;

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let expected = content.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (head, body) = read_request(&mut stream).await;
                assert!(
                    head.starts_with("PUT /bucket/key?sig=abc HTTP/1.1"),
                    "unexpected request line: {head}"
                );
                assert_eq!(
                    header_value(&head, "content-type").as_deref(),
                    Some("video/mp4")
                );
                assert_eq!(header_value(&head, "x-amz-acl").as_deref(), Some("private"));
                assert!(header_value(&head, "authorization").is_none());
                // reqwest always adds its own wildcard Accept; the point is
                // that the storage client must not send `Accept: application/json`.
                assert_ne!(
                    header_value(&head, "accept").as_deref(),
                    Some("application/json")
                );
                assert!(header_value(&head, "transfer-encoding").is_none());
                assert_eq!(content_length(&head), expected.len());
                assert_eq!(body, expected, "the PUT body must match the file");
                write_response(&mut stream, 200, "").await;
            });

            let api = ApiClient::new(Some(&format!("http://{addr}")), Some("tok".into()))
                .unwrap()
                .with_upload_timeouts(Duration::from_secs(5), Duration::from_secs(5));
            let last = Arc::new(AtomicU64::new(0));
            let total = Arc::new(AtomicU64::new(0));
            let seen = Arc::clone(&last);
            let seen_total = Arc::clone(&total);
            let on_bytes: ProgressFn = Arc::new(move |sent, all| {
                seen.store(sent, Ordering::SeqCst);
                seen_total.store(all, Ordering::SeqCst);
            });
            let headers = vec![
                ("Content-Type".to_string(), "video/mp4".to_string()),
                ("x-amz-acl".to_string(), "private".to_string()),
            ];
            api.put_to_storage(
                &format!("http://{addr}/bucket/key?sig=abc"),
                &headers,
                "clip.mp4",
                &path,
                size,
                Some(on_bytes),
            )
            .await
            .expect("a 2xx PUT must succeed");
            assert_eq!(last.load(Ordering::SeqCst), size);
            assert_eq!(total.load(Ordering::SeqCst), size);
            server.await.unwrap();
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn put_to_storage_does_not_wait_for_a_success_body() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                // Promise a body that never arrives and keep the socket open.
                let response = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n";
                tokio::io::AsyncWriteExt::write_all(&mut stream, response.as_bytes())
                    .await
                    .unwrap();
                tokio::io::AsyncWriteExt::flush(&mut stream).await.unwrap();
                tokio::time::sleep(Duration::from_secs(10)).await;
                drop(stream);
            });

            let api = ApiClient::new(Some(&format!("http://{addr}")), Some("tok".into()))
                .unwrap()
                .with_upload_timeouts(Duration::from_secs(2), Duration::from_secs(2));
            api.put_to_storage(
                &format!("http://{addr}/bucket/key"),
                &[],
                "clip.mp4",
                &path,
                size,
                None,
            )
            .await
            .expect("a 2xx PUT must succeed without reading the body");
            server.abort();
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn put_to_storage_reports_s3_error_message() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                let body = "<Error><Code>AccessDenied</Code><Message>Request has expired</Message></Error>";
                write_response(&mut stream, 403, body).await;
            });

            let api = ApiClient::new(Some(&format!("http://{addr}")), Some("tok".into()))
                .unwrap()
                .with_upload_timeouts(Duration::from_secs(5), Duration::from_secs(5));
            let error = api
                .put_to_storage(
                    &format!("http://{addr}/bucket/key"),
                    &[],
                    "clip.mp4",
                    &path,
                    size,
                    None,
                )
                .await
                .expect_err("a 403 PUT must fail");
            match &error {
                CoreError::Api {
                    status,
                    code,
                    message,
                } => {
                    assert_eq!(*status, 403);
                    assert_eq!(code, "storage_error");
                    assert!(
                        message.contains("Request has expired"),
                        "unexpected message: {message}"
                    );
                }
                other => panic!("unexpected error: {other:?}"),
            }
            server.await.unwrap();
        })
        .await
        .expect("test timed out");
    }

    #[tokio::test]
    async fn put_to_storage_rejects_invalid_headers_without_a_request() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let dir = tempfile::tempdir().unwrap();
            let path = write_video(dir.path(), 1024);
            let size = std::fs::metadata(&path).unwrap().len();

            let api = ApiClient::new(Some("http://127.0.0.1:1"), None).unwrap();
            let headers = vec![("x-amz-acl".to_string(), "bad\nvalue".to_string())];
            let error = api
                .put_to_storage(
                    "http://127.0.0.1:1/bucket/key",
                    &headers,
                    "clip.mp4",
                    &path,
                    size,
                    None,
                )
                .await
                .expect_err("an invalid header must fail before sending");
            assert!(
                matches!(error, CoreError::InvalidData(_)),
                "unexpected error: {error:?}"
            );
        })
        .await
        .expect("test timed out");
    }
}
