use byteorder::{BigEndian, ReadBytesExt, WriteBytesExt};
use std::io::{self, Cursor, Read};

pub fn write_utf16_be(buf: &mut Vec<u8>, s: &str) {
    let chars: Vec<u16> = s.encode_utf16().collect();
    let byte_len = (chars.len() * 2) as u32;
    buf.write_u32::<BigEndian>(byte_len).unwrap();
    for ch in &chars {
        buf.write_u16::<BigEndian>(*ch).unwrap();
    }
}

pub fn read_utf16_be(cursor: &mut Cursor<&[u8]>) -> io::Result<String> {
    let byte_len = cursor.read_u32::<BigEndian>()? as usize;
    if byte_len % 2 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "UTF-16 byte length is not even",
        ));
    }
    let char_count = byte_len / 2;
    let mut chars = Vec::with_capacity(char_count);
    for _ in 0..char_count {
        chars.push(cursor.read_u16::<BigEndian>()?);
    }
    String::from_utf16(&chars)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

pub fn write_marker(buf: &mut Vec<u8>, marker: &[u8]) {
    buf.extend_from_slice(marker);
}

pub fn read_marker(cursor: &mut Cursor<&[u8]>, expected: &[u8]) -> io::Result<()> {
    let mut got = vec![0u8; expected.len()];
    cursor.read_exact(&mut got)?;
    if got != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "expected marker {:?}, got {:?}",
                String::from_utf8_lossy(expected),
                String::from_utf8_lossy(&got)
            ),
        ));
    }
    Ok(())
}

/// Format: "airD" + token(16B) + UTF16(source) + UTF16(action) + UTF16(name) + UTF16(version) + u16(port)
pub fn build_discovery_message(
    token: &[u8; 16],
    source: &str,
    action: &str,
    name: &str,
    version: &str,
    port: u16,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(256);
    write_marker(&mut buf, crate::types::DISCOVERY_MARKER);
    buf.extend_from_slice(token);
    write_utf16_be(&mut buf, source);
    write_utf16_be(&mut buf, action);
    write_utf16_be(&mut buf, name);
    write_utf16_be(&mut buf, version);
    buf.write_u16::<BigEndian>(port).unwrap();
    buf
}

#[derive(Debug, Clone)]
pub struct DiscoveryMessage {
    pub token: [u8; 16],
    pub source: String,
    pub action: String,
    pub software_name: String,
    pub software_version: String,
    pub port: u16,
}

pub fn parse_discovery_message(data: &[u8]) -> io::Result<DiscoveryMessage> {
    let mut cursor = Cursor::new(data);
    read_marker(&mut cursor, crate::types::DISCOVERY_MARKER)?;

    let mut token = [0u8; 16];
    cursor.read_exact(&mut token)?;

    let source = read_utf16_be(&mut cursor)?;
    let action = read_utf16_be(&mut cursor)?;
    let software_name = read_utf16_be(&mut cursor)?;
    let software_version = read_utf16_be(&mut cursor)?;
    let port = cursor.read_u16::<BigEndian>()?;

    Ok(DiscoveryMessage {
        token,
        source,
        action,
        software_name,
        software_version,
        port,
    })
}

/// Format: u32(MessageId::ServicesRequest) + token(16B)
pub fn build_services_request(token: &[u8; 16]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(20);
    buf.write_u32::<BigEndian>(crate::types::MessageId::ServicesRequest as u32)
        .unwrap();
    buf.extend_from_slice(token);
    buf
}

/// Format: u32(MessageId::ServicesAnnouncement) + token(16B) + UTF16(service_name) + u16(port)
pub fn build_service_announcement(token: &[u8; 16], service_name: &str, port: u16) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64);
    buf.write_u32::<BigEndian>(crate::types::MessageId::ServicesAnnouncement as u32)
        .unwrap();
    buf.extend_from_slice(token);
    write_utf16_be(&mut buf, service_name);
    buf.write_u16::<BigEndian>(port).unwrap();
    buf
}

pub fn parse_device_message(data: &[u8]) -> io::Result<(u32, [u8; 16], Vec<u8>)> {
    let mut cursor = Cursor::new(data);
    let msg_id = cursor.read_u32::<BigEndian>()?;
    let mut token = [0u8; 16];
    cursor.read_exact(&mut token)?;
    let mut payload = Vec::new();
    cursor.read_to_end(&mut payload)?;
    Ok((msg_id, token, payload))
}

