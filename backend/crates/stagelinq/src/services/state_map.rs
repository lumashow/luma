use std::net::Ipv4Addr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::device::connect_to_service;
use crate::protocol::*;
use crate::types::*;

#[derive(Debug, Clone)]
pub struct StateChange {
    pub path: String,
    pub value: serde_json::Value,
}

/// subscription: it says nothing about the value.
fn state_change(message: StateMapValue) -> Option<StateChange> {
    match message {
        StateMapValue::Json { name, value } => Some(StateChange { path: name, value }),
        StateMapValue::Interval { .. } => None,
    }
}

pub async fn run_state_map(
    address: Ipv4Addr,
    port: u16,
    our_token: &[u8; 16],
    paths: &[String],
) -> std::io::Result<(mpsc::Sender<()>, mpsc::Receiver<StateChange>)> {
    let mut stream = connect_to_service(address, port, our_token, SERVICE_STATE_MAP).await?;

    eprintln!(
        "[stagelinq::state_map] subscribing to {} paths",
        paths.len()
    );
    for path in paths {
        let msg = build_statemap_subscribe(path);
        stream.write_all(&msg).await?;
    }
    eprintln!("[stagelinq::state_map] all subscriptions sent, listening for updates");

    let (tx, rx) = mpsc::channel::<StateChange>(256);
    let (stop_tx, mut stop_rx) = mpsc::channel::<()>(1);

    tokio::spawn(async move {
        let mut buf = Vec::with_capacity(8192);
        let mut temp = [0u8; 4096];

        loop {
            tokio::select! {
                _ = stop_rx.recv() => break,
                result = stream.read(&mut temp) => {
                    match result {
                        Ok(0) => {
                            eprintln!("[stagelinq::state_map] connection closed (read 0)");
                            break;
                        }
                        Ok(n) => {
                            buf.extend_from_slice(&temp[..n]);
                            while buf.len() >= 4 {
                                let msg_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                                if msg_len == 0 || buf.len() < 4 + msg_len {
                                    break;
                                }
                                let payload = buf[4..4 + msg_len].to_vec();
                                buf.drain(..4 + msg_len);

                                match parse_statemap_message(&payload) {
                                    Err(e) => {
                                        eprintln!("[stagelinq::state_map] parse error: {e} (payload len={})", payload.len());
                                    }
                                    Ok(value) => {
                                        let Some(change) = state_change(value) else {
                                            continue;
                                        };
                                        if tx.send(change).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        }
    });

    Ok((stop_tx, rx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subscription_reply_is_not_a_value() {
        let reply = StateMapValue::Interval {
            name: "/Engine/Deck1/Track/TrackNetworkPath".into(),
            interval: -1,
        };
        assert!(state_change(reply).is_none());
    }

    #[test]
    fn a_value_is_reported() {
        let change = state_change(StateMapValue::Json {
            name: "/Engine/Deck1/Play".into(),
            value: serde_json::json!({"state": true}),
        })
        .unwrap();
        assert_eq!(change.path, "/Engine/Deck1/Play");
    }
}
