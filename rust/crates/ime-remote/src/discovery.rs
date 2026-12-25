//! Rules every platform's discovery shares.

use crate::address::normalize_address;
use crate::platform::Remote;

/// Anything with a Bluetooth address, as discovery reports it.
pub trait Identified {
    fn address(&self) -> &str;
}

impl Identified for Remote {
    fn address(&self) -> &str {
        &self.address
    }
}

/// Keep one entry per remote, in the order the system listed them.
pub fn dedupe_by_address<T: Identified + Clone>(found: &[T]) -> Vec<T> {
    let mut seen: Vec<String> = Vec::new();
    let mut kept = Vec::new();
    for item in found {
        if seen.iter().any(|address| address == item.address()) {
            continue;
        }
        seen.push(item.address().to_string());
        kept.push(item.clone());
    }
    kept
}

/// Which remote to use when the user has not chosen one.
pub fn pick_remote<T: Identified>(chosen: Option<&str>, available: &[T]) -> Option<String> {
    let wanted = normalize_address(chosen);
    if let Some(wanted) = wanted {
        return available
            .iter()
            .any(|remote| remote.address() == wanted)
            .then_some(wanted);
    }
    if available.len() == 1 {
        return available.first().map(|remote| remote.address().to_string());
    }
    None
}
