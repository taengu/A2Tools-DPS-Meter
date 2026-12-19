//! The companion app (AiDPS Companion, for iPhone, iPad and Android): how it
//! finds the meter and pairs with it. The same on Windows, Linux and macOS.
//!
//! The app reads the same feed OBS does (`/overlay/events`), so it needs the
//! address, the port and the key. Settings shows them as a QR code
//! (`pair_url`, `qr_svg`); scanned once, the app keeps the key.
//!
//! While the feed is on, the meter also announces it on the local network as
//! a `_a2dps._tcp` service (mDNS / Bonjour, `Announcer`), so the app finds it
//! again when the PC's address changes, and lists meters it has not paired
//! with. The announcement never carries the key: only `id`, a short hash of
//! it, by which the app tells its own meter from others on the network.

use std::net::Ipv4Addr;

use mdns_sd::{ServiceDaemon, ServiceInfo};
use sha2::Digest;

/// The service type the app browses for.
pub const SERVICE_TYPE: &str = "_a2dps._tcp.local.";
/// The pairing link's scheme: scanned with the Camera, it opens the app.
pub const PAIR_SCHEME: &str = "a2dps";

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

/// This computer's name as people know it ("Jane's MacBook Pro",
/// "GAMING-PC"), in the pairing link: the app names the meter it paired
/// with by it. Only in the QR code, never announced. Falls back to "AiDPS".
pub fn computer_name() -> String {
    let name = platform_computer_name().map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    let mut name = name.unwrap_or_else(|| "AiDPS".into());
    // A DNS label holds 63 bytes; cut on a character boundary.
    while name.len() > 63 {
        name.pop();
    }
    name
}

#[cfg(windows)]
fn platform_computer_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

#[cfg(target_os = "macos")]
fn platform_computer_name() -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/scutil").args(["--get", "ComputerName"]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "linux")]
fn platform_computer_name() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn platform_computer_name() -> Option<String> {
    None
}

/// The link the QR code holds: `a2dps://pair?h=<ip>[,<ip>…]&p=<port>&k=<key>&n=<name>`.
pub fn pair_url(ips: &[Ipv4Addr], port: u16, key: &str, name: &str) -> String {
    let hosts: Vec<String> = ips.iter().map(|ip| ip.to_string()).collect();
    format!(
        "{PAIR_SCHEME}://pair?h={}&p={port}&k={key}&n={}",
        hosts.join(","),
        urlencoding::encode(name)
    )
}

/// `text` as a QR code, an SVG drawing (dark modules on white, with the
/// standard quiet zone so phone cameras read it off a dark Settings page).
pub fn qr_svg(text: &str) -> Option<String> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    Some(
        code.render::<qrcode::render::svg::Color<'_>>()
            .min_dimensions(200, 200)
            .dark_color(qrcode::render::svg::Color("#000000"))
            .light_color(qrcode::render::svg::Color("#ffffff"))
            .quiet_zone(true)
            .build(),
    )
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

    #[test]
    fn the_pairing_link_carries_every_address_and_an_encoded_name() {
        let url = pair_url(&[Ipv4Addr::new(192, 168, 1, 5), Ipv4Addr::new(10, 0, 0, 2)], 18731, "abc", "My PC");
        assert_eq!(url, "a2dps://pair?h=192.168.1.5,10.0.0.2&p=18731&k=abc&n=My%20PC");
    }

    #[test]
    fn a_qr_code_is_an_svg() {
        let svg = qr_svg("a2dps://pair?h=192.168.1.5&p=18731&k=00112233445566778899aabbccddeeff&n=PC").unwrap();
        assert!(svg.contains("<svg") && svg.contains("#000000"));
    }
}
