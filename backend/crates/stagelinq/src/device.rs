use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpSocket;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{timeout, Duration};

use crate::protocol::*;
use crate::types::*;

/// This ensures TCP connections go out on the correct interface instead of
/// macOS routing them through WiFi on multi-homed systems.
fn find_local_addr_for(target: Ipv4Addr) -> Option<Ipv4Addr> {
    let ifaces = if_addrs::get_if_addrs().ok()?;
    for iface in &ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let if_addrs::IfAddr::V4(v4) = &iface.addr {
            let ip_u32 = u32::from_be_bytes(v4.ip.octets());
            let mask_u32 = u32::from_be_bytes(v4.netmask.octets());
            let target_u32 = u32::from_be_bytes(target.octets());
            if (ip_u32 & mask_u32) == (target_u32 & mask_u32) {
                return Some(v4.ip);
            }
        }
    }
    None
}

async fn connect_tcp(address: Ipv4Addr, port: u16) -> std::io::Result<TcpStream> {
    let remote = SocketAddr::V4(SocketAddrV4::new(address, port));
    let socket = TcpSocket::new_v4()?;
    if let Some(local_ip) = find_local_addr_for(address) {
        socket.bind(SocketAddr::V4(SocketAddrV4::new(local_ip, 0)))?;
    }
    socket.connect(remote).await
}

pub struct DeviceLink {
    services: watch::Receiver<HashMap<String, u16>>,
    reader: JoinHandle<()>,
}

impl DeviceLink {
    pub fn services(&self) -> HashMap<String, u16> {
        self.services.borrow().clone()
    }

    pub fn watch_services(&self) -> watch::Receiver<HashMap<String, u16>> {
        self.services.clone()
    }
}

impl Drop for DeviceLink {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

#[derive(Debug, Default, PartialEq)]
struct MainMessages {
    services: Vec<(String, u16)>,
    /// The device asked for our services, which is our cue to ask for its.
    asked: bool,
}

/// Main connection messages are not length-prefixed. Format:
/// `u32(message_id) + 16B(token) + type-specific payload`.
fn drain_main_messages(buf: &mut Vec<u8>) -> MainMessages {
    let mut found = MainMessages::default();
    while buf.len() >= 20 {
        let msg_id = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        match MessageId::from_u32(msg_id) {
            Some(MessageId::ServicesAnnouncement) => {
                // 4(id) + 16(token) + utf16_string(4+N) + u16(port)
                if buf.len() < 24 {
                    break;
                }
                let str_byte_len =
                    u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]) as usize;
                let total = 20 + 4 + str_byte_len + 2;
                if buf.len() < total {
                    break;
                }
                if let Ok(service) = parse_service_announcement_payload(&buf[20..total]) {
                    found.services.push(service);
                }
                buf.drain(..total);
            }
            Some(MessageId::TimeStamp) => {
                let total = 44;
                if buf.len() < total {
                    break;
                }
                buf.drain(..total);
            }
            Some(MessageId::ServicesRequest) => {
                buf.drain(..20);
                found.asked = true;
            }
            None => {
                eprintln!(
                    "[stagelinq::device] unknown message id: {msg_id} (0x{msg_id:08x}), skipping byte"
                );
                buf.drain(..1);
            }
        }
    }
    found
}

