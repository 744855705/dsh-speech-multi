//! Concurrent release-asset download and in-process archive extraction.

pub mod assets;
pub mod download;
pub mod prepare;
pub mod tar;
pub mod zip;

pub use assets::{archive_url, asset_for, asset_url, load_manifest};
pub use download::{
    download_archive, download_segments, verify_file, DownloadError, DownloadOptions,
    DownloadProgress, ProgressCallback, MAX_SEGMENTS, MIN_SEGMENTED_BYTES,
};
pub use prepare::{
    archive_cache, ensure_model, ensure_shared, fetch_archive, is_installed, is_shared_installed,
    join_parts, model_root, ModelAsset, ModelFamily, PrepareConfig, PrepareError, SharedPaths,
    VAD_ARCHIVE,
};
pub use tar::{extract_tar_zst, ExtractError};
pub use zip::{extract_zip, read_zip, ZipEntry};

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-assets");
        assert!(!CRATE_VERSION.is_empty());
    }
}
