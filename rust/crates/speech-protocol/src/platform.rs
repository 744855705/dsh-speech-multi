//! Host platform identifiers shared by the Rust unification crates.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The four host platforms the unified runtime supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PlatformId {
    #[serde(rename = "linux")]
    Linux,
    #[serde(rename = "darwin")]
    Darwin,
    #[serde(rename = "win32", alias = "windows")]
    Windows,
    #[serde(rename = "android")]
    Android,
}

/// Error returned when a platform name is not recognised.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown platform: {0}")]
pub struct ParsePlatformError(pub String);

impl PlatformId {
    /// Canonical platform name, matching the baseline Node platform strings.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Darwin => "darwin",
            Self::Windows => "win32",
            Self::Android => "android",
        }
    }

    /// Whether this platform uses Windows named pipes and Windows process handling.
    #[must_use]
    pub const fn is_windows(self) -> bool {
        matches!(self, Self::Windows)
    }

    /// Whether this platform uses Unix domain sockets.
    #[must_use]
    pub const fn is_unix(self) -> bool {
        !self.is_windows()
    }
}

impl fmt::Display for PlatformId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for PlatformId {
    type Err = ParsePlatformError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let platform = match value {
            "linux" => Self::Linux,
            "darwin" | "macos" => Self::Darwin,
            "win32" | "windows" => Self::Windows,
            "android" => Self::Android,
            other => return Err(ParsePlatformError(other.to_string())),
        };
        Ok(platform)
    }
}
