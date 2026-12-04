use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use picstome_sync_core::api::{ApiClient, MAX_UPLOAD_BYTES};
use picstome_sync_core::error::CoreError;
use picstome_sync_core::localfiles::{hash_bytes, hash_file};
use picstome_sync_core::mock::{
    start_mock_server, DirectUploadMode, MockServer, MockServerOptions,
};
use picstome_sync_core::transfer::ProgressFn;

/// Start a mock server in the requested direct-upload mode.
async fn mock(mode: DirectUploadMode) -> MockServer {
    start_mock_server(MockServerOptions {
        direct_uploads: mode,
        ..Default::default()
    })
    .await
    .expect("mock server")
}

async fn login(url: &str) -> ApiClient {
    let api = ApiClient::new(Some(url), None).unwrap();
    api.dev_login().await.expect("demo login");
    api
}

/// Minimal JPEG-looking bytes: the upload preflight checks the SOI marker.
fn jpeg_bytes(size: usize, fill: u8) -> Vec<u8> {
    assert!(size >= 3);
    let mut bytes = vec![0xFF, 0xD8, 0xFF];
    bytes.resize(size, fill);
    bytes
}

#[tokio::test]
async fn direct_upload_creates_a_photo_and_reports_progress() {
    let mock = mock(DirectUploadMode::Direct).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("DIRECT_0001.jpg");
    let bytes = jpeg_bytes(900, 1);
    tokio::fs::write(&file, &bytes).await.unwrap();
    let local_hash = hash_bytes(&bytes);

    let last = Arc::new(AtomicU64::new(0));
    let total = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&last);
    let seen_total = Arc::clone(&total);
    let on_bytes: ProgressFn = Arc::new(move |sent, all| {
        seen.store(sent, Ordering::SeqCst);
        seen_total.store(all, Ordering::SeqCst);
    });

    let response = api
        .upload_photo_with_progress("G123", "DIRECT_0001.jpg", &file, 900, None, Some(on_bytes))
        .await
        .expect("direct upload must succeed");

    assert_eq!(response.version_count, Some(1));
    assert!(!response.unchanged);
    assert_eq!(mock.state.sign_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.state.complete_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.state.multipart_calls.load(Ordering::SeqCst), 0);

    // The bytes went through the presigned PUT, so progress hit (size, size).
    assert_eq!(last.load(Ordering::SeqCst), 900);
    assert_eq!(total.load(Ordering::SeqCst), 900);

    let manifest = api.manifest("G123").await.unwrap();
    let photo = manifest
        .photos
        .iter()
        .find(|photo| photo.identity_key.as_deref() == Some("image:direct_0001"))
        .expect("uploaded photo in the manifest");
    assert_eq!(photo.hash.as_deref(), Some(local_hash.as_str()));

    mock.close().await;
}

#[tokio::test]
async fn repeating_the_same_upload_is_unchanged() {
    let mock = mock(DirectUploadMode::Direct).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("REPEAT_0001.jpg");
    tokio::fs::write(&file, jpeg_bytes(900, 2)).await.unwrap();

    let first = api
        .upload_photo("G123", "REPEAT_0001.jpg", &file, 900, None)
        .await
        .unwrap();
    assert_eq!(first.version_count, Some(1));

    let second = api
        .upload_photo("G123", "REPEAT_0001.jpg", &file, 900, None)
        .await
        .unwrap();
    assert!(second.unchanged);
    assert_eq!(second.version_count, Some(1));
    assert_eq!(mock.state.sign_calls.load(Ordering::SeqCst), 2);
    assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.state.complete_calls.load(Ordering::SeqCst), 1);

    mock.close().await;
}

#[tokio::test]
async fn unavailable_uploads_fall_back_to_multipart() {
    let mock = mock(DirectUploadMode::Unavailable).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("FALLBACK_0001.jpg");
    tokio::fs::write(&file, jpeg_bytes(900, 3)).await.unwrap();

    let response = api
        .upload_photo("G123", "FALLBACK_0001.jpg", &file, 900, None)
        .await
        .unwrap();
    assert_eq!(response.version_count, Some(1));
    assert_eq!(mock.state.multipart_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 0);

    mock.close().await;
}

#[tokio::test]
async fn unsupported_servers_fall_back_to_multipart() {
    let mock = mock(DirectUploadMode::Unsupported).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("OLD_0001.jpg");
    tokio::fs::write(&file, jpeg_bytes(900, 4)).await.unwrap();

    let response = api
        .upload_photo("G123", "OLD_0001.jpg", &file, 900, None)
        .await
        .unwrap();
    assert_eq!(response.version_count, Some(1));
    assert_eq!(mock.state.multipart_calls.load(Ordering::SeqCst), 1);

    mock.close().await;
}

