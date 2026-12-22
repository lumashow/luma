//! The people on the stage's floor, dancing to the open score.

use luma_crowd::Person;
use luma_crowd::night::{Music, Night, VENUE_SEED};
pub(super) use luma_lib::crowd_music::Song;
use luma_scene::audience::Audience;

use super::*;

/// The open score's song, on its way to the crowd.
#[derive(Default)]
pub(super) enum SongLoad {
    #[default]
    None,
    /// The track asked for.
    Asked(String),
    /// Nothing to dance to when the track has no beats.
    Ready(String, Option<Arc<Song>>),
}

impl SongLoad {
    pub(super) fn ready(&self) -> Option<Arc<Song>> {
        match self {
            Self::Ready(_, song) => song.clone(),
            Self::None | Self::Asked(_) => None,
        }
    }

    fn track(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Asked(track) | Self::Ready(track, _) => Some(track),
        }
    }
}

/// Ask for the song on screen, once its audio is loaded and somebody is there
/// to hear it.
pub(super) fn follow_song(s: &mut Luma, track: Option<String>, audio: &Option<Bass>) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    let Some(track) = track.filter(|_| state.render_controls.crowd > 0) else {
        state.song = SongLoad::None;
        return;
    };
    if state.song.track() == Some(&track) {
        return;
    }
    let Some(audio) = audio.clone() else {
        state.song = SongLoad::None;
        return;
    };
    state.song = SongLoad::Asked(track.clone());
    let score = state.subject.as_ref().map(|lit| lit.score.clone());
    let beats = s.library.track_beats(&track, score.as_deref());
    let tokio = s.library.tokio();
    let load = async move {
        let grid = beats.await.ok().flatten()?;
        let ready = tokio.spawn_blocking(move || Song::new(&grid, |t| audio.bass_at(t)));
        ready.await.ok().flatten()
    };
    s.spawn(load, move |s, song, _| {
        if let Some(state) = crate::visualizer_mut(s) {
            if state.song.track() == Some(&track) {
                state.song = SongLoad::Ready(track, song.map(Arc::new));
                state.stage.borrow_mut().idle = None;
            }
        }
    });
}

/// Everyone on the floor of one scene.
#[derive(Default)]
pub(super) struct Crowd {
    audience: Audience,
    night: Option<(u32, Night)>,
    /// The scene is not the one `night` stands in.
    moved: bool,
}

impl Crowd {
    /// What stands on the floor may have changed, or where people do or what
    /// they are like.
    pub(super) fn moved(&mut self, audience: Audience) {
        self.audience = audience;
        self.moved = true;
    }

    /// Everyone at `clock`, seconds that only run on, hearing `music`.
    pub(super) fn people(
        &mut self,
        count: u32,
        clock: f64,
        music: Option<Music>,
        frame: &luma_render::Frame,
        pieces: &[scene_desc::Piece],
    ) -> Vec<Person> {
        if count == 0 {
            return Vec::new();
        }
        let same = self.night.as_mut().filter(|(of, _)| *of == count);
        if self.moved || same.is_none() {
            let decks = frame.decks(pieces);
            let floors = frame.floors(&self.audience, &decks, count as usize);
            if !same.is_some_and(|(_, night)| night.refit(&floors, &decks)) {
                self.night = Some((
                    count,
                    Night::new(&floors, &decks, count as usize, VENUE_SEED),
                ));
            }
            self.moved = false;
        }
        let (_, night) = self.night.as_mut().expect("just made");
        night.advance(clock, music);
        night.people().collect()
    }
}
