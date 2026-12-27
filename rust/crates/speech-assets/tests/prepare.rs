use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use speech_assets::{
    archive_cache, ensure_model, ensure_shared, fetch_archive, is_installed, is_shared_installed,
    join_parts, model_root, ModelAsset, ModelFamily, PrepareConfig, PrepareError, VAD_ARCHIVE,
};
use speech_platform::list_prepare_locks;
use speech_protocol::{
    AssetManifest, AssetManifestError, AssetPart, AssetRecord, CancellationToken,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "dsh-speech-prepare-{label}-{}-{}",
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

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex(&hasher.finalize())
}

fn record_for(bytes: &[u8]) -> AssetRecord {
    AssetRecord {
        sha256: sha256_hex(bytes),
        bytes: bytes.len() as u64,
        release: None,
        parts: None,
    }
}

fn tar_with_file(path: &str, data: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(data.len() as u64);
    header.set_mtime(0);
    header.set_entry_type(tar::EntryType::Regular);
    builder.append_data(&mut header, path, data)?;
    builder.finish()?;
    Ok(builder.into_inner()?)
}

fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
    out.push(0x80);
    out.push(0x50);
    out.extend_from_slice(
        &u32::try_from(payload.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    let mut offset = 0usize;
    loop {
        let remaining = payload.len() - offset;
        let chunk = remaining.min(128 * 1024);
        let last = offset + chunk == payload.len();
        let header_value: u32 = u32::from(last) | ((chunk as u32) << 3);
        let bytes = header_value.to_le_bytes();
        out.extend_from_slice(&bytes[..3]);
        out.extend_from_slice(&payload[offset..offset + chunk]);
        offset += chunk;
        if last {
            break;
        }
    }
    out
}

fn config_for(data_root: &Path, manifest: AssetManifest) -> PrepareConfig {
    PrepareConfig {
        data_root: data_root.to_path_buf(),
        base_url: String::from("https://example.invalid/base"),
        manifest,
        cancellation: CancellationToken::new(),
        progress_interval_ms: 10,
        segments: None,
        on_progress: None,
        on_notice: None,
    }
}

#[tokio::test]
async fn join_parts_verifies_and_removes_destination_on_mismatch() -> TestResult {
    let dir = TempDir::new("join")?;
    let first = dir.path().join("first.part");
    let second = dir.path().join("second.part");
    std::fs::write(&first, b"hello ")?;
    std::fs::write(&second, b"world")?;
    let destination = dir.path().join("joined.tar.zst");
    let record = record_for(b"hello world");
    join_parts(&[first.clone(), second.clone()], &destination, &record).await?;
    assert_eq!(std::fs::read(&destination)?, b"hello world");

    let bad_destination = dir.path().join("bad.tar.zst");
    let mut bad_record = record.clone();
    bad_record.sha256 = "f".repeat(64);
    let outcome = join_parts(&[first, second], &bad_destination, &bad_record).await;
    match outcome {
        Err(PrepareError::JoinedDigest { parts }) => assert_eq!(parts, 2),
        other => return Err(format!("expected joined digest error, got {other:?}").into()),
    }
    assert!(!bad_destination.exists());
    Ok(())
}

#[tokio::test]
async fn ensure_model_uses_cached_archive_and_validation_markers() -> TestResult {
    let dir = TempDir::new("model")?;
    let data_root = dir.path().join("data");
    let archive_bytes = raw_zstd_frame(&tar_with_file("model-x/tokens.txt", b"tok")?);
    let record = record_for(&archive_bytes);
    let manifest = AssetManifest {
        version: 1,
        files: BTreeMap::from([(String::from("x.tar.zst"), record)]),
    };
    std::fs::create_dir_all(data_root.join(".cache"))?;
    std::fs::write(data_root.join(".cache").join("x.tar.zst"), &archive_bytes)?;
    let config = config_for(&data_root, manifest);
    let model = ModelAsset {
        id: String::from("multi-xasr"),
        family: ModelFamily::Xasr,
        root: String::from("model-x"),
        archive: String::from("x.tar.zst"),
    };
    let root = model_root(&data_root, &model);
    assert!(!is_installed(&root, ModelFamily::Xasr));
    let ensured = ensure_model(&config, &model).await?;
    assert_eq!(ensured, root);
    assert!(is_installed(&root, ModelFamily::Xasr));
    assert_eq!(std::fs::read(root.join("tokens.txt"))?, b"tok");
    assert_eq!(
        archive_cache(&data_root, &model),
        data_root.join(".cache").join("x.tar.zst")
    );
    assert!(archive_cache(&data_root, &model).exists());
    assert!(list_prepare_locks(&data_root).await?.is_empty());
    assert_eq!(ensure_model(&config, &model).await?, root);

    let missing_root_data = dir.path().join("missing-root");
    let archive_bytes = raw_zstd_frame(&tar_with_file("other/readme.txt", b"readme")?);
    let record = record_for(&archive_bytes);
    let manifest = AssetManifest {
        version: 1,
        files: BTreeMap::from([(String::from("y.tar.zst"), record)]),
    };
    std::fs::create_dir_all(missing_root_data.join(".cache"))?;
    std::fs::write(
        missing_root_data.join(".cache").join("y.tar.zst"),
        &archive_bytes,
    )?;
    let config = config_for(&missing_root_data, manifest);
    let missing = ModelAsset {
        id: String::from("multi-funasr"),
        family: ModelFamily::Funasr,
        root: String::from("model-missing"),
        archive: String::from("y.tar.zst"),
    };
    let outcome = ensure_model(&config, &missing).await;
    match outcome {
        Err(PrepareError::MissingContent { archive, root }) => {
            assert_eq!(archive, "y.tar.zst");
            assert_eq!(root, "model-missing");
        }
        other => return Err(format!("expected missing content error, got {other:?}").into()),
    }
    assert!(!missing_root_data.join("model-missing").exists());
    assert!(list_prepare_locks(&missing_root_data).await?.is_empty());

    let empty_data = dir.path().join("empty-manifest");
    let config = config_for(
        &empty_data,
        AssetManifest {
            version: 1,
            files: BTreeMap::new(),
        },
    );
    match ensure_model(&config, &missing).await {
        Err(PrepareError::Manifest(AssetManifestError::MissingAsset(name))) => {
            assert_eq!(name, "y.tar.zst");
        }
        other => return Err(format!("expected missing manifest entry, got {other:?}").into()),
    }
    assert!(list_prepare_locks(&empty_data).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn ensure_shared_installs_vad_marker_and_handles_absent_archive() -> TestResult {
    let dir = TempDir::new("shared")?;
    let data_root = dir.path().join("data");
    let archive_bytes = raw_zstd_frame(&tar_with_file("vad/fsmn.onnx", b"vad")?);
    let record = record_for(&archive_bytes);
    let manifest = AssetManifest {
        version: 1,
        files: BTreeMap::from([(String::from(VAD_ARCHIVE), record)]),
    };
    std::fs::create_dir_all(data_root.join(".cache"))?;
    std::fs::write(data_root.join(".cache").join(VAD_ARCHIVE), &archive_bytes)?;
    let config = config_for(&data_root, manifest);
    assert!(!is_shared_installed(&data_root));
    let paths = ensure_shared(&config).await?;
    assert_eq!(paths.vad, Some(data_root.join("vad")));
    assert!(is_shared_installed(&data_root));
    assert!(list_prepare_locks(&data_root).await?.is_empty());
    assert_eq!(
        ensure_shared(&config).await?.vad,
        Some(data_root.join("vad"))
    );

    let empty_root = dir.path().join("empty");
    let config = config_for(
        &empty_root,
        AssetManifest {
            version: 1,
            files: BTreeMap::new(),
        },
    );
    let paths = ensure_shared(&config).await?;
    assert_eq!(paths.vad, None);
    assert!(!is_shared_installed(&empty_root));
    assert!(list_prepare_locks(&empty_root).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn fetch_archive_reuses_verified_merged_file_and_joins_parts() -> TestResult {
    let dir = TempDir::new("fetch")?;
    let data_root = dir.path().join("data");
    let cache = data_root.join(".cache");
    std::fs::create_dir_all(&cache)?;
    let part1 = b"abc";
    let part2 = b"def";
    let full = b"abcdef";
    let record = AssetRecord {
        sha256: sha256_hex(full),
        bytes: 6,
        release: None,
        parts: Some(vec![
            AssetPart {
                name: String::from("joined.part1"),
                sha256: sha256_hex(part1),
                bytes: 3,
            },
            AssetPart {
                name: String::from("joined.part2"),
                sha256: sha256_hex(part2),
                bytes: 3,
            },
        ]),
    };
    let manifest = AssetManifest {
        version: 1,
        files: BTreeMap::from([(String::from("joined.tar.zst"), record.clone())]),
    };
    let config = config_for(&data_root, manifest);
    std::fs::write(cache.join("joined.tar.zst"), full)?;
    let cached = fetch_archive(&config, "joined.tar.zst", &record).await?;
    assert_eq!(cached, cache.join("joined.tar.zst"));
    assert_eq!(std::fs::read(&cached)?, full);
    assert!(!cache.join("joined.part1").exists());

    std::fs::remove_file(&cached)?;
    std::fs::write(cache.join("joined.part1"), part1)?;
    std::fs::write(cache.join("joined.part2"), part2)?;
    let cached = fetch_archive(&config, "joined.tar.zst", &record).await?;
    assert_eq!(std::fs::read(&cached)?, full);
    assert!(!cache.join("joined.part1").exists());
    assert!(!cache.join("joined.part2").exists());
    Ok(())
}