#[tokio::test]
async fn a_failed_put_is_retried_with_a_fresh_sign() {
    let mock = mock(DirectUploadMode::Direct).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("RETRY_0001.jpg");
    tokio::fs::write(&file, jpeg_bytes(900, 5)).await.unwrap();
    mock.state.fail_next_puts.store(1, Ordering::SeqCst);

    let response = api
        .upload_photo("G123", "RETRY_0001.jpg", &file, 900, None)
        .await
        .expect("the second PUT must succeed");
    assert_eq!(response.version_count, Some(1));
    assert_eq!(mock.state.sign_calls.load(Ordering::SeqCst), 2);
    assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 2);
    assert_eq!(mock.state.complete_calls.load(Ordering::SeqCst), 1);

    mock.close().await;
}

#[tokio::test]
async fn an_integrity_error_re_signs_and_reuploads() {
    let mock = mock(DirectUploadMode::Direct).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("INTEGRITY_0001.jpg");
    tokio::fs::write(&file, jpeg_bytes(900, 6)).await.unwrap();
    mock.state
        .fail_next_completes_with_integrity_error
        .store(1, Ordering::SeqCst);

    let response = api
        .upload_photo("G123", "INTEGRITY_0001.jpg", &file, 900, None)
        .await
        .expect("re-signing must recover");
    assert_eq!(response.version_count, Some(1));
    assert_eq!(mock.state.sign_calls.load(Ordering::SeqCst), 2);
    assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 2);
    assert_eq!(mock.state.complete_calls.load(Ordering::SeqCst), 2);

    mock.close().await;
}

#[tokio::test]
async fn persistent_storage_errors_exhaust_the_attempts() {
    let mock = mock(DirectUploadMode::Direct).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("BROKEN_0001.jpg");
    tokio::fs::write(&file, jpeg_bytes(900, 7)).await.unwrap();
    mock.state.fail_next_puts.store(10, Ordering::SeqCst);

    let error = api
        .upload_photo("G123", "BROKEN_0001.jpg", &file, 900, None)
        .await
        .expect_err("every PUT fails");
    assert_eq!(error.code(), "storage_error");
    assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 3);

    mock.close().await;
}

#[tokio::test]
async fn oversized_files_are_rejected_before_any_request() {
    let mock = mock(DirectUploadMode::Direct).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("HUGE_0001.jpg");
    tokio::fs::write(&file, jpeg_bytes(64, 8)).await.unwrap();

    let error = api
        .upload_photo("G123", "HUGE_0001.jpg", &file, MAX_UPLOAD_BYTES + 1, None)
        .await
        .expect_err("oversized files are skipped");
    assert!(matches!(error, CoreError::InvalidData(_)), "{error:?}");
    assert!(error.to_string().contains("5 GB"), "{error}");
    assert_eq!(mock.state.sign_calls.load(Ordering::SeqCst), 0);

    mock.close().await;
}

#[tokio::test]
async fn sign_rejections_are_returned_without_a_put() {
    let mock = mock(DirectUploadMode::Direct).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    // ".jpg" has no usable stem, so identity_key rejects it.
    let file = dir.path().join("hidden.jpg");
    tokio::fs::write(&file, jpeg_bytes(64, 9)).await.unwrap();

    let error = api
        .upload_photo("G123", ".jpg", &file, 64, None)
        .await
        .expect_err("the server rejects invalid filenames");
    match &error {
        CoreError::Api { code, message, .. } => {
            assert_eq!(code, "invalid_filename");
            assert!(message.contains("Invalid filename"), "{message}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 0);

    mock.close().await;
}

#[tokio::test]
async fn an_uppercase_hash_is_sent_lowercase_and_dedupes() {
    let mock = mock(DirectUploadMode::Direct).await;
    let api = login(&mock.url).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("CASE_0001.jpg");
    let bytes = jpeg_bytes(900, 10);
    tokio::fs::write(&file, &bytes).await.unwrap();
    let hash = hash_file(&file).await.unwrap();
    let uppercase = hash.to_ascii_uppercase();

    let first = api
        .upload_photo("G123", "CASE_0001.jpg", &file, 900, Some(&uppercase))
        .await
        .expect("upload with an uppercase hash");
    assert_eq!(first.version_count, Some(1));

    let second = api
        .upload_photo("G123", "CASE_0001.jpg", &file, 900, Some(&hash))
        .await
        .unwrap();
    assert!(second.unchanged);
    assert_eq!(second.version_count, Some(1));
    assert_eq!(mock.state.put_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.state.complete_calls.load(Ordering::SeqCst), 1);

    mock.close().await;
}
