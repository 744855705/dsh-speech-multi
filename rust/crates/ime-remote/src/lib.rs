//! G9N9N remote-control protocol stack, configuration, action executor and
//! three-platform transports migrated from `ime/remote/`.

pub mod access_flow;
pub mod actions;
pub mod address;
pub mod adpcm;
pub mod atvv;
pub mod config;
pub mod controller;
pub mod device_assignment;
pub mod discovery;
pub mod frame_classifier;
pub mod key_session;
pub mod key_source;
pub mod keys;
pub mod link;
pub mod platform;
pub mod voice_episodes;
pub mod voice_firmware;
pub mod voice_session;
pub mod wav;

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