/// The device keeps sending
/// timestamps here, so it has to be read for as long as it is open.
async fn read_main_connection(
    mut stream: TcpStream,
    our_token: [u8; 16],
    services: watch::Sender<HashMap<String, u16>>,
) {
    let mut buf = Vec::with_capacity(4096);
    let mut temp = [0u8; 4096];
    let mut requested = false;
    loop {
        match stream.read(&mut temp).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&temp[..n]),
        }
        let found = drain_main_messages(&mut buf);
        if !found.services.is_empty() {
            services.send_modify(|known| known.extend(found.services));
        }
        if found.asked && !requested {
            requested = true;
            if stream
                .write_all(&build_services_request(&our_token))
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

/// Retries up to 3 times if the device closes the connection or announces
/// nothing (the device may need time to register our UDP announcements).
pub async fn connect_and_discover_services(
    address: Ipv4Addr,
    port: u16,
    our_token: &[u8; 16],
) -> std::io::Result<DeviceLink> {
    let addr = format!("{address}:{port}");

    for attempt in 1..=3 {
        eprintln!("[stagelinq::device] TCP connect attempt {attempt}/3 to {addr}");

        let stream = match timeout(
            Duration::from_millis(CONNECT_TIMEOUT_MS),
            connect_tcp(address, port),
        )
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                eprintln!("[stagelinq::device] connect error: {e}");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            Err(_) => {
                eprintln!("[stagelinq::device] connect timed out");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };

        let (publish, mut services) = watch::channel(HashMap::new());
        let reader = tokio::spawn(read_main_connection(stream, *our_token, publish));
        let needed = |known: &HashMap<String, u16>| {
            known.contains_key(SERVICE_STATE_MAP) && known.contains_key(SERVICE_BEAT_INFO)
        };
        let _ = timeout(Duration::from_secs(10), services.wait_for(needed)).await;
        let link = DeviceLink { services, reader };

        let found = link.services();
        if !found.is_empty() {
            for (name, port) in &found {
                eprintln!("[stagelinq::device]   {name} => port {port}");
            }
            return Ok(link);
        }

        eprintln!("[stagelinq::device] 0 services on attempt {attempt}, retrying in 2s...");
        drop(link);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::ConnectionRefused,
        "failed to discover services after 3 attempts",
    ))
}

/// Includes a small delay before connecting (matching the node lib's behavior).
pub async fn connect_to_service(
    address: Ipv4Addr,
    port: u16,
    our_token: &[u8; 16],
    service_name: &str,
) -> std::io::Result<TcpStream> {
    eprintln!("[stagelinq::device] connecting to service {service_name} at {address}:{port} (waiting 500ms)");
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut stream = timeout(
        Duration::from_millis(CONNECT_TIMEOUT_MS),
        connect_tcp(address, port),
    )
    .await
    .map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::TimedOut, "service connection timed out")
    })??;

    eprintln!("[stagelinq::device] connected to {service_name}, sending announcement");
    let announcement = build_service_announcement(our_token, service_name, 0);
    stream.write_all(&announcement).await?;

    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announcement(name: &str, port: u16) -> Vec<u8> {
        build_service_announcement(&[9; 16], name, port)
    }

    #[test]
    fn every_announced_service_is_found_past_a_timestamp() {
        let mut stream = Vec::new();
        for (index, name) in [
            "StateMap",
            "BeatInfo",
            "Broadcast",
            "TimeSynchronization",
            "FileTransfer",
        ]
        .iter()
        .enumerate()
        {
            stream.extend(announcement(name, 40_000 + index as u16));
            let mut timestamp = 1u32.to_be_bytes().to_vec();
            timestamp.resize(44, 0);
            stream.extend(timestamp);
        }
        let found = drain_main_messages(&mut stream);
        assert_eq!(found.services.len(), 5);
        assert!(found
            .services
            .contains(&("FileTransfer".to_string(), 40_004)));
        assert!(stream.is_empty());
    }

    #[test]
    fn a_message_split_across_reads_waits_for_the_rest() {
        let whole = announcement("FileTransfer", 42_417);
        let (first, rest) = whole.split_at(whole.len() - 3);
        let mut buf = first.to_vec();
        assert_eq!(drain_main_messages(&mut buf), MainMessages::default());
        buf.extend_from_slice(rest);
        assert_eq!(
            drain_main_messages(&mut buf).services,
            vec![("FileTransfer".to_string(), 42_417)]
        );
    }

    #[test]
    fn the_devices_request_is_reported() {
        let mut buf = build_services_request(&[1; 16]);
        assert!(drain_main_messages(&mut buf).asked);
        assert!(buf.is_empty());
    }
}
