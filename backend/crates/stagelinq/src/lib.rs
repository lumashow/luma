pub mod device;
pub mod discovery;
pub mod protocol;
pub mod services;
pub mod types;

use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

use crate::discovery::{run_discovery, DiscoveredDevice};
use crate::services::beat_info::BeatUpdate;
use crate::services::state_map::StateChange;
use crate::types::*;

pub use crate::protocol::FileStat;
pub use crate::services::file_transfer::{FileTransfer, NetworkPath};

/// How long a span of BeatInfo the playback rate is measured over. A single
/// report's sample count is too coarse to say the pitch.
const RATE_WINDOW_NANOS: u64 = 250_000_000;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum DeckEvent {
    DeviceDiscovered {
        address: String,
        name: String,
        version: String,
    },
    Connected {
        address: String,
    },
    StateChanged(DeckSnapshot),
    Disconnected {
        address: String,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct DeckSnapshot {
    pub decks: Vec<DeckState>,
    pub crossfader: f64,
    pub master_tempo: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeckState {
    pub id: u8,
    pub title: String,
    pub artist: String,
    pub bpm: f64,
    pub playing: bool,
    pub volume: f64,
    pub fader: f64,
    pub master: bool,
    pub song_loaded: bool,
    pub track_length: f64,
    pub sample_rate: f64,
    pub track_network_path: String,
    pub beat: f64,
    pub total_beats: f64,
    pub beat_bpm: f64,
    pub samples: f64,
    /// Track seconds played per second, measured from BeatInfo.
    pub rate: f64,
}

impl Default for DeckState {
    fn default() -> Self {
        Self {
            id: 0,
            title: String::new(),
            artist: String::new(),
            bpm: 0.0,
            playing: false,
            volume: 0.0,
            fader: 0.0,
            master: false,
            song_loaded: false,
            track_length: 0.0,
            sample_rate: 0.0,
            track_network_path: String::new(),
            beat: 0.0,
            total_beats: 0.0,
            beat_bpm: 0.0,
            samples: 0.0,
            rate: 1.0,
        }
    }
}

struct SharedState {
    decks: [DeckState; 4],
    /// Each deck's device clock and sample position where its current rate
    /// measurement began.
    rate_from: [Option<(u64, f64)>; 4],
    crossfader: f64,
    master_tempo: f64,
}

impl SharedState {
    fn new() -> Self {
        let mut decks = [
            DeckState::default(),
            DeckState::default(),
            DeckState::default(),
            DeckState::default(),
        ];
        for (i, deck) in decks.iter_mut().enumerate() {
            deck.id = (i + 1) as u8;
        }
        Self {
            decks,
            rate_from: [None; 4],
            crossfader: 0.0,
            master_tempo: 0.0,
        }
    }

    fn snapshot(&self) -> DeckSnapshot {
        DeckSnapshot {
            decks: self.decks.to_vec(),
            crossfader: self.crossfader,
            master_tempo: self.master_tempo,
        }
    }

    fn apply_state_change(&mut self, change: &StateChange) {
        let path = &change.path;

        if let Some(deck_idx) = parse_deck_index(path) {
            let deck = &mut self.decks[deck_idx];
            if path.ends_with("/Play") {
                deck.playing = extract_bool(&change.value);
            } else if path.ends_with("/CurrentBPM") {
                deck.bpm = extract_f64(&change.value);
            } else if path.ends_with("/ExternalMixerVolume") {
                deck.volume = extract_f64(&change.value);
            } else if path.ends_with("/Track/SongName") {
                deck.title = extract_string(&change.value);
            } else if path.ends_with("/Track/ArtistName") {
                deck.artist = extract_string(&change.value);
            } else if path.ends_with("/Track/SongLoaded") {
                deck.song_loaded = extract_bool(&change.value);
            } else if path.ends_with("/Track/TrackLength") {
                deck.track_length = extract_f64(&change.value);
            } else if path.ends_with("/Track/SampleRate") {
                deck.sample_rate = extract_f64(&change.value);
            } else if path.ends_with("/DeckIsMaster") {
                deck.master = extract_bool(&change.value);
            } else if path.ends_with("/Track/TrackNetworkPath") {
                deck.track_network_path = extract_string(&change.value);
            } else if path.ends_with("/Track/SoundSwitchGuid") || path.ends_with("/Track/TrackUri")
            {
                eprintln!("[stagelinq] {path} = {}", change.value);
            }
        } else if let Some(ch) = parse_fader_channel(path) {
            if ch < 4 {
                self.decks[ch].fader = extract_f64(&change.value);
            }
        } else if path == "/Mixer/CrossfaderPosition" {
            self.crossfader = extract_f64(&change.value);
        } else if path == "/Engine/Master/MasterTempo" {
            self.master_tempo = extract_f64(&change.value);
        }
    }

    fn apply_beat_update(&mut self, update: &BeatUpdate) {
        for (i, info) in update.decks.iter().enumerate() {
            if i < 4 {
                self.decks[i].beat = info.beat;
                self.decks[i].total_beats = info.total_beats;
                self.decks[i].beat_bpm = info.bpm;
                self.decks[i].samples = info.samples;
                self.measure_rate(i, update.clock);
            }
        }
    }

    /// A stop, a seek or a scratch reads outside what a pitch fader
    /// can do, and leaves the last rate in place.
    fn measure_rate(&mut self, index: usize, clock: u64) {
        let deck = &mut self.decks[index];
        let Some((from_clock, from_samples)) = self.rate_from[index] else {
            self.rate_from[index] = Some((clock, deck.samples));
            return;
        };
        let elapsed = clock.saturating_sub(from_clock);
        if clock < from_clock {
            self.rate_from[index] = Some((clock, deck.samples));
        }
        if elapsed < RATE_WINDOW_NANOS {
            return;
        }
        if deck.sample_rate > 0.0 {
            let played = (deck.samples - from_samples) / deck.sample_rate;
            let rate = played / (elapsed as f64 / 1e9);
            if rate > 0.1 && rate <= 2.0 {
                deck.rate = rate;
            }
        }
        self.rate_from[index] = Some((clock, deck.samples));
    }
}

fn parse_deck_index(path: &str) -> Option<usize> {
    let patterns = ["/Engine/Deck", "/Client/Deck"];
    for pat in &patterns {
        if let Some(rest) = path.strip_prefix(pat) {
            if let Some(ch) = rest.chars().next() {
                if let Some(n) = ch.to_digit(10) {
                    if n >= 1 && n <= 4 {
                        return Some((n - 1) as usize);
                    }
                }
            }
        }
    }
    None
}

fn parse_fader_channel(path: &str) -> Option<usize> {
    let prefix = "/Mixer/CH";
    let suffix = "faderPosition";
    if let Some(rest) = path.strip_prefix(prefix) {
        if let Some(num_str) = rest.strip_suffix(suffix) {
            if let Ok(n) = num_str.parse::<usize>() {
                if n >= 1 && n <= 4 {
                    return Some(n - 1);
                }
            }
        }
    }
    None
}

fn extract_f64(v: &serde_json::Value) -> f64 {
    v.get("value")
        .or_else(|| v.get("state"))
        .and_then(|v| v.as_f64())
        .or_else(|| v.as_f64())
        .unwrap_or(0.0)
}

fn extract_bool(v: &serde_json::Value) -> bool {
    v.get("state")
        .and_then(|v| v.as_bool())
        .or_else(|| v.as_bool())
        .unwrap_or(false)
}

fn extract_string(v: &serde_json::Value) -> String {
    v.get("string")
        .and_then(|v| v.as_str())
        .or_else(|| v.as_str())
        .unwrap_or("")
        .to_string()
}

pub struct StageLinqClient {
    stop_tx: mpsc::Sender<()>,
    files: DeckFiles,
}

/// The file service of each connected device, by device token.
#[derive(Clone, Default)]
pub struct DeckFiles {
    devices: Arc<std::sync::Mutex<HashMap<[u8; 16], FileTransfer>>>,
}

impl DeckFiles {
    pub fn on(&self, path: &NetworkPath) -> Option<FileTransfer> {
        self.lock().get(&path.device).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 16], FileTransfer>> {
        self.devices
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl StageLinqClient {
    pub async fn start(
        callback: impl Fn(DeckEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let our_token: [u8; 16] = SOUNDSWITCH_TOKEN;
        let (stop_tx, mut stop_rx) = mpsc::channel::<()>(1);
        let callback = Arc::new(callback);
        let files = DeckFiles::default();
        let device_files = files.clone();

        let (discovery_handle, mut discovery_rx) =
            run_discovery(our_token).await.map_err(|e| e.to_string())?;

        let cb = callback.clone();
        tokio::spawn(async move {
            let state = Arc::new(Mutex::new(SharedState::new()));
            let mut seen_devices = HashSet::new();
            // When handle_device exits (device disconnected), the task sends the
            // device key back here so it can reconnect if it re-announces.
            let (reconnect_tx, mut reconnect_rx) = mpsc::channel::<(std::net::Ipv4Addr, u16)>(16);
            let forget_tx = discovery_handle.forget.clone();

            loop {
                tokio::select! {
                    _ = stop_rx.recv() => {
                        discovery_handle.stop().await;
                        break;
                    }
                    key = reconnect_rx.recv() => {
                        // Device disconnected — clear it from both tracking sets so it
                        // can be re-discovered and reconnected when it comes back up.
                        if let Some(k) = key {
                            seen_devices.remove(&k);
                            let _ = forget_tx.send(k).await;
                        }
                    }
                    device = discovery_rx.recv() => {
                        match device {
                            Some(dev) => {
                                let key = (dev.address, dev.port);
                                if seen_devices.contains(&key) {
                                    continue;
                                }
                                seen_devices.insert(key);

                                let cb2 = cb.clone();
                                let state2 = state.clone();
                                let token = our_token;
                                let rtx = reconnect_tx.clone();
                                let files = device_files.clone();
                                tokio::spawn(async move {
                                    handle_device(dev, &token, cb2, state2, files).await;
                                    let _ = rtx.send(key).await;
                                });
                            }
                            None => break,
                        }
                    }
                }
            }
        });

        Ok(Self { stop_tx, files })
    }

    pub fn files(&self) -> DeckFiles {
        self.files.clone()
    }

    pub async fn stop(&self) {
        let _ = self.stop_tx.send(()).await;
    }
}

async fn handle_device(
    dev: DiscoveredDevice,
    our_token: &[u8; 16],
    callback: Arc<dyn Fn(DeckEvent) + Send + Sync>,
    state: Arc<Mutex<SharedState>>,
    files: DeckFiles,
) {
    let addr_str = dev.address.to_string();

    callback(DeckEvent::DeviceDiscovered {
        address: addr_str.clone(),
        name: dev.software_name.clone(),
        version: dev.software_version.clone(),
    });

    // Discover services (keep the link alive — dropping it disconnects the device)
    let link = match device::connect_and_discover_services(dev.address, dev.port, our_token).await {
        Ok(link) => link,
        Err(e) => {
            callback(DeckEvent::Error {
                message: format!("Failed to connect to {addr_str}: {e}"),
            });
            return;
        }
    };
    let services = link.services();
    files
        .lock()
        .insert(dev.token, file_service(&dev, *our_token, &link));

    eprintln!(
        "[stagelinq] connected to {addr_str}, discovered {} services",
        services.len()
    );
    callback(DeckEvent::Connected {
        address: addr_str.clone(),
    });

    let mut paths = Vec::new();
    for deck in 1..=4u8 {
        paths.extend(deck_state_paths(deck));
    }
    paths.extend(mixer_state_paths());

    // Stop handles must live for the duration of the event loop — dropping them
    // signals the service tasks to exit, which closes the channels.
    let mut _state_map_stop = None;
    let mut _beat_info_stop = None;

    let mut state_map_rx = if let Some(&port) = services.get(SERVICE_STATE_MAP) {
        eprintln!("[stagelinq] starting StateMap service on port {port}");
        match services::state_map::run_state_map(dev.address, port, our_token, &paths).await {
            Ok((stop, rx)) => {
                eprintln!("[stagelinq] StateMap service started");
                _state_map_stop = Some(stop);
                Some(rx)
            }
            Err(e) => {
                callback(DeckEvent::Error {
                    message: format!("StateMap connect failed: {e}"),
                });
                None
            }
        }
    } else {
        eprintln!("[stagelinq] WARNING: StateMap service not found in announced services");
        None
    };

    let mut beat_info_rx = if let Some(&port) = services.get(SERVICE_BEAT_INFO) {
        eprintln!("[stagelinq] starting BeatInfo service on port {port}");
        match services::beat_info::run_beat_info(dev.address, port, our_token).await {
            Ok((stop, rx)) => {
                eprintln!("[stagelinq] BeatInfo service started");
                _beat_info_stop = Some(stop);
                Some(rx)
            }
            Err(e) => {
                callback(DeckEvent::Error {
                    message: format!("BeatInfo connect failed: {e}"),
                });
                None
            }
        }
    } else {
        eprintln!("[stagelinq] WARNING: BeatInfo service not found in announced services");
        None
    };

    eprintln!(
        "[stagelinq] entering event loop (state_map={}, beat_info={})",
        state_map_rx.is_some(),
        beat_info_rx.is_some()
    );

    // The loop keeps handle_device alive (and thus the link alive) for the
    // entire duration of the connection.
    loop {
        tokio::select! {
            state_change = async {
                match state_map_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match state_change {
                    Some(change) => {
                        let snapshot = {
                            let mut s = state.lock().await;
                            s.apply_state_change(&change);
                            s.snapshot()
                        };
                        callback(DeckEvent::StateChanged(snapshot));
                    }
                    None => break,
                }
            }
            beat_update = async {
                match beat_info_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match beat_update {
                    Some(update) => {
                        let snapshot = {
                            let mut s = state.lock().await;
                            s.apply_beat_update(&update);
                            s.snapshot()
                        };
                        callback(DeckEvent::StateChanged(snapshot));
                    }
                    None => break,
                }
            }
        }
    }

    files.lock().remove(&dev.token);
    drop(link);
    callback(DeckEvent::Disconnected { address: addr_str });
}

/// `dev`'s file service, opened when first used: its port may be announced
/// after the services live follow waits for.
fn file_service(
    dev: &DiscoveredDevice,
    our_token: [u8; 16],
    link: &device::DeviceLink,
) -> FileTransfer {
    let address = dev.address;
    let services = link.watch_services();
    FileTransfer::spawn(move || {
        let mut services = services.clone();
        async move {
            let announced = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                services.wait_for(|known| known.contains_key(SERVICE_FILE_TRANSFER)),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .map(|known| known[SERVICE_FILE_TRANSFER]);
            let port = announced.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "the device has no file service",
                )
            })?;
            device::connect_to_service(address, port, &our_token, SERVICE_FILE_TRANSFER).await
        }
    })
}

/// Paths look like `net://192.168.1.5/path/to/song.mp3` or just a normal filesystem path.
pub fn extract_filename_from_network_path(path: &str) -> Option<&str> {
    if path.is_empty() {
        return None;
    }
    path.rsplit('/').next().filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::DeckBeatInfo;
    use crate::services::beat_info::BeatUpdate;
    use crate::services::state_map::StateChange;

    #[test]
    fn parse_deck_index_from_engine_path() {
        assert_eq!(parse_deck_index("/Engine/Deck1/Play"), Some(0));
        assert_eq!(parse_deck_index("/Engine/Deck2/Track/SongName"), Some(1));
        assert_eq!(parse_deck_index("/Engine/Deck3/CurrentBPM"), Some(2));
        assert_eq!(parse_deck_index("/Engine/Deck4/DeckIsMaster"), Some(3));
    }

    #[test]
    fn parse_deck_index_from_client_path() {
        assert_eq!(parse_deck_index("/Client/Deck1/Something"), Some(0));
        assert_eq!(parse_deck_index("/Client/Deck4/Other"), Some(3));
    }

    #[test]
    fn parse_deck_index_invalid() {
        assert_eq!(parse_deck_index("/Engine/Deck0/Play"), None);
        assert_eq!(parse_deck_index("/Engine/Deck5/Play"), None);
        assert_eq!(parse_deck_index("/Mixer/CrossfaderPosition"), None);
        assert_eq!(parse_deck_index(""), None);
    }

    #[test]
    fn parse_fader_channel_valid() {
        assert_eq!(parse_fader_channel("/Mixer/CH1faderPosition"), Some(0));
        assert_eq!(parse_fader_channel("/Mixer/CH2faderPosition"), Some(1));
        assert_eq!(parse_fader_channel("/Mixer/CH3faderPosition"), Some(2));
        assert_eq!(parse_fader_channel("/Mixer/CH4faderPosition"), Some(3));
    }

    #[test]
    fn parse_fader_channel_invalid() {
        assert_eq!(parse_fader_channel("/Mixer/CH0faderPosition"), None);
        assert_eq!(parse_fader_channel("/Mixer/CH5faderPosition"), None);
        assert_eq!(parse_fader_channel("/Mixer/CrossfaderPosition"), None);
    }

    #[test]
    fn extract_bool_from_state_json() {
        let v: serde_json::Value = serde_json::json!({"state": true});
        assert!(extract_bool(&v));
        let v: serde_json::Value = serde_json::json!({"state": false});
        assert!(!extract_bool(&v));
    }

    #[test]
    fn extract_f64_from_value_json() {
        let v: serde_json::Value = serde_json::json!({"value": 128.5});
        assert!((extract_f64(&v) - 128.5).abs() < f64::EPSILON);
    }

    #[test]
    fn extract_string_from_string_json() {
        let v: serde_json::Value = serde_json::json!({"string": "My Song"});
        assert_eq!(extract_string(&v), "My Song");
    }

    #[test]
    fn shared_state_apply_play() {
        let mut state = SharedState::new();
        state.apply_state_change(&StateChange {
            path: "/Engine/Deck1/Play".into(),
            value: serde_json::json!({"state": true}),
        });
        assert!(state.decks[0].playing);
    }

    #[test]
    fn shared_state_apply_track_info() {
        let mut state = SharedState::new();
        state.apply_state_change(&StateChange {
            path: "/Engine/Deck2/Track/SongName".into(),
            value: serde_json::json!({"string": "Test Track"}),
        });
        state.apply_state_change(&StateChange {
            path: "/Engine/Deck2/Track/ArtistName".into(),
            value: serde_json::json!({"string": "DJ Test"}),
        });
        assert_eq!(state.decks[1].title, "Test Track");
        assert_eq!(state.decks[1].artist, "DJ Test");
    }

    #[test]
    fn shared_state_apply_crossfader() {
        let mut state = SharedState::new();
        state.apply_state_change(&StateChange {
            path: "/Mixer/CrossfaderPosition".into(),
            value: serde_json::json!({"value": 0.75}),
        });
        assert!((state.crossfader - 0.75).abs() < f64::EPSILON);
    }

    #[test]
    fn shared_state_apply_fader() {
        let mut state = SharedState::new();
        state.apply_state_change(&StateChange {
            path: "/Mixer/CH1faderPosition".into(),
            value: serde_json::json!({"value": 0.5}),
        });
        assert!((state.decks[0].fader - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn shared_state_apply_beat_update() {
        let mut state = SharedState::new();
        state.apply_beat_update(&BeatUpdate {
            clock: 0,
            decks: vec![
                DeckBeatInfo {
                    beat: 2.5,
                    total_beats: 500.0,
                    bpm: 128.0,
                    samples: 44100.0,
                },
                DeckBeatInfo {
                    beat: 3.0,
                    total_beats: 600.0,
                    bpm: 140.0,
                    samples: 88200.0,
                },
            ],
        });
        assert!((state.decks[0].beat - 2.5).abs() < f64::EPSILON);
        assert!((state.decks[0].beat_bpm - 128.0).abs() < f64::EPSILON);
        assert!((state.decks[1].beat - 3.0).abs() < f64::EPSILON);
        assert!((state.decks[1].beat_bpm - 140.0).abs() < f64::EPSILON);
    }

    fn beats_at(state: &mut SharedState, clock: u64, samples: f64) {
        state.apply_beat_update(&BeatUpdate {
            clock,
            decks: vec![DeckBeatInfo {
                samples,
                ..Default::default()
            }],
        });
    }

    #[test]
    fn the_rate_is_measured_from_the_devices_clock() {
        let mut state = SharedState::new();
        state.decks[0].sample_rate = 44_100.0;
        for step in 0..20u64 {
            let seconds = step as f64 * 0.035;
            beats_at(
                &mut state,
                step * 35_000_000,
                1_000.0 + seconds * 44_100.0 * 0.95,
            );
        }
        assert!((state.decks[0].rate - 0.95).abs() < 1e-6);
    }

    #[test]
    fn a_stop_or_a_seek_keeps_the_last_rate() {
        let mut state = SharedState::new();
        state.decks[0].sample_rate = 44_100.0;
        beats_at(&mut state, 0, 0.0);
        beats_at(&mut state, 500_000_000, 22_050.0 * 1.04);
        let rate = state.decks[0].rate;
        assert!((rate - 1.04).abs() < 1e-6);
        beats_at(&mut state, 1_000_000_000, 22_050.0 * 1.04);
        assert_eq!(state.decks[0].rate, rate);
        beats_at(&mut state, 1_500_000_000, 44_100.0 * 90.0);
        assert_eq!(state.decks[0].rate, rate);
    }

    #[test]
    fn shared_state_snapshot() {
        let mut state = SharedState::new();
        state.apply_state_change(&StateChange {
            path: "/Engine/Deck1/Track/SongName".into(),
            value: serde_json::json!({"string": "Snapshot Test"}),
        });
        let snap = state.snapshot();
        assert_eq!(snap.decks.len(), 4);
        assert_eq!(snap.decks[0].title, "Snapshot Test");
        assert_eq!(snap.decks[0].id, 1);
        assert_eq!(snap.decks[3].id, 4);
    }

    #[test]
    fn shared_state_master_tempo() {
        let mut state = SharedState::new();
        state.apply_state_change(&StateChange {
            path: "/Engine/Master/MasterTempo".into(),
            value: serde_json::json!({"value": 132.0}),
        });
        assert!((state.master_tempo - 132.0).abs() < f64::EPSILON);
    }

    #[test]
    fn extract_filename_from_network_path_works() {
        assert_eq!(
            extract_filename_from_network_path("net://192.168.1.5/path/to/song.mp3"),
            Some("song.mp3")
        );
        assert_eq!(
            extract_filename_from_network_path("/path/to/song.flac"),
            Some("song.flac")
        );
        assert_eq!(extract_filename_from_network_path(""), None);
        assert_eq!(
            extract_filename_from_network_path("song.wav"),
            Some("song.wav")
        );
    }

    #[test]
    fn shared_state_apply_track_network_path() {
        let mut state = SharedState::new();
        state.apply_state_change(&StateChange {
            path: "/Engine/Deck1/Track/TrackNetworkPath".into(),
            value: serde_json::json!({"string": "net://192.168.1.5/Engine Library/Music/song.mp3"}),
        });
        assert_eq!(
            state.decks[0].track_network_path,
            "net://192.168.1.5/Engine Library/Music/song.mp3"
        );
    }
}
