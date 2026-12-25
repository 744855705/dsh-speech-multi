//! The Windows backend.

use std::sync::Arc;

use async_trait::async_trait;

use crate::actions::Environment;
use crate::platform::win32::access::probe_access;
use crate::platform::win32::binding_store::AddressBindings;
use crate::platform::win32::devices::{discover, resolve_address};
use crate::platform::win32::helper_process::read_windows_firmware;
use crate::platform::win32::keys::open_keys;
use crate::platform::win32::voice::open_voice;
use crate::platform::{
    AccessOptions, AccessState, Backend, KeyHandlers, KeyTransport, ListOptions, Remote,
    VoiceHandlers, VoiceTransport,
};

pub mod access;
pub mod binding_store;
pub mod devices;
pub mod helper_process;
pub mod keys;
pub mod voice;

/// The Windows backend assembled from helper-backed transports.
pub struct WindowsBackend {
    platform: String,
    environment: Environment,
    bindings: Arc<AddressBindings>,
}

impl WindowsBackend {
    pub fn new(platform: &str, environment: Environment) -> Self {
        Self {
            platform: platform.to_string(),
            environment,
            bindings: Arc::new(AddressBindings::new()),
        }
    }
}

#[async_trait]
impl Backend for WindowsBackend {
    fn platform(&self) -> &str {
        &self.platform
    }

    async fn open_voice(
        &self,
        address: &str,
        handlers: VoiceHandlers,
    ) -> Result<Arc<dyn VoiceTransport>, String> {
        open_voice(
            address,
            handlers,
            Some(self.bindings.clone()),
            &self.environment,
        )
        .await
    }

    async fn open_keys(
        &self,
        address: &str,
        handlers: KeyHandlers,
    ) -> Result<Arc<dyn KeyTransport>, String> {
        open_keys(
            address,
            handlers,
            Some(self.bindings.clone()),
            &self.environment,
        )
        .await
    }

    async fn access(&self, address: Option<&str>, _options: AccessOptions) -> AccessState {
        probe_access(address, &self.environment).await
    }

    async fn list(&self, _options: ListOptions) -> Vec<Remote> {
        discover(&self.environment).await
    }

    async fn choose(&self, chosen: Option<&str>) -> Option<String> {
        resolve_address(chosen, &self.environment).await
    }

    async fn firmware(&self, address: &str) -> Option<String> {
        read_windows_firmware(address, &self.environment).await
    }
}

/// Build the Windows backend from the current process environment.
pub async fn create(platform: &str) -> Result<Arc<dyn Backend>, String> {
    Ok(Arc::new(WindowsBackend::new(
        platform,
        crate::actions::process_environment(),
    )))
}

/// Build the Windows backend with an explicit environment (tests).
pub fn create_with(platform: &str, environment: Environment) -> Arc<dyn Backend> {
    Arc::new(WindowsBackend::new(platform, environment))
}
