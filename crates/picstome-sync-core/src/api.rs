use std::io::SeekFrom;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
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
/// A transfer that receives no bytes for this long is considered dead. This is
/// what catches a stalled connection without capping the total duration.
pub const TRANSFER_READ_TIMEOUT: Duration = Duration::from_secs(60);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    code: Option<String>,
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
    client_name: String,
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

impl ApiClient {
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
        // `send`; transfers rely on `read_timeout` to detect a stall.
        let client = Client::builder()
            .user_agent(concat!("Picstome Sync/", env!("CARGO_PKG_VERSION")))
            .default_headers(default_headers)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(TRANSFER_READ_TIMEOUT)
            .tcp_keepalive(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            base_url,
            token: Arc::new(RwLock::new(token)),
            client,
            client_name: CLIENT_NAME.to_string(),
        })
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
        let mut request = self
            .client
            .request(method, self.url(path))
            .timeout(API_REQUEST_TIMEOUT);
        if let Some(token) = self.token().await {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.map_err(Into::into)
    }

    async fn decode<T: DeserializeOwned>(response: Response) -> CoreResult<T> {
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            let parsed: Option<ErrorBody> = serde_json::from_str(&text).ok();
            let code = parsed
                .as_ref()
                .and_then(|body| body.code.clone())
                .unwrap_or_else(|| {
                    if status.as_u16() == 401 {
                        "unauthorized".to_string()
                    } else {
                        "api_error".to_string()
                    }
                });
            let message = parsed
                .and_then(|body| body.message)
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return Err(CoreError::Api {
                status: status.as_u16(),
                code,
                message,
            });
        }
        if text.is_empty() {
            return serde_json::from_str("null").map_err(Into::into);
        }
        serde_json::from_str(&text).map_err(Into::into)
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
    pub async fn upload_photo_with_progress(
        &self,
        gallery_id: &str,
        filename: &str,
        file_path: &Path,
        size: u64,
        hash: Option<&str>,
        on_bytes: Option<ProgressFn>,
    ) -> CoreResult<UploadResponse> {
        let file = open_upload_file(filename, file_path, size).await?;
        let mut sent = 0u64;
        let stream = ReaderStream::with_capacity(file, UPLOAD_BUFFER_BYTES).inspect(move |chunk| {
            if let (Ok(bytes), Some(report)) = (chunk, on_bytes.as_ref()) {
                sent = sent.saturating_add(bytes.len() as u64);
                report(sent, size);
            }
        });
        let part = Part::stream_with_length(reqwest::Body::wrap_stream(stream), size)
            .file_name(crate::sanitize::escape_header_value(filename))
            .mime_str(mime_for(filename))?;
        // Send the size and hash of the bytes we are about to stream. The
        // server verifies both before creating a photo/version, so a truncated
        // or mutating upload is rejected instead of leaving a broken photo.
        // The caller normally passes the hash from the sync scan; only compute
        // it here when no cached value exists.
        let expected_hash = match hash {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => crate::localfiles::hash_file(file_path).await?,
        };
        let form = Form::new()
            .text("gallery_id", gallery_id.to_string())
            .text("filename", filename.to_string())
            .text("hash", expected_hash)
            .text("size", size.to_string())
            .part("file", part);

        let mut request = self.client.post(self.url("/api/v1/photos")).multipart(form);
        if let Some(token) = self.token().await {
            request = request.bearer_auth(token);
        }
        let response = request.send().await?;
        Self::decode(response).await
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
}
