//! Remote-key action backends for the three platforms.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;

use crate::platform::{AccessState, ParsedChord};

pub mod chord;
pub mod command;
pub mod darwin;
pub mod executor;
pub mod linux;
pub mod win32;

/// Process environment as an owned map, so loaders stay testable.
pub type Environment = HashMap<String, String>;

/// Snapshot the current process environment.
pub fn process_environment() -> Environment {
    std::env::vars().collect()
}

/// A platform keyboard injector.
#[async_trait]
pub trait KeyboardPlatform: Send + Sync {
    async fn inject(&self, chord: &ParsedChord) -> Result<(), String>;
    async fn access(&self) -> AccessState;
    async fn dispose(&self) -> Result<(), String> {
        Ok(())
    }
}

/// A platform application/URL launcher.
#[async_trait]
pub trait Launcher: Send + Sync {
    async fn open(&self, target: &str) -> Result<(), String>;
}

/// All system-action capabilities of one platform.
pub struct PlatformActions {
    pub platform: String,
    pub keyboard: Arc<dyn KeyboardPlatform>,
    pub launcher: Arc<dyn Launcher>,
}

/// Load the action backend for a platform.
pub fn load_platform_actions(
    platform: &str,
    environment: &Environment,
) -> Option<Arc<PlatformActions>> {
    let actions = match crate::platform::canonical_platform(platform) {
        "linux" => linux::create_actions(environment),
        "win32" => win32::create_actions(environment),
        "darwin" => darwin::create_actions(environment),
        _ => return None,
    };
    Some(Arc::new(actions))
}