/// Parse a service announcement payload (after message_id and token have been read).
pub fn parse_service_announcement_payload(payload: &[u8]) -> io::Result<(String, u16)> {
    let mut cursor = Cursor::new(payload);
    let service_name = read_utf16_be(&mut cursor)?;
    let port = cursor.read_u16::<BigEndian>()?;
    Ok((service_name, port))
}

/// Wire format (this function writes the length prefix):
/// "smaa" + u32(0x7d2) + UTF16(path) + u32(0)
pub fn build_statemap_subscribe(path: &str) -> Vec<u8> {
    let mut inner = Vec::with_capacity(64);
    write_marker(&mut inner, crate::types::STATEMAP_MARKER);
    inner
        .write_u32::<BigEndian>(crate::types::STATEMAP_TYPE_INTERVAL)
        .unwrap();
    write_utf16_be(&mut inner, path);
    inner.write_u32::<BigEndian>(0).unwrap(); // update interval

    let mut buf = Vec::with_capacity(4 + inner.len());
    buf.write_u32::<BigEndian>(inner.len() as u32).unwrap();
    buf.extend_from_slice(&inner);
    buf
}

#[derive(Debug, Clone)]
pub enum StateMapValue {
    Json {
        name: String,
        value: serde_json::Value,
    },
    Interval {
        name: String,
        interval: i32,
    },
}

/// Parse a StateMap response payload (after length prefix has been stripped).
pub fn parse_statemap_message(data: &[u8]) -> io::Result<StateMapValue> {
    let mut cursor = Cursor::new(data);
    read_marker(&mut cursor, crate::types::STATEMAP_MARKER)?;
    let msg_type = cursor.read_u32::<BigEndian>()?;

    match msg_type {
        crate::types::STATEMAP_TYPE_JSON => {
            let name = read_utf16_be(&mut cursor)?;
            let json_str = read_utf16_be(&mut cursor)?;
            let value: serde_json::Value = serde_json::from_str(&json_str).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("bad JSON: {e}"))
            })?;
            Ok(StateMapValue::Json { name, value })
        }
        crate::types::STATEMAP_TYPE_INTERVAL => {
            let name = read_utf16_be(&mut cursor)?;
            let interval = cursor.read_i32::<BigEndian>()?;
            Ok(StateMapValue::Interval { name, interval })
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown StateMap type: 0x{other:08x}"),
        )),
    }
}

#[derive(Debug, Clone, Default)]
pub struct DeckBeatInfo {
    pub beat: f64,
    pub total_beats: f64,
    pub bpm: f64,
    pub samples: f64,
}

/// Parse a BeatInfo message payload (after length prefix has been stripped).
///
/// Format: u32(id) + u64(clock) + u32(deck_count) + [f64 beat + f64 totalBeats + f64 bpm] * deck_count + [f64 samples] * deck_count
pub fn parse_beat_info_message(data: &[u8]) -> io::Result<(u32, u64, Vec<DeckBeatInfo>)> {
    let mut cursor = Cursor::new(data);
    let id = cursor.read_u32::<BigEndian>()?;
    let clock = cursor.read_u64::<BigEndian>()?;
    let deck_count = cursor.read_u32::<BigEndian>()? as usize;

    let mut decks = Vec::with_capacity(deck_count);
    for _ in 0..deck_count {
        let beat = cursor.read_f64::<BigEndian>()?;
        let total_beats = cursor.read_f64::<BigEndian>()?;
        let bpm = cursor.read_f64::<BigEndian>()?;
        decks.push(DeckBeatInfo {
            beat,
            total_beats,
            bpm,
            samples: 0.0,
        });
    }
    // Read samples for each deck (may not be present if data is truncated)
    for deck in decks.iter_mut() {
        match cursor.read_f64::<BigEndian>() {
            Ok(s) => deck.samples = s,
            Err(_) => break,
        }
    }

    Ok((id, clock, decks))
}

