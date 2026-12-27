//! In-process tar.zst extraction with strict path-traversal rejection.

use std::io;
use std::path::{Component, Path, PathBuf};

/// Errors from archive extraction.
#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("archive entry escapes the destination: {0}")]
    Escapes(String),
    #[error("speech-multi archive is not a valid zstd stream: {0}")]
    Zstd(String),
    #[error("{archive} is not a zip archive")]
    NotZip { archive: String },
    #[error("{archive} uses the zip64 format, which speech-multi does not read")]
    Zip64 { archive: String },
    #[error("{archive} has a damaged central directory at entry {index}")]
    DamagedCentral { archive: String, index: usize },
    #[error("{archive} has a damaged local header for {name}")]
    DamagedLocal { archive: String, name: String },
    #[error(
        "{archive} entry {name} needs the zip64 extra field, which speech-multi does not read"
    )]
    Zip64Entry { archive: String, name: String },
    #[error("{archive} entry {name} uses unsupported compression {method}")]
    UnsupportedCompression {
        archive: String,
        name: String,
        method: u16,
    },
    #[error("{archive} contains an entry that escapes the destination: {name}")]
    ZipEscapes { archive: String, name: String },
}

/// Reject absolute paths, drive prefixes and parent-directory components.
pub(crate) fn validate_relative_path(path: &Path) -> Result<PathBuf, ExtractError> {
    if path.as_os_str().is_empty() {
        return Ok(PathBuf::new());
    }
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ExtractError::Escapes(path.to_string_lossy().into_owned()));
            }
        }
    }
    Ok(relative)
}

/// Expand one .tar.zst archive into destination, in process.
pub fn extract_tar_zst(archive: &Path, destination: &Path) -> Result<(), ExtractError> {
    let file = std::fs::File::open(archive)?;
    let decoder = ruzstd::decoding::StreamingDecoder::new(std::io::BufReader::new(file))
        .map_err(|error| ExtractError::Zstd(error.to_string()))?;
    let mut reader = tar::Archive::new(decoder);
    std::fs::create_dir_all(destination)?;
    for entry in reader.entries()? {
        let mut entry = entry?;
        let raw_path = entry.path()?.into_owned();
        if raw_path.as_os_str().is_empty() {
            continue;
        }
        let relative = validate_relative_path(&raw_path)?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = destination.join(&relative);
        let entry_type = entry.header().entry_type();
        if entry_type.is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if !entry_type.is_file() {
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&target)?;
        io::copy(&mut entry, &mut output)?;
    }
    Ok(())
}
