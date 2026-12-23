//! Is this network "Private" or "Public" for Windows? MixerLink's firewall rule only works
//! on private ones. Asks Windows' management service (WMI), changes nothing.

use crate::api::{HealthCheck, HealthId, HealthState};
use serde::Deserialize;
use wmi::{WMIConnection, WMIResult};

const NAMESPACE: &str = r"ROOT\StandardCimv2";
const HOW_TO: &str = "At home or in your studio, open Windows Settings > Network & internet, click your connection and choose Private network. Leave it on Public in cafes and hotels.";

/// One connection that is active now. Networks this PC only remembers are not listed.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename = "MSFT_NetConnectionProfile", rename_all = "PascalCase")]
struct Connection {
    /// 0 = public, 1 = private, 2 = domain of a company.
    network_category: u32,
}

/// Blocks for some milliseconds.
pub(crate) fn check() -> HealthCheck {
    let connections = read().unwrap_or_else(|error| {
        tracing::debug!(%error, "Windows did not tell the network type");
        Vec::new()
    });
    judge(&connections)
}

fn read() -> WMIResult<Vec<Connection>> {
    WMIConnection::with_namespace_path(NAMESPACE)?.query()
}

fn judge(connections: &[Connection]) -> HealthCheck {
    let public = connections.iter().any(|c| c.network_category == 0);
    let private = connections
        .iter()
        .any(|c| matches!(c.network_category, 1 | 2));
    let (state, detail) = match (private, public) {
        (true, false) => (HealthState::Ok, "Windows treats this network as private."),
        (false, true) => (
            HealthState::Warning,
            "Windows treats this network as public, so its firewall may keep others out of your room.",
        ),
        (true, true) => (
            HealthState::Warning,
            "This PC is in a private and a public network at once. Over the public one, the firewall may keep others out of your room.",
        ),
        (false, false) => (
            HealthState::Unknown,
            "Windows did not say whether this network is private or public. Perhaps this PC is not connected.",
        ),
    };
    HealthCheck {
        id: HealthId::NetworkProfile,
        state,
        title: "Network type".to_owned(),
        detail: detail.to_owned(),
        fix: (state != HealthState::Ok).then(|| HOW_TO.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mix_of_networks_has_an_answer() {
        let state = |categories: &[u32]| {
            let list: Vec<_> = categories
                .iter()
                .map(|&network_category| Connection { network_category })
                .collect();
            let check = judge(&list);
            assert_eq!(check.fix.is_none(), check.state == HealthState::Ok);
            check.state
        };
        assert_eq!(state(&[]), HealthState::Unknown);
        assert_eq!(state(&[7]), HealthState::Unknown);
        assert_eq!(state(&[0]), HealthState::Warning);
        assert_eq!(state(&[1]), HealthState::Ok);
        assert_eq!(state(&[2, 1]), HealthState::Ok);
        assert_eq!(state(&[1, 0]), HealthState::Warning);
    }

    /// Works on every PC, connected or not, because an empty answer is fine too.
    #[test]
    fn windows_understands_the_question() {
        read().unwrap();
    }
}
