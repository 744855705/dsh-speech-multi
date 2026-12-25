//! Release manifest loading and download URL helpers.

use std::path::Path;

use speech_protocol::{AssetManifest, AssetManifestError, AssetRecord};

/// Read and validate a manifest file from disk.
pub fn load_manifest(path: &Path) -> Result<AssetManifest, AssetManifestError> {
    let text = std::fs::read_to_string(path).map_err(|source| AssetManifestError::Read {
        path: path.to_string_lossy().into_owned(),
        source,
    })?;
    AssetManifest::parse(&text)
}

/// Look up one archive's record.
pub fn asset_for<'manifest>(
    manifest: &'manifest AssetManifest,
    archive: &str,
) -> Result<&'manifest AssetRecord, AssetManifestError> {
    manifest
        .files
        .get(archive)
        .ok_or_else(|| AssetManifestError::MissingAsset(archive.to_string()))
}

fn encode_uri_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

/// Build the download URL for one archive.
#[must_use]
pub fn archive_url(base_url: &str, archive: &str) -> String {
    format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        encode_uri_component(archive)
    )
}

/// Build the download URL for one file of a manifest entry.
#[must_use]
pub fn asset_url(base_url: &str, record: Option<&AssetRecord>, file: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let Some(release) = record.and_then(|item| item.release.as_deref()) else {
        return archive_url(trimmed, file);
    };
    let base = match trimmed.rfind('/') {
        Some(index) => format!("{}/{}", &trimmed[..index], encode_uri_component(release)),
        None => trimmed.to_string(),
    };
    format!("{base}/{}", encode_uri_component(file))
}
