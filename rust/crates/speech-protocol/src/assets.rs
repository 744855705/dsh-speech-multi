//! Release manifest model and validation.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One slice of an archive published in pieces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetPart {
    /// File name of the slice inside its release.
    pub name: String,
    /// Lowercase hex SHA-256 of the slice.
    pub sha256: String,
    /// Exact slice length in bytes.
    pub bytes: u64,
}

/// One published archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetRecord {
    /// Lowercase hex SHA-256 of the archive (or the reassembled archive when split).
    pub sha256: String,
    /// Exact archive length in bytes, or the sum of the parts.
    pub bytes: u64,
    /// Release tag holding the file, when it is not the default release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// Ordered slices of an archive larger than the host's per-file ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<AssetPart>>,
}

/// Parsed manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetManifest {
    pub version: u32,
    pub files: BTreeMap<String, AssetRecord>,
}

/// Raised when the manifest is missing, malformed or inconsistent.
#[derive(Debug, thiserror::Error)]
pub enum AssetManifestError {
    #[error("speech-multi cannot read manifest {path}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("speech-multi manifest is not valid JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("speech-multi manifest does not list {0}")]
    MissingAsset(String),
    #[error("speech-multi manifest is invalid: {0}")]
    Invalid(String),
}

/// Whether a string is a lowercase 64-character hex digest.
#[must_use]
pub fn is_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl AssetPart {
    /// Validate one part record.
    pub fn validate(&self) -> Result<(), AssetManifestError> {
        if self.name.is_empty() {
            return Err(AssetManifestError::Invalid(String::from(
                "asset part name must not be empty",
            )));
        }
        if !is_hex64(&self.sha256) {
            return Err(AssetManifestError::Invalid(format!(
                "asset part {} sha256 is not 64 lowercase hex",
                self.name
            )));
        }
        if self.bytes == 0 {
            return Err(AssetManifestError::Invalid(format!(
                "asset part {} bytes must be positive",
                self.name
            )));
        }
        Ok(())
    }
}

impl AssetRecord {
    /// Validate one archive record.
    pub fn validate(&self) -> Result<(), AssetManifestError> {
        if !is_hex64(&self.sha256) {
            return Err(AssetManifestError::Invalid(format!(
                "record sha256 is not 64 lowercase hex: {}",
                self.sha256
            )));
        }
        if self.bytes == 0 {
            return Err(AssetManifestError::Invalid(String::from(
                "record bytes must be positive",
            )));
        }
        if let Some(release) = &self.release {
            if release.is_empty() {
                return Err(AssetManifestError::Invalid(String::from(
                    "record release must not be empty",
                )));
            }
        }
        if let Some(parts) = &self.parts {
            if parts.is_empty() {
                return Err(AssetManifestError::Invalid(String::from(
                    "record parts must not be empty",
                )));
            }
            for part in parts {
                part.validate()?;
            }
        }
        Ok(())
    }
}

impl AssetManifest {
    /// Parse and validate a manifest document.
    pub fn parse(text: &str) -> Result<Self, AssetManifestError> {
        let manifest: Self = serde_json::from_str(text)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validate the manifest fields and every record.
    pub fn validate(&self) -> Result<(), AssetManifestError> {
        if self.version == 0 {
            return Err(AssetManifestError::Invalid(String::from(
                "manifest version must be positive",
            )));
        }
        for (archive, record) in &self.files {
            if archive.is_empty() {
                return Err(AssetManifestError::Invalid(String::from(
                    "manifest file name must not be empty",
                )));
            }
            record.validate().map_err(|error| match error {
                AssetManifestError::Invalid(message) => {
                    AssetManifestError::Invalid(format!("file {archive}: {message}"))
                }
                other => other,
            })?;
        }
        Ok(())
    }
}
