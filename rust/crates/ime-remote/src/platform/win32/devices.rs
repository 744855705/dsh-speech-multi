//! Windows remote discovery: only the model's consumer collections count.

use crate::actions::Environment;
use crate::address::normalize_address;
use crate::discovery::{dedupe_by_address, pick_remote};
use crate::platform::win32::helper_process::{list_windows_candidates, WindowsCandidate};
use crate::platform::Remote;

const FALLBACK_NAME: &str = "Chromecast Remote";
const CONSUMER_USAGE_PAGE: f64 = 0x000c as f64;
const CONSUMER_USAGE: f64 = 0x0001 as f64;

/// Keep only consumer-control collections and collapse interfaces per address.
pub fn remotes_from_candidates(candidates: &[WindowsCandidate]) -> Vec<Remote> {
    let mut remotes = Vec::new();
    for candidate in candidates {
        if candidate.usage_page != CONSUMER_USAGE_PAGE || candidate.usage != CONSUMER_USAGE {
            continue;
        }
        if candidate.input_length <= 0.0 {
            continue;
        }
        let Some(address) = normalize_address(Some(&candidate.address)) else {
            continue;
        };
        let name = if candidate.name.trim().is_empty() {
            FALLBACK_NAME.to_string()
        } else {
            candidate.name.clone()
        };
        remotes.push(Remote {
            address,
            name,
            path: candidate.path.clone(),
        });
    }
    dedupe_by_address(&remotes)
}

/// Every G9N9N the Windows system currently enumerates.
pub async fn discover(environment: &Environment) -> Vec<Remote> {
    match list_windows_candidates(environment).await {
        Ok(candidates) => remotes_from_candidates(&candidates),
        Err(_) => Vec::new(),
    }
}

/// Resolve the remembered selection against what is actually present.
pub async fn resolve_address(chosen: Option<&str>, environment: &Environment) -> Option<String> {
    let remotes = discover(environment).await;
    pick_remote(chosen, &remotes)
}
