//! One device-assignment rule shared by every platform.
//!
//! A platform transport reports where a frame or report actually came from; a
//! session is bound to one selected remote. Data attributed to another device
//! must not reach its voice state machine or key folding. Transports that cannot
//! attribute data (test doubles and legacy helpers) omit the source and are not
//! filtered.

use crate::address::normalize_address;
use crate::platform::RemoteFrameSource;

/// Decide whether data from one source belongs to the selected remote.
pub fn frame_belongs_to(selected: &str, source: Option<&RemoteFrameSource>) -> bool {
    let Some(source) = source else {
        return true;
    };
    let wanted = normalize_address(Some(selected));
    let actual = normalize_address(Some(&source.address));
    matches!((wanted, actual), (Some(wanted), Some(actual)) if wanted == actual)
}

/// Named alias for callers that prefer the predicate spelling.
pub fn matches_assigned_device(selected: &str, source: &RemoteFrameSource) -> bool {
    frame_belongs_to(selected, Some(source))
}

/// Accept a frame only when it has no provenance or matches the selected remote.
pub fn accept_from_source(selected: &str, source: Option<&RemoteFrameSource>) -> bool {
    frame_belongs_to(selected, source)
}
