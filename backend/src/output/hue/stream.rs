//! The entertainment stream: DTLS 1.2 to the bridge's UDP port 2100, keyed
//! by the pre-shared client key, carrying one `HueStream` message a frame.
//!
//! A message is every channel's colour at once:
//!
//! ```text
//! "HueStream"          9 bytes
//! 02 00                version 2.0
//! sequence             1 byte, counts up and wraps; the bridge ignores it
//! 00 00                reserved
//! 01                   colour space: CIE xy and brightness (00 is RGB)
//! 00                   reserved
//! area id              36 bytes, the entertainment configuration's id as text
//! then per channel:
//!   channel id         1 byte
//!   x, y, brightness   three 16-bit values, big-endian, 0 to 65535 for 0 to 1
//! ```
//!
//! The layout is the one a bridge parses (checked against a bridge and
//! against <https://github.com/chrivers/bifrost>, which emulates one).

use std::sync::Arc;
use std::time::Duration;

use webrtc_dtls::cipher_suite::CipherSuiteId;
use webrtc_dtls::config::Config;
use webrtc_dtls::conn::DTLSConn;
use webrtc_util::Conn;

/// Where a bridge takes the stream.
const PORT: u16 = 2100;
const HANDSHAKE: Duration = Duration::from_secs(6);

/// One channel's light: CIE xy and brightness, each 0 to 1.
pub(crate) type Xyb = [f64; 3];

pub(crate) fn packet(area: &str, sequence: u8, channels: &[(u8, Xyb)]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(16 + area.len() + channels.len() * 7);
    packet.extend(b"HueStream");
    packet.extend([0x02, 0x00, sequence, 0x00, 0x00, 0x01, 0x00]);
    packet.extend(area.as_bytes());
    for (channel, xyb) in channels {
        packet.push(*channel);
        for value in xyb {
            let value = if value.is_finite() {
                value.clamp(0., 1.)
            } else {
                0.
            };
            packet.extend(((value * 65535.).round() as u16).to_be_bytes());
        }
    }
    packet
}

/// Open the stream to the bridge at `address`, which must have been told to
/// start streaming to this application first. The identity is the
/// application's id and the key its client key, as hex.
pub(crate) async fn connect(
    address: &str,
    application_id: &str,
    client_key: &str,
) -> Result<DTLSConn, String> {
    // The DTLS crate builds a certificate verifier it never uses with a
    // pre-shared key, and building one needs a process-wide crypto
    // provider. Whoever installed one first keeps theirs.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let key = hex(client_key).ok_or("The bridge's key is not hex. Pair with it again.")?;
    let failed = |error: &dyn std::fmt::Display| {
        format!("The bridge at {address} did not open its stream: {error}")
    };
    let socket = tokio::net::UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| failed(&e))?;
    socket
        .connect((address, PORT))
        .await
        .map_err(|e| failed(&e))?;
    let config = Config {
        psk: Some(Arc::new(move |_| Ok(key.clone()))),
        psk_identity_hint: Some(application_id.as_bytes().to_vec()),
        cipher_suites: vec![CipherSuiteId::Tls_Psk_With_Aes_128_Gcm_Sha256],
        // There is no certificate: the key both sides hold is what proves
        // the bridge is the one that was paired.
        insecure_skip_verify: true,
        server_name: address.to_owned(),
        ..Default::default()
    };
    let socket: Arc<dyn Conn + Send + Sync> = Arc::new(socket);
    tokio::time::timeout(HANDSHAKE, DTLSConn::new(socket, config, true, None))
        .await
        .map_err(|_| failed(&"it did not answer"))?
        .map_err(|e| failed(&e))
}

fn hex(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message is laid out as the module says: a bridge reads the area
    /// and each channel's three values back out of it.
    #[test]
    fn a_message_carries_its_area_and_every_channel() {
        let area = "01010101-0202-0303-0404-050505050505";
        let sent = packet(area, 7, &[(0, [0.5, 1.0, 0.0]), (9, [2.0, f64::NAN, 0.25])]);
        assert_eq!(&sent[..9], b"HueStream");
        assert_eq!(sent[9], 2, "version");
        assert_eq!(sent[11], 7, "sequence");
        assert_eq!(sent[14], 1, "xy and brightness");
        assert_eq!(&sent[16..52], area.as_bytes());
        let channels: Vec<(u8, [u16; 3])> = sent[52..]
            .chunks_exact(7)
            .map(|c| {
                let value = |at: usize| u16::from_be_bytes([c[at], c[at + 1]]);
                (c[0], [value(1), value(3), value(5)])
            })
            .collect();
        // Out of range clamps, and a value that is no number is dark.
        assert_eq!(channels, [(0, [32768, 65535, 0]), (9, [65535, 0, 16384])]);
        assert_eq!(sent.len(), 52 + 2 * 7);
    }

    #[test]
    fn a_key_is_whole_bytes_of_hex() {
        assert_eq!(hex("00ff10"), Some(vec![0, 255, 16]));
        for bad in ["", "abc", "zz", "é0"] {
            assert_eq!(hex(bad), None, "{bad}");
        }
    }
}
