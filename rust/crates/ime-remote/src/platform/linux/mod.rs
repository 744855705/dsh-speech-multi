//! The Linux backend.

use std::sync::Arc;

use async_trait::async_trait;

use crate::platform::linux::access::probe_access;
use crate::platform::linux::bluez::open_atvv;
use crate::platform::linux::devices::{discover, resolve_address};
use crate::platform::linux::hidraw::open_reports;
use crate::platform::{
    AccessOptions, AccessState, Backend, KeyHandlers, KeyTransport, ListOptions, Remote,
    VoiceHandlers, VoiceTransport,
};

pub mod access;
pub mod bluez;
pub mod devices;
pub mod hidraw;

/// The Linux backend assembled from BlueZ and hidraw.
pub struct LinuxBackend {
    platform: String,
}

#[async_trait]
impl Backend for LinuxBackend {
    fn platform(&self) -> &str {
        &self.platform
    }

    async fn open_voice(
        &self,
        address: &str,
        handlers: VoiceHandlers,
    ) -> Result<Arc<dyn VoiceTransport>, String> {
        open_atvv(address, handlers).await
    }

    async fn open_keys(
        &self,
        address: &str,
        handlers: KeyHandlers,
    ) -> Result<Arc<dyn KeyTransport>, String> {
        open_reports(address, handlers).await
    }

    async fn access(&self, address: Option<&str>, _options: AccessOptions) -> AccessState {
        probe_access(address).await
    }

    async fn list(&self, _options: ListOptions) -> Vec<Remote> {
        discover()
    }

    async fn choose(&self, chosen: Option<&str>) -> Option<String> {
        resolve_address(chosen)
    }
}

/// Build the Linux backend.
pub async fn create(platform: &str) -> Result<Arc<dyn Backend>, String> {
    Ok(Arc::new(LinuxBackend {
        platform: platform.to_string(),
    }))
}
