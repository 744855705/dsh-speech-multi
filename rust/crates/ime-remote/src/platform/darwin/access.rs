//! What macOS wants before the remote can be used.

use crate::access_flow::{presence_of, Presence};
use crate::actions::Environment;
use crate::platform::darwin::devices::discover;
use crate::platform::darwin::helper_process::{helper_problem, read_input_monitoring};
use crate::platform::darwin::profile::{
    is_profile_installed, profile_problem, PROFILE_HINT, PROFILE_HREF,
};
use crate::platform::{needs, ready, AccessFile, AccessState, AccessStep};

const INPUT_MONITORING: &str = "Grant “Input Monitoring” to DSH Speech IME (and its g9n9n-helper when shown) in System Settings → Privacy & Security, then restart the input method.";

/// Report the state of this platform.
pub async fn probe_access(
    address: Option<&str>,
    fresh: bool,
    environment: &Environment,
) -> AccessState {
    if let Some(missing) = helper_problem(environment) {
        return needs(
            missing,
            vec![AccessStep {
                label: "Run node ime/scripts/build-darwin-helper.mjs inside the IME bundle, or rebuild the macOS package.".to_string(),
                command: None,
                file: None,
            }],
        );
    }
    let remotes = discover(fresh).await;
    let presence = presence_of(&remotes, address);
    let _remote = match presence {
        Presence::Chosen { remote } => remote,
        Presence::None { state } | Presence::Missing { state } | Presence::Ambiguous { state } => {
            return state;
        }
    };
    let monitoring = read_input_monitoring(environment).await;
    if monitoring != "granted" {
        let detail = if monitoring == "denied" {
            "the remote is connected, but this process may not read its keys"
        } else {
            "the remote is connected; Input Monitoring has not been decided yet"
        };
        return needs(
            detail,
            vec![AccessStep {
                label: INPUT_MONITORING.to_string(),
                command: None,
                file: None,
            }],
        );
    }
    if profile_problem().is_none() && !is_profile_installed(fresh).await {
        return needs(
            "the remote is connected, but this batch sends key reports macOS drops; installing the logging profile is what lets them through",
            vec![AccessStep {
                label: "Install the key compatibility profile, then press “Check again”.".to_string(),
                command: None,
                file: Some(AccessFile {
                    href: PROFILE_HREF.to_string(),
                    name: "g9n9n-remote-bluetooth-logging.mobileconfig".to_string(),
                    hint: PROFILE_HINT.to_string(),
                }),
            }],
        );
    }
    ready()
}
