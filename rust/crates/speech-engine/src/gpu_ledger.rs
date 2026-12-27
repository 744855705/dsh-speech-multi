//! Cross-process VRAM ledger operations shared by the engine and providers.

use std::path::Path;

use speech_platform::process_alive;

pub use speech_gpu::ledger::{
    precheck_vram, read_vram_reservations, release_provider_vram, release_vram_id, reserve_vram,
    vram_reservation_of, InsufficientVram, PrecheckResult, Reservation, VramEntry, VramError,
};

/// Provider ids currently holding VRAM other than the caller.
pub async fn conflicting_providers(data_root: &Path, provider_id: &str) -> Vec<String> {
    let mut providers: Vec<String> = read_vram_reservations(data_root)
        .await
        .into_iter()
        .filter(|entry| entry.provider_id != provider_id)
        .map(|entry| entry.provider_id)
        .collect();
    providers.sort();
    providers.dedup();
    providers
}

/// Whether a reservation still fits alongside the other live reservations.
pub async fn still_fits(
    data_root: &Path,
    provider_id: &str,
    needed_bytes: u64,
    capacity_bytes: u64,
) -> PrecheckResult {
    precheck_vram(data_root, provider_id, needed_bytes, capacity_bytes).await
}

/// Best-effort release of all reservations held by the current process for a provider.
pub async fn release_current(data_root: &Path, provider_id: &str) {
    release_provider_vram(data_root, provider_id, None).await;
}

/// Prune one reservation whose owning process is already dead.
///
/// Returns true when a dead holder was detected and the release was issued.
pub async fn prune_dead_reservation(data_root: &Path, provider_id: &str, pid: u32) -> bool {
    if process_alive(pid) {
        return false;
    }
    release_provider_vram(data_root, provider_id, Some(pid)).await;
    true
}

/// Release one exact reservation id.
pub async fn release_exact(data_root: &Path, id: &str) {
    release_vram_id(data_root, id).await;
}

/// Reserve for one provider instance.
pub async fn reserve_instance(
    data_root: &Path,
    provider_id: &str,
    bytes: u64,
    capacity_bytes: u64,
    instance_id: &str,
) -> Result<Reservation, VramError> {
    reserve_vram(data_root, provider_id, bytes, capacity_bytes, instance_id).await
}

/// Read one provider's live reservation.
pub async fn reservation_of(data_root: &Path, provider_id: &str) -> Option<VramEntry> {
    vram_reservation_of(data_root, provider_id).await
}
