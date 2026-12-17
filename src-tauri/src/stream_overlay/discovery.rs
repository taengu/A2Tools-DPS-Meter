//! The companion app (AiDPS Companion, for iPhone, iPad and Android): how it
//! finds the meter on the network. The same on Windows, Linux and macOS.
//!
//! The app reads the same feed OBS does (`/overlay/events`), so it needs the
//! address, the port and the key; it keeps the key it was given.
//!
//! While the feed is on, the meter announces it on the local network as
//! a `_a2dps._tcp` service (mDNS / Bonjour, `Announcer`), so the app finds it
//! again when the PC's address changes, and lists meters it has not paired
//! with. The announcement never carries the key: only `id`, a short hash of
//! it, by which the app tells its own meter from others on the network.

use mdns_sd::{ServiceDaemon, ServiceInfo};
use sha2::Digest;

/// The service type the app browses for.
pub const SERVICE_TYPE: &str = "_a2dps._tcp.local.";

/// The name the meter is announced by: the same for every meter, with the
/// start of its key's id so two on one network can be told apart. Never the
/// computer's name, which often names its owner.
pub fn instance_name(id: &str) -> String {
    format!("A2Tools DPS Meter {}", id.get(..4).unwrap_or(id))
}

/// A short, public name for a key: the first 12 hex digits of its SHA-256.
/// The app computes the same from the key it keeps.
pub fn key_id(key: &str) -> String {
    let digest = sha2::Sha256::digest(key.as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// The meter announced on the network while the feed is on. Dropping it
/// withdraws the announcement.
pub struct Announcer {
    daemon: ServiceDaemon,
    fullname: String,
    port: u16,
    id: String,
}

impl Announcer {
    /// Announce the feed on `port` for the key `key`. `None`, with a line in
    /// the log, when the network does not allow it (the QR code still works).
    pub fn start(port: u16, key: &str) -> Option<Self> {
        let id = key_id(key);
        let daemon = match ServiceDaemon::new() {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("Companion app: mDNS unavailable ({e}); pairing by QR code still works");
                return None;
            }
        };
        // A host name of our own: the computer's own `.local` name belongs to
        // the system's responder (Bonjour, Avahi, Windows), and answering for
        // it too would make the two argue.
        let host = format!("a2dps-{id}.local.");
        let props = [("v", "1"), ("id", id.as_str()), ("ver", env!("CARGO_PKG_VERSION"))];
        let info = match ServiceInfo::new(SERVICE_TYPE, &instance_name(&id), &host, "", port, &props[..]) {
            Ok(info) => info.enable_addr_auto(),
            Err(e) => {
                tracing::warn!("Companion app: could not describe the service: {e}");
                let _ = daemon.shutdown();
                return None;
            }
        };
        let fullname = info.get_fullname().to_string();
        if let Err(e) = daemon.register(info) {
            tracing::warn!("Companion app: could not announce the meter: {e}");
            let _ = daemon.shutdown();
            return None;
        }
        tracing::info!("Companion app: announced as {fullname} on port {port}");
        Some(Self { daemon, fullname, port, id })
    }

    /// Whether this announcement is for `port` and `key` (else it is redone).
    pub fn matches(&self, port: u16, key: &str) -> bool {
        self.port == port && self.id == key_id(key)
    }
}

impl Drop for Announcer {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_id_is_short_stable_and_not_the_key() {
        let key = "00112233445566778899aabbccddeeff";
        let id = key_id(key);
        assert_eq!(id.len(), 12);
        assert_eq!(id, key_id(key));
        assert!(!key.contains(&id));
    }

    #[test]
    fn the_announced_name_names_no_one() {
        let id = key_id("00112233445566778899aabbccddeeff");
        let name = instance_name(&id);
        assert!(name.starts_with("A2Tools DPS Meter ") && name.ends_with(&id[..4]), "{name}");
    }
}
