use std::future::Future;
use std::time::Duration;

use luma_lib::dispatch::handlers;
use luma_lib::dispatch::handlers::host_audio::FilePreview;
use luma_lib::host_audio::HostAudioSnapshot;

use super::{Library, LibraryError, refused};

impl Library {
    /// Slow — this is the decode — and it must land before the transport does
    /// anything.
    pub fn load_audio(
        &self,
        track_id: &str,
    ) -> (u64, impl Future<Output = Result<(), LibraryError>> + use<>) {
        let session = next_audio_session();
        let track_id = track_id.to_owned();
        (
            session,
            self.call("host_load_track", move |services| async move {
                handlers::host_audio::host_load_track(&services, track_id, session).await
            }),
        )
    }

    /// The same player and the same session order as [`Self::load_audio`]: whichever was asked
    /// for last owns the speakers. `Ok(None)` when a newer session took the
    /// player first.
    pub fn load_file_audio(
        &self,
        path: &str,
    ) -> (
        u64,
        impl Future<Output = Result<Option<FilePreview>, LibraryError>> + use<>,
    ) {
        let session = next_audio_session();
        let path = path.to_owned();
        (
            session,
            self.call("host_load_file", move |services| async move {
                handlers::host_audio::host_load_file(&services, path, session).await
            }),
        )
    }

    pub fn release_audio(
        &self,
        session: u64,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("host_release", move |services| async move {
            handlers::host_audio::host_release(&services, session).await
        })
    }

    /// Seeking and playing are atomic at the audio host.
    pub fn play(
        &self,
        session: u64,
        seconds: f32,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("host_play", move |services| async move {
            handlers::host_audio::host_play(&services, session, seconds).await
        })
    }

    pub fn pause(&self, session: u64) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("host_pause", move |services| async move {
            handlers::host_audio::host_pause(&services, session).await
        })
    }

    pub fn seek(
        &self,
        session: u64,
        seconds: f32,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("host_seek", move |services| async move {
            handlers::host_audio::host_seek(&services, session, seconds).await
        })
    }

    pub fn set_loop_region(
        &self,
        session: u64,
        region: Option<(f32, f32)>,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("host_set_loop_region", move |services| async move {
            handlers::host_audio::host_set_loop_region(
                &services,
                session,
                region.map(|(start, _)| start),
                region.map(|(_, end)| end),
            )
            .await
        })
    }

    pub fn restore_audio(
        &self,
        session: u64,
        seconds: f32,
        region: Option<(f32, f32)>,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.task("host_seek", move |services| async move {
            handlers::host_audio::host_seek(&services, session, seconds)
                .await
                .map_err(refused("host_seek"))?;
            handlers::host_audio::host_set_loop_region(
                &services,
                session,
                region.map(|r| r.0),
                region.map(|r| r.1),
            )
            .await
            .map_err(refused("host_set_loop_region"))
        })
    }

    /// Native playback polls on the Tokio runtime because it keeps real time,
    /// as the audio does. Rune's clock can be virtual (a headless run, the
    /// inspect socket's `clock`), and a poll paced there would stall with it.
    pub fn transport_after(
        &self,
        after: Duration,
    ) -> impl Future<Output = Result<HostAudioSnapshot, LibraryError>> + use<> {
        self.call_after("host_snapshot", after, |services| async move {
            handlers::host_audio::host_snapshot(&services).await
        })
    }

    /// Where the transport is, right now, in track seconds. Synchronous for
    /// the same reason as [`Self::sample_universe`].
    pub fn render_time(&self) -> f32 {
        self.services.host_audio().render_time()
    }

    /// Separate from [`Self::render_time`] because they answer different
    /// questions: that one is the absolute instant a frame is *of*, this one is
    /// the state a transport control is a picture of. The snapshot's own
    /// `current_time` is relative to the loaded segment and is deliberately not
    /// used as a frame's `t`.
    pub fn transport(&self) -> HostAudioSnapshot {
        self.services.host_audio().snapshot()
    }

    pub fn track_audio(&self, track_id: &str) -> Option<luma_lib::host_audio::TrackAudio> {
        let (loaded, audio) = self.services.host_audio().audio()?;
        (loaded == track_id).then_some(audio)
    }
}

/// One counter for every kind of load, allocated
/// before spawning: the host keeps whichever session is newest, so task
/// scheduling must not be able to reorder what the person asked for.
fn next_audio_session() -> u64 {
    static NEXT_SESSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT_SESSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
