//! The three answers every permission probe starts with.

use crate::address::normalize_address;
use crate::discovery::Identified;
use crate::platform::{needs, AccessState, AccessStep};

/// What the probe should do next.
#[derive(Debug, Clone)]
pub enum Presence<T> {
    None { state: AccessState },
    Missing { state: AccessState },
    Ambiguous { state: AccessState },
    Chosen { remote: T },
}

/// Decide the presence part of an access probe.
pub fn presence_of<T: Identified + Clone>(remotes: &[T], address: Option<&str>) -> Presence<T> {
    if remotes.is_empty() {
        return Presence::None {
            state: needs(
                "the remote is not connected",
                vec![AccessStep {
                    label: "Pair and connect the remote in the system Bluetooth settings, then press “Check again”.".to_string(),
                    command: None,
                    file: None,
                }],
            ),
        };
    }
    let wanted = normalize_address(address);
    if let Some(wanted) = wanted {
        if let Some(remote) = remotes
            .iter()
            .find(|remote| remote.address() == wanted)
            .cloned()
        {
            return Presence::Chosen { remote };
        }
        return Presence::Missing {
            state: needs(
                format!("the remote {wanted} is not connected"),
                vec![AccessStep {
                    label: "Connect that remote, or choose another one above.".to_string(),
                    command: None,
                    file: None,
                }],
            ),
        };
    }
    if remotes.len() == 1 {
        if let Some(only) = remotes.first().cloned() {
            return Presence::Chosen { remote: only };
        }
    }
    Presence::Ambiguous {
        state: needs(
            "more than one remote is connected",
            vec![AccessStep {
                label: "Choose which one to use in the remote selector above.".to_string(),
                command: None,
                file: None,
            }],
        ),
    }
}
