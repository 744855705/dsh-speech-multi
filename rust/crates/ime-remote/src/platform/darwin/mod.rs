//! The macOS backend.

use std::sync::Arc;

use async_trait::async_trait;

use crate::actions::Environment;
use crate::platform::darwin::access::probe_access;
use crate::platform::darwin::devices::{discover, firmware_at, resolve_address};
use crate::platform::darwin::helper_process::resolve_remote_peripheral;
use crate::platform::darwin::keys::open_keys;
use crate::platform::darwin::media_keys::DarwinMediaKeySwitch;
use crate::platform::darwin::voice::open_atvv;
use crate::platform::{
    AccessOptions, AccessState, Backend, KeyHandlers, KeyTransport, ListOptions, MediaKeySwitch,
    Remote, VoiceHandlers, VoiceTransport,
};

pub mod access;
pub mod devices;
pub mod helper_process;
pub mod keys;
pub mod log_keys;
pub mod log_recovery;
pub mod media_keys;
pub mod profile;
pub mod voice;

/// The macOS backend assembled from helper-backed transports.
pub struct DarwinBackend {
    platform: String,
    environment: Environment,
}

impl DarwinBackend {
    pub fn new(platform: &str, environment: Environment) -> Self {
        Self {
            platform: platform.to_string(),
            environment,
        }
    }
}

#[async_trait]
impl Backend for DarwinBackend {
    fn platform(&self) -> &str {
        &self.platform
    }

    async fn open_voice(
        &self,
        address: &str,
        handlers: VoiceHandlers,
    ) -> Result<Arc<dyn VoiceTransport>, String> {
        let peripheral = resolve_remote_peripheral(address, &self.environment).await?;
        open_atvv(address, &peripheral, handlers, &self.environment).await
    }

    async fn open_keys(
        &self,
        address: &str,
        handlers: KeyHandlers,
    ) -> Result<Arc<dyn KeyTransport>, String> {
        open_keys(address, handlers, &self.environment).await
    }

    async fn access(&self, address: Option<&str>, options: AccessOptions) -> AccessState {
        probe_access(address, options.fresh, &self.environment).await
    }

    async fn list(&self, options: ListOptions) -> Vec<Remote> {
        discover(options.fresh)
            .await
            .into_iter()
            .map(|remote| Remote {
                address: remote.address,
                name: remote.name,
                path: remote.path,
            })
            .collect()
    }

    async fn choose(&self, chosen: Option<&str>) -> Option<String> {
        resolve_address(chosen, None).await
    }

    async fn firmware(&self, address: &str) -> Option<String> {
        firmware_at(address).await
    }

    fn media_keys(&self) -> Option<Arc<dyn MediaKeySwitch>> {
        Some(Arc::new(DarwinMediaKeySwitch))
    }
}

/// Build the macOS backend from the current process environment.
pub async fn create(platform: &str) -> Result<Arc<dyn Backend>, String> {
    Ok(Arc::new(DarwinBackend::new(
        platform,
        crate::actions::process_environment(),
    )))
}

/// Build the macOS backend with an explicit environment (tests).
pub fn create_with(platform: &str, environment: Environment) -> Arc<dyn Backend> {
    Arc::new(DarwinBackend::new(platform, environment))
}
