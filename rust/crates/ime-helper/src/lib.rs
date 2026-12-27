//! Rust implementation of the IME helper (`dsh-speech-ime-helper`).
//!
//! Mirrors the baseline `ime/helper/*.ts` modules: the local control server, the IME session state
//! machine, trailing-silence auto-stop, three-platform hotkey specs, macOS shortcut conflict
//! detection, the host recorder, the embedded axum settings center, and the Windows-native WASAPI
//! capture plus `--stop-self` process cleanup.

pub mod auto_stop;
pub mod cli;
pub mod darwin_hotkey_conflict;
pub mod hotkey_spec;
pub mod recorder;
pub mod server;
pub mod session;
pub mod session_actor;
pub mod settings;
pub mod settings_web;
pub mod status_notifier;
pub mod stop_self;
pub mod triggers;
pub mod ui_spec;
pub mod wasapi;

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "ime-helper");
        assert!(!CRATE_VERSION.is_empty());
    }
}
