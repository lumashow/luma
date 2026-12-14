//! Finding bridges on the network: each announces itself over mDNS as
//! `_hue._tcp`, with its id in the announcement.

use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent};

const SERVICE: &str = "_hue._tcp.local.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    /// Its id, lowercase.
    pub id: String,
    pub name: String,
    pub address: String,
}

/// Every bridge that answers within `wait`. Blocks for that long. Empty
/// when the network cannot be asked: a bridge can still be paired by its
/// address.
pub(crate) fn bridges(wait: Duration) -> Vec<Found> {
    let Ok(daemon) = ServiceDaemon::new() else {
        return Vec::new();
    };
    let mut found: Vec<Found> = Vec::new();
    if let Ok(events) = daemon.browse(SERVICE) {
        let until = Instant::now() + wait;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            let Ok(event) = events.recv_timeout(left) else {
                break;
            };
            let ServiceEvent::ServiceResolved(service) = event else {
                continue;
            };
            let (Some(id), Some(address)) = (
                service.get_property_val_str("bridgeid"),
                service.get_addresses_v4().into_iter().min(),
            ) else {
                continue;
            };
            let id = id.to_ascii_lowercase();
            if found.iter().all(|bridge| bridge.id != id) {
                // "Hue Bridge - B22009._hue._tcp.local." is the instance.
                let name = service
                    .get_fullname()
                    .strip_suffix(&format!(".{SERVICE}"))
                    .unwrap_or("Hue Bridge")
                    .to_owned();
                found.push(Found {
                    id,
                    name,
                    address: address.to_string(),
                });
            }
        }
    }
    let _ = daemon.shutdown();
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}