pub fn build_beat_info_subscribe() -> Vec<u8> {
    vec![0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRequest<'a> {
    Stat(&'a str),
    Open(&'a str),
    /// Chunks `first..=last` of an open transfer. The device picks the chunk
    /// size.
    Read {
        transfer: u32,
        first: u64,
        last: u64,
    },
    Finish,
}

/// Format: "fltx" + u32(request id) + u32(op) + op body. The request id is
/// always 0: firmware 5.3 answers a read with any other id with an empty
/// refusal.
pub fn build_file_request(request: FileRequest<'_>) -> Vec<u8> {
    let mut body = Vec::with_capacity(64);
    let op: u32 = match request {
        FileRequest::Stat(path) => {
            write_utf16_be(&mut body, path);
            0x7d1
        }
        FileRequest::Open(path) => {
            write_utf16_be(&mut body, path);
            body.write_u32::<BigEndian>(0).unwrap();
            0x7d4
        }
        FileRequest::Read {
            transfer,
            first,
            last,
        } => {
            body.write_u32::<BigEndian>(0).unwrap();
            body.write_u32::<BigEndian>(transfer).unwrap();
            body.write_u64::<BigEndian>(first).unwrap();
            body.write_u64::<BigEndian>(last).unwrap();
            0x7d5
        }
        FileRequest::Finish => 0x7d6,
    };
    let mut frame = Vec::with_capacity(16 + body.len());
    frame
        .write_u32::<BigEndian>(12 + body.len() as u32)
        .unwrap();
    write_marker(&mut frame, crate::types::FILE_TRANSFER_MARKER);
    frame.write_u32::<BigEndian>(0).unwrap();
    frame.write_u32::<BigEndian>(op).unwrap();
    frame.extend_from_slice(&body);
    frame
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileStat {
    pub exists: bool,
    pub size: u64,
    /// When the file last changed, as the device's Julian day and
    /// milliseconds into it. Comparable, for telling whether a file changed.
    pub modified: (u64, u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileReply {
    Stat(FileStat),
    Opened { size: u64, transfer: u32 },
    Chunk { offset: u64, data: Vec<u8> },
    Refused,
}

/// Parse a FileTransfer frame (after its length prefix). `None` is a frame
/// that answers nothing we ask: the device's own requests, which carry a
/// nonzero id, and its status messages.
pub fn parse_file_reply(frame: &[u8]) -> io::Result<Option<FileReply>> {
    let mut cursor = Cursor::new(frame);
    read_marker(&mut cursor, crate::types::FILE_TRANSFER_MARKER)?;
    let request = cursor.read_u32::<BigEndian>()?;
    let op = cursor.read_u32::<BigEndian>()?;
    if request != 0 {
        return Ok(None);
    }
    let body = &frame[12..];
    let reply = match op {
        0x1 => {
            if body.len() != 53 {
                return Err(invalid_file_reply("stat", body.len()));
            }
            let mut modified = Cursor::new(&body[19..31]);
            FileReply::Stat(FileStat {
                exists: body[0] != 0,
                modified: (
                    modified.read_u64::<BigEndian>()?,
                    modified.read_u32::<BigEndian>()?,
                ),
                size: Cursor::new(&body[45..]).read_u64::<BigEndian>()?,
            })
        }
        0x4 => {
            if body.len() != 12 {
                return Err(invalid_file_reply("open", body.len()));
            }
            let mut fields = Cursor::new(body);
            FileReply::Opened {
                size: fields.read_u64::<BigEndian>()?,
                transfer: fields.read_u32::<BigEndian>()?,
            }
        }
        0x5 => {
            if body.len() < 12 {
                return Err(invalid_file_reply("chunk", body.len()));
            }
            let mut fields = Cursor::new(body);
            let offset = fields.read_u64::<BigEndian>()?;
            let size = fields.read_u32::<BigEndian>()? as usize;
            if size != body.len() - 12 {
                return Err(invalid_file_reply("chunk", body.len()));
            }
            FileReply::Chunk {
                offset,
                data: body[12..].to_vec(),
            }
        }
        0x9 => FileReply::Refused,
        _ => return Ok(None),
    };
    Ok(Some(reply))
}

fn invalid_file_reply(kind: &str, len: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("malformed FileTransfer {kind} reply of {len} bytes"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_round_trip() {
        let mut buf = Vec::new();
        write_utf16_be(&mut buf, "Hello");
        let mut cursor = Cursor::new(buf.as_slice());
        let result = read_utf16_be(&mut cursor).unwrap();
        assert_eq!(result, "Hello");
    }

    #[test]
    fn utf16_empty_string() {
        let mut buf = Vec::new();
        write_utf16_be(&mut buf, "");
        let mut cursor = Cursor::new(buf.as_slice());
        let result = read_utf16_be(&mut cursor).unwrap();
        assert_eq!(result, "");
    }

    #[test]
    fn utf16_unicode() {
        let mut buf = Vec::new();
        write_utf16_be(&mut buf, "DJ ♫ ☆");
        let mut cursor = Cursor::new(buf.as_slice());
        let result = read_utf16_be(&mut cursor).unwrap();
        assert_eq!(result, "DJ ♫ ☆");
    }

    #[test]
    fn discovery_message_round_trip() {
        let token = [1u8; 16];
        let msg = build_discovery_message(&token, "luma", "DISCOVERER_HOWDY_", "Luma", "0.1.0", 0);
        let parsed = parse_discovery_message(&msg).unwrap();
        assert_eq!(parsed.token, token);
        assert_eq!(parsed.source, "luma");
        assert_eq!(parsed.action, "DISCOVERER_HOWDY_");
        assert_eq!(parsed.software_name, "Luma");
        assert_eq!(parsed.software_version, "0.1.0");
        assert_eq!(parsed.port, 0);
    }

    #[test]
    fn statemap_subscribe_format() {
        let msg = build_statemap_subscribe("/Engine/Deck1/Play");
        let mut cursor = Cursor::new(msg.as_slice());
        let len = cursor.read_u32::<BigEndian>().unwrap() as usize;
        assert_eq!(len, msg.len() - 4);
    }

    #[test]
    fn statemap_json_parse() {
        let mut data = Vec::new();
        write_marker(&mut data, crate::types::STATEMAP_MARKER);
        data.write_u32::<BigEndian>(crate::types::STATEMAP_TYPE_JSON)
            .unwrap();
        write_utf16_be(&mut data, "/Engine/Deck1/Play");
        write_utf16_be(&mut data, r#"{"state":true}"#);

        let result = parse_statemap_message(&data).unwrap();
        match result {
            StateMapValue::Json { name, value } => {
                assert_eq!(name, "/Engine/Deck1/Play");
                assert_eq!(value["state"], true);
            }
            _ => panic!("expected JSON variant"),
        }
    }

    #[test]
    fn statemap_interval_parse() {
        let mut data = Vec::new();
        write_marker(&mut data, crate::types::STATEMAP_MARKER);
        data.write_u32::<BigEndian>(crate::types::STATEMAP_TYPE_INTERVAL)
            .unwrap();
        write_utf16_be(&mut data, "/Engine/Deck1/CurrentBPM");
        data.write_i32::<BigEndian>(128).unwrap();

        let result = parse_statemap_message(&data).unwrap();
        match result {
            StateMapValue::Interval { name, interval } => {
                assert_eq!(name, "/Engine/Deck1/CurrentBPM");
                assert_eq!(interval, 128);
            }
            _ => panic!("expected Interval variant"),
        }
    }

    #[test]
    fn beat_info_parse() {
        let mut data = Vec::new();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_u64::<BigEndian>(123456789).unwrap();
        data.write_u32::<BigEndian>(2).unwrap();
        data.write_f64::<BigEndian>(1.5).unwrap();
        data.write_f64::<BigEndian>(256.0).unwrap();
        data.write_f64::<BigEndian>(128.0).unwrap();
        data.write_f64::<BigEndian>(3.0).unwrap();
        data.write_f64::<BigEndian>(512.0).unwrap();
        data.write_f64::<BigEndian>(140.0).unwrap();
        data.write_f64::<BigEndian>(44100.0).unwrap();
        data.write_f64::<BigEndian>(88200.0).unwrap();

        let (id, clock, decks) = parse_beat_info_message(&data).unwrap();
        assert_eq!(id, 1);
        assert_eq!(clock, 123456789);
        assert_eq!(decks.len(), 2);
        assert!((decks[0].beat - 1.5).abs() < f64::EPSILON);
        assert!((decks[0].bpm - 128.0).abs() < f64::EPSILON);
        assert!((decks[0].samples - 44100.0).abs() < f64::EPSILON);
        assert!((decks[1].beat - 3.0).abs() < f64::EPSILON);
        assert!((decks[1].bpm - 140.0).abs() < f64::EPSILON);
        assert!((decks[1].samples - 88200.0).abs() < f64::EPSILON);
    }

    // --- UTF-16 byte-level verification (mirrors ReadContext/WriteContext tests) ---

    #[test]
    fn utf16_hi_exact_bytes() {
        let mut buf = Vec::new();
        write_utf16_be(&mut buf, "Hi");
        assert_eq!(buf.len(), 8);
        assert_eq!(buf[0..4], [0, 0, 0, 4]);
        assert_eq!(buf[4..6], [0, 72]);
        assert_eq!(buf[6..8], [0, 105]);
    }

    #[test]
    fn utf16_empty_exact_bytes() {
        let mut buf = Vec::new();
        write_utf16_be(&mut buf, "");
        assert_eq!(buf.len(), 4);
        assert_eq!(buf[3], 0);
    }

    #[test]
    fn utf16_write_returns_correct_size() {
        let mut buf = Vec::new();
        write_utf16_be(&mut buf, "Test");
        assert_eq!(buf.len(), 12);
    }

    #[test]
    fn utf16_read_known_bytes() {
        let data: &[u8] = &[0, 0, 0, 4, 0, 72, 0, 105];
        let mut cursor = Cursor::new(data);
        let result = read_utf16_be(&mut cursor).unwrap();
        assert_eq!(result, "Hi");
    }

    // --- Discovery message tests (mirrors announce.test.ts) ---

    #[test]
    fn discovery_login_message() {
        let token = [0x42u8; 16];
        let msg = build_discovery_message(
            &token,
            "TestSource",
            "DISCOVERER_HOWDY_",
            "TestApp",
            "1.0.0",
            0,
        );
        let parsed = parse_discovery_message(&msg).unwrap();
        assert_eq!(parsed.action, "DISCOVERER_HOWDY_");
        assert_eq!(parsed.software_name, "TestApp");
        assert_eq!(parsed.software_version, "1.0.0");
        assert_eq!(parsed.source, "TestSource");
        assert_eq!(parsed.token, [0x42u8; 16]);
        assert_eq!(parsed.port, 0);
    }

    #[test]
    fn discovery_logout_message() {
        let token = [0u8; 16];
        let msg = build_discovery_message(
            &token,
            "NowPlaying",
            "DISCOVERER_EXIT_",
            "StageLinq",
            "2.0.0",
            0,
        );
        let parsed = parse_discovery_message(&msg).unwrap();
        assert_eq!(parsed.action, "DISCOVERER_EXIT_");
    }

    #[test]
    fn discovery_preserves_token() {
        let token: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let msg = build_discovery_message(&token, "Source", "TEST_ACTION", "Test", "1.0", 0);
        let parsed = parse_discovery_message(&msg).unwrap();
        assert_eq!(parsed.token[0], 1);
        assert_eq!(parsed.token[15], 16);
    }

    #[test]
    fn discovery_with_port() {
        let token = [0u8; 16];
        let msg = build_discovery_message(&token, "src", "LOGIN", "App", "1.0", 12345);
        let parsed = parse_discovery_message(&msg).unwrap();
        assert_eq!(parsed.port, 12345);
    }

    #[test]
    fn discovery_starts_with_aird_marker() {
        let token = [0u8; 16];
        let msg = build_discovery_message(&token, "s", "a", "n", "v", 0);
        assert_eq!(&msg[0..4], b"airD");
    }

    // --- BeatInfo additional tests (mirrors BeatInfo.test.ts) ---

    #[test]
    fn beat_info_single_deck() {
        let mut data = Vec::new();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_u64::<BigEndian>(0).unwrap();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_f64::<BigEndian>(1.0).unwrap();
        data.write_f64::<BigEndian>(100.0).unwrap();
        data.write_f64::<BigEndian>(120.0).unwrap();
        data.write_f64::<BigEndian>(0.0).unwrap();

        let (_, _, decks) = parse_beat_info_message(&data).unwrap();
        assert_eq!(decks.len(), 1);
        assert!((decks[0].bpm - 120.0).abs() < f64::EPSILON);
    }

    #[test]
    fn beat_info_four_decks() {
        let mut data = Vec::new();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_u64::<BigEndian>(0).unwrap();
        data.write_u32::<BigEndian>(4).unwrap();
        for i in 0..4u32 {
            data.write_f64::<BigEndian>((i + 1) as f64).unwrap();
            data.write_f64::<BigEndian>(((i + 1) * 100) as f64).unwrap();
            data.write_f64::<BigEndian>((120 + i * 5) as f64).unwrap();
        }
        for _ in 0..4 {
            data.write_f64::<BigEndian>(0.0).unwrap();
        }

        let (_, _, decks) = parse_beat_info_message(&data).unwrap();
        assert_eq!(decks.len(), 4);
        for i in 0..4 {
            assert!((decks[i].beat - (i + 1) as f64).abs() < f64::EPSILON);
            assert!((decks[i].total_beats - ((i + 1) * 100) as f64).abs() < f64::EPSILON);
            assert!((decks[i].bpm - (120 + i * 5) as f64).abs() < f64::EPSILON);
        }
    }

    #[test]
    fn beat_info_zero_values() {
        let mut data = Vec::new();
        data.write_u32::<BigEndian>(0).unwrap();
        data.write_u64::<BigEndian>(0).unwrap();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_f64::<BigEndian>(0.0).unwrap();
        data.write_f64::<BigEndian>(0.0).unwrap();
        data.write_f64::<BigEndian>(0.0).unwrap();
        data.write_f64::<BigEndian>(0.0).unwrap();

        let (_, _, decks) = parse_beat_info_message(&data).unwrap();
        assert!((decks[0].beat).abs() < f64::EPSILON);
        assert!((decks[0].total_beats).abs() < f64::EPSILON);
        assert!((decks[0].bpm).abs() < f64::EPSILON);
    }

    #[test]
    fn beat_info_high_bpm() {
        let mut data = Vec::new();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_u64::<BigEndian>(0).unwrap();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_f64::<BigEndian>(1.0).unwrap();
        data.write_f64::<BigEndian>(100.0).unwrap();
        data.write_f64::<BigEndian>(200.0).unwrap();
        data.write_f64::<BigEndian>(0.0).unwrap();

        let (_, _, decks) = parse_beat_info_message(&data).unwrap();
        assert!((decks[0].bpm - 200.0).abs() < f64::EPSILON);
    }

    #[test]
    fn beat_info_large_clock() {
        let mut data = Vec::new();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_u64::<BigEndian>(9_876_543_210_123_456_789)
            .unwrap();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_f64::<BigEndian>(1.0).unwrap();
        data.write_f64::<BigEndian>(100.0).unwrap();
        data.write_f64::<BigEndian>(128.0).unwrap();
        data.write_f64::<BigEndian>(0.0).unwrap();

        let (_, clock, _) = parse_beat_info_message(&data).unwrap();
        assert_eq!(clock, 9_876_543_210_123_456_789);
    }

    #[test]
    fn beat_info_fractional_beats() {
        let mut data = Vec::new();
        data.write_u32::<BigEndian>(1).unwrap();
        data.write_u64::<BigEndian>(12345).unwrap();
        data.write_u32::<BigEndian>(2).unwrap();
        data.write_f64::<BigEndian>(1.5).unwrap();
        data.write_f64::<BigEndian>(256.0).unwrap();
        data.write_f64::<BigEndian>(128.0).unwrap();
        data.write_f64::<BigEndian>(3.25).unwrap();
        data.write_f64::<BigEndian>(512.0).unwrap();
        data.write_f64::<BigEndian>(140.0).unwrap();
        data.write_f64::<BigEndian>(44100.0).unwrap();
        data.write_f64::<BigEndian>(88200.0).unwrap();

        let (_, _, decks) = parse_beat_info_message(&data).unwrap();
        assert!((decks[0].beat - 1.5).abs() < f64::EPSILON);
        assert!((decks[1].beat - 3.25).abs() < f64::EPSILON);
        assert!((decks[0].samples - 44100.0).abs() < f64::EPSILON);
        assert!((decks[1].samples - 88200.0).abs() < f64::EPSILON);
    }

    #[test]
    fn marker_write_and_verify() {
        let mut buf = Vec::new();
        write_marker(&mut buf, b"airD");
        assert_eq!(&buf, &[0x61, 0x69, 0x72, 0x44]);
    }

    #[test]
    fn marker_read_valid() {
        let data: &[u8] = b"smaa";
        let mut cursor = Cursor::new(data);
        assert!(read_marker(&mut cursor, b"smaa").is_ok());
    }

    #[test]
    fn marker_read_invalid() {
        let data: &[u8] = b"xxxx";
        let mut cursor = Cursor::new(data);
        assert!(read_marker(&mut cursor, b"smaa").is_err());
    }

    #[test]
    fn service_announcement_round_trip() {
        let token = [0xABu8; 16];
        let msg = build_service_announcement(&token, "StateMap", 9000);
        let (msg_id, parsed_token, payload) = parse_device_message(&msg).unwrap();
        assert_eq!(msg_id, 0);
        assert_eq!(parsed_token, token);
        let (name, port) = parse_service_announcement_payload(&payload).unwrap();
        assert_eq!(name, "StateMap");
        assert_eq!(port, 9000);
    }

    #[test]
    fn services_request_format() {
        let token = [0xFFu8; 16];
        let msg = build_services_request(&token);
        assert_eq!(msg.len(), 20);
        assert_eq!(msg[0..4], [0, 0, 0, 2]);
        assert_eq!(&msg[4..20], &token);
    }

    #[test]
    fn statemap_json_string_value() {
        let mut data = Vec::new();
        write_marker(&mut data, crate::types::STATEMAP_MARKER);
        data.write_u32::<BigEndian>(crate::types::STATEMAP_TYPE_JSON)
            .unwrap();
        write_utf16_be(&mut data, "/Engine/Deck1/Track/SongName");
        write_utf16_be(&mut data, r#"{"string":"My Song"}"#);

        let result = parse_statemap_message(&data).unwrap();
        match result {
            StateMapValue::Json { name, value } => {
                assert_eq!(name, "/Engine/Deck1/Track/SongName");
                assert_eq!(value["string"], "My Song");
            }
            _ => panic!("expected JSON variant"),
        }
    }

    #[test]
    fn statemap_json_numeric_value() {
        let mut data = Vec::new();
        write_marker(&mut data, crate::types::STATEMAP_MARKER);
        data.write_u32::<BigEndian>(crate::types::STATEMAP_TYPE_JSON)
            .unwrap();
        write_utf16_be(&mut data, "/Engine/Deck1/CurrentBPM");
        write_utf16_be(&mut data, r#"{"value":128.5}"#);

        let result = parse_statemap_message(&data).unwrap();
        match result {
            StateMapValue::Json { name, value } => {
                assert_eq!(name, "/Engine/Deck1/CurrentBPM");
                assert!((value["value"].as_f64().unwrap() - 128.5).abs() < f64::EPSILON);
            }
            _ => panic!("expected JSON variant"),
        }
    }

    #[test]
    fn statemap_unknown_type_errors() {
        let mut data = Vec::new();
        write_marker(&mut data, crate::types::STATEMAP_MARKER);
        data.write_u32::<BigEndian>(0xDEADBEEF).unwrap();
        assert!(parse_statemap_message(&data).is_err());
    }

    // --- Mixed round-trip (mirrors WriteContext roundtrip test) ---

    #[test]
    fn mixed_write_read_round_trip() {
        let mut buf = Vec::new();
        buf.write_u32::<BigEndian>(12345).unwrap();
        buf.write_u16::<BigEndian>(6789).unwrap();
        write_utf16_be(&mut buf, "Hello");
        buf.write_u64::<BigEndian>(9876543210).unwrap();

        let mut cursor = Cursor::new(buf.as_slice());
        assert_eq!(cursor.read_u32::<BigEndian>().unwrap(), 12345);
        assert_eq!(cursor.read_u16::<BigEndian>().unwrap(), 6789);
        assert_eq!(read_utf16_be(&mut cursor).unwrap(), "Hello");
        assert_eq!(cursor.read_u64::<BigEndian>().unwrap(), 9876543210);
    }

    // --- Endian-specific reads (mirrors ReadContext integer tests) ---

    #[test]
    fn read_u32_big_endian() {
        let data: &[u8] = &[0, 0, 1, 0];
        let mut cursor = Cursor::new(data);
        assert_eq!(cursor.read_u32::<BigEndian>().unwrap(), 256);
    }

    #[test]
    fn read_i32_positive() {
        let data: &[u8] = &[0, 0, 0, 127];
        let mut cursor = Cursor::new(data);
        assert_eq!(cursor.read_i32::<BigEndian>().unwrap(), 127);
    }

    #[test]
    fn read_i32_negative() {
        let data: &[u8] = &[0xff, 0xff, 0xff, 0xff];
        let mut cursor = Cursor::new(data);
        assert_eq!(cursor.read_i32::<BigEndian>().unwrap(), -1);
    }

    #[test]
    fn read_u16_big_endian() {
        let data: &[u8] = &[1, 0];
        let mut cursor = Cursor::new(data);
        assert_eq!(cursor.read_u16::<BigEndian>().unwrap(), 256);
    }

    #[test]
    fn read_u64_big_endian() {
        let data: &[u8] = &[0, 0, 0, 0, 0, 0, 1, 0];
        let mut cursor = Cursor::new(data);
        assert_eq!(cursor.read_u64::<BigEndian>().unwrap(), 256);
    }

    #[test]
    fn read_u64_large_value() {
        let data: &[u8] = &[0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00];
        let mut cursor = Cursor::new(data);
        assert_eq!(cursor.read_u64::<BigEndian>().unwrap(), 0x100000000);
    }

    #[test]
    fn read_f64_big_endian() {
        let data: &[u8] = &[0x3f, 0xf8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let mut cursor = Cursor::new(data);
        assert!((cursor.read_f64::<BigEndian>().unwrap() - 1.5).abs() < f64::EPSILON);
    }

    #[test]
    fn file_requests_carry_request_id_zero_and_their_length() {
        for request in [
            FileRequest::Stat("/DJ/a.mp3"),
            FileRequest::Open("/DJ/a.mp3"),
            FileRequest::Read {
                transfer: 7,
                first: 2,
                last: 3,
            },
            FileRequest::Finish,
        ] {
            let frame = build_file_request(request);
            let declared = u32::from_be_bytes(frame[0..4].try_into().unwrap()) as usize;
            assert_eq!(declared, frame.len() - 4);
            assert_eq!(&frame[4..8], b"fltx");
            assert_eq!(frame[8..12], [0, 0, 0, 0]);
        }
    }

    fn file_frame(request: u32, op: u32, body: &[u8]) -> Vec<u8> {
        let mut frame = b"fltx".to_vec();
        frame.extend_from_slice(&request.to_be_bytes());
        frame.extend_from_slice(&op.to_be_bytes());
        frame.extend_from_slice(body);
        frame
    }

    #[test]
    fn a_captured_stat_reads_size_and_change_time() {
        // A stat of a 6,489,682-byte MP3 from a Prime 4 on firmware 5.3.
        let body: Vec<u8> = (0..106)
            .step_by(2)
            .map(|at| {
                u8::from_str_radix(
                    &"0100000076550000000000258e8403df5f18000000000000258e0d022ecac8000000000000258eb603589910000000000000630652"
                        [at..at + 2],
                    16,
                )
                .unwrap()
            })
            .collect();
        let reply = parse_file_reply(&file_frame(0, 1, &body)).unwrap();
        assert_eq!(
            reply,
            Some(FileReply::Stat(FileStat {
                exists: true,
                size: 6_489_682,
                modified: (0x258e0d, 0x022ecac8),
            }))
        );
    }

    #[test]
    fn a_chunk_must_hold_what_it_declares() {
        let mut body = 4096u64.to_be_bytes().to_vec();
        body.extend_from_slice(&3u32.to_be_bytes());
        body.extend_from_slice(&[1, 2, 3]);
        assert_eq!(
            parse_file_reply(&file_frame(0, 5, &body)).unwrap(),
            Some(FileReply::Chunk {
                offset: 4096,
                data: vec![1, 2, 3]
            })
        );
        body.pop();
        assert!(parse_file_reply(&file_frame(0, 5, &body)).is_err());
    }

    #[test]
    fn the_devices_own_requests_are_not_replies() {
        assert_eq!(
            parse_file_reply(&file_frame(3, 0x7d2, &[0; 4])).unwrap(),
            None
        );
    }

    #[test]
    fn beat_info_subscribe_format() {
        let msg = build_beat_info_subscribe();
        assert_eq!(msg, vec![0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00]);
    }
}
