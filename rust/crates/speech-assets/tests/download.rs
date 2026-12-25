use std::path::{Path, PathBuf};

use speech_assets::{
    archive_url, asset_for, asset_url, download_archive, download_segments, load_manifest,
    verify_file, DownloadError, DownloadOptions,
};
use speech_protocol::{AssetManifestError, AssetRecord, CancellationToken};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "dsh-speech-assets-{label}-{}-{}",
            std::process::id(),
            speech_protocol::random_hex(4)?
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    text
}

#[test]
fn urls_encode_and_switch_release() {
    assert_eq!(
        archive_url(
            "https://example.test/releases/download/models-v1/",
            "vad.tar.zst"
        ),
        "https://example.test/releases/download/models-v1/vad.tar.zst"
    );
    assert_eq!(
        archive_url("https://example.test/base", "model x+z.tar.zst"),
        "https://example.test/base/model%20x%2Bz.tar.zst"
    );
    let record = AssetRecord {
        sha256: "a".repeat(64),
        bytes: 1,
        release: Some(String::from("gpu-v1")),
        parts: None,
    };
    assert_eq!(
        asset_url(
            "https://example.test/releases/download/models-v1",
            Some(&record),
            "model.tar.zst"
        ),
        "https://example.test/releases/download/gpu-v1/model.tar.zst"
    );
    assert_eq!(
        asset_url(
            "https://example.test/releases/download/models-v1",
            None,
            "vad.tar.zst"
        ),
        "https://example.test/releases/download/models-v1/vad.tar.zst"
    );
}

#[test]
fn manifest_loads_runtime_assets_and_reports_missing_archive() -> TestResult {
    let manifest_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../runtime/assets.json");
    let manifest = load_manifest(&manifest_path)?;
    assert!(manifest.version >= 1);
    assert!(!manifest.files.is_empty());
    let record = asset_for(&manifest, "vad.tar.zst")?;
    assert_eq!(record.sha256.len(), 64);
    assert!(record.bytes > 0);
    match asset_for(&manifest, "missing.tar.zst") {
        Err(AssetManifestError::MissingAsset(name)) => assert_eq!(name, "missing.tar.zst"),
        other => return Err(format!("expected missing asset error, got {other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn verify_file_and_public_downloads_reject_plain_http() -> TestResult {
    let dir = TempDir::new("verify")?;
    let file = dir.path().join("payload.bin");
    let body = b"hello";
    std::fs::write(&file, body)?;
    let record = AssetRecord {
        sha256: hex(&{
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(body);
            hasher.finalize().to_vec()
        }),
        bytes: body.len() as u64,
        release: None,
        parts: None,
    };
    assert!(verify_file(&file, &record).await);
    let mut wrong = record.clone();
    wrong.sha256 = "0".repeat(64);
    assert!(!verify_file(&file, &wrong).await);
    assert!(!verify_file(&dir.path().join("missing.bin"), &record).await);
    std::fs::write(&file, b"hi")?;
    assert!(!verify_file(&file, &record).await);

    let options = DownloadOptions::new(CancellationToken::new());
    let destination = dir.path().join("download.bin");
    let error = download_archive(
        "http://example.invalid/archive.bin",
        &destination,
        &record,
        &options,
    )
    .await;
    assert!(matches!(error, Err(DownloadError::NonHttps(_))));
    let error = download_segments(
        "http://example.invalid/archive.bin",
        &destination,
        &record,
        &options,
        2,
    )
    .await;
    assert!(matches!(error, Err(DownloadError::NonHttps(_))));
    assert!(!destination.exists());
    Ok(())
}
