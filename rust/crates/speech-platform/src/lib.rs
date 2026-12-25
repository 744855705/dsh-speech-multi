//! Skeleton crate for speech-platform; behaviour is implemented by the Rust unification follow-up tasks.

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-platform");
        assert!(!CRATE_VERSION.is_empty());
    }
}
