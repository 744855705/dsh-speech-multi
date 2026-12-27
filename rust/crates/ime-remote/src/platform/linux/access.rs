//! Whether this account can read the remote's raw HID reports.

use crate::access_flow::{presence_of, Presence};
use crate::platform::linux::devices::discover;
use crate::platform::{needs, ready, AccessState, AccessStep};

/// The rule that grants access.
pub const KEYS_RULE: &str = "SUBSYSTEM==\"hidraw\", ATTRS{id/vendor}==\"18d1\", ATTRS{id/product}==\"9450\",\n  TAG+=\"uaccess\"\nSUBSYSTEM==\"hidraw\", ATTRS{name}==\"Chromecast Remote\", TAG+=\"uaccess\"";

/// The exact shell lines the settings page offers to copy.
pub const KEYS_COMMAND: &str = "sudo tee /etc/udev/rules.d/70-g9n9n-remote.rules >/dev/null <<'RULE'\nSUBSYSTEM==\"hidraw\", ATTRS{id/vendor}==\"18d1\", ATTRS{id/product}==\"9450\",\n  TAG+=\"uaccess\"\nSUBSYSTEM==\"hidraw\", ATTRS{name}==\"Chromecast Remote\", TAG+=\"uaccess\"\nRULE\nsudo udevadm control --reload-rules\nsudo udevadm trigger --subsystem-match=hidraw";

/// Ask about one remote, or about the situation when none is chosen yet.
pub async fn probe_access(address: Option<&str>) -> AccessState {
    let remotes = discover();
    let presence = presence_of(&remotes, address);
    let remote = match presence {
        Presence::Chosen { remote } => remote,
        Presence::None { state } | Presence::Missing { state } | Presence::Ambiguous { state } => {
            return state;
        }
    };
    match std::fs::File::open(&remote.path) {
        Ok(_) => ready(),
        Err(_) => needs(
            format!("{} is present but this account cannot read it", remote.path),
            vec![AccessStep {
                label: "Run this once, then press “Check again”.".to_string(),
                command: Some(KEYS_COMMAND.to_string()),
                file: None,
            }],
        ),
    }
}
