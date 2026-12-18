use luma_arrange_doc::Clip;

pub(crate) const HEADER_HEIGHT: f32 = 32.;
/// Fixed even under vertical zoom: it is a navigation surface, not part of
/// the annotation workspace.
pub(crate) const WAVEFORM_HEIGHT: f32 = 80.;
pub(crate) const LANE_HEIGHT: f32 = 80.;
pub(crate) const TRACK_AREA_Y: f32 = HEADER_HEIGHT + WAVEFORM_HEIGHT;
pub(crate) const CLIP_HEADER: f32 = 18.;
/// The grab width of a clip's edge, in screen pixels.
pub(crate) const HANDLE: f32 = 8.;
pub(crate) const LABEL_SIZE: f32 = 10.;

/// The lanes hang from the waveform and read down the screen in the order
/// they play: the first layer, the one everything else plays over, is always
/// right under the music, and a new layer appears below what is already there
/// rather than pushing it down.
///
/// Lanes expand to fill spare canvas height, so all visible editing space
/// responds to selection and insertion, including scores with only one layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    pub(crate) start: f32,
    pub(crate) lane: f32,
    pub(crate) rows: usize,
    pub(crate) max_scroll: f32,
}

impl Layout {
    pub(crate) fn new(rows: usize, height: f32, view: View) -> Self {
        let room = (height - TRACK_AREA_Y).max(0.);
        // Explicit vertical zoom remains meaningful for larger arrangements.
        let lane = if rows <= 2 && view.zoom_y == 1. {
            (room / rows.max(1) as f32).max(1.)
        } else {
            (LANE_HEIGHT * view.zoom_y).round()
        };
        let max_scroll = (rows as f32 * lane - room).max(0.);
        Self {
            start: TRACK_AREA_Y - view.scroll_y.clamp(0., max_scroll),
            lane,
            rows,
            max_scroll,
        }
    }

    pub(crate) fn top(self, row: usize) -> f32 {
        self.start + row as f32 * self.lane
    }

    /// The lanes grow from the top, so the fraction of a lane under the
    /// pointer is what has to survive a change of lane height.
    pub(crate) fn rows_from_top(self, y: f32) -> f32 {
        (y - self.start) / self.lane
    }

    /// The waveform is the ceiling as well as [`Self::start`]: a scrolled
    /// block runs *under* it, and a lane whose arithmetic reaches up there is
    /// one the pointer cannot see and must not answer for.
    pub(crate) fn row_at(self, y: f32) -> Option<usize> {
        if y < TRACK_AREA_Y {
            return None;
        }
        let row = ((y - self.start).max(0.) / self.lane) as usize;
        (row < self.rows).then_some(row)
    }

    pub(crate) fn nearest_row(self, y: f32) -> usize {
        if y < self.start {
            return 0;
        }
        (((y - self.start) / self.lane) as usize).min(self.rows.saturating_sub(1))
    }
}

/// Where the eye is: a horizontal zoom in pixels per second, and a scroll in
/// pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub(crate) zoom: f32,
    pub(crate) scroll: f32,
    /// How tall a lane is, as a multiple of [`LANE_HEIGHT`].
    pub(crate) zoom_y: f32,
    /// How far the lanes are scrolled up under the waveform, in pixels.
    pub(crate) scroll_y: f32,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: Self::DEFAULT_ZOOM,
            scroll: 0.,
            zoom_y: 1.,
            scroll_y: 0.,
        }
    }
}

impl View {
    /// Horizontal zoom limits in logical pixels per second. A long track can
    /// go below `MIN_ZOOM`, to fit it whole.
    pub(crate) const MIN_ZOOM: f32 = 25.;
    pub(crate) const MAX_ZOOM: f32 = 5_000.;
    pub(crate) const DEFAULT_ZOOM: f32 = 50.;
    /// The exponential rate a modified wheel notch scales by.
    pub(crate) const ZOOM_PER_PIXEL: f32 = 0.002;
    /// Five times [`Self::ZOOM_PER_PIXEL`], because a pinch's deltas are a
    /// fifth the size of a wheel's.
    pub(crate) const ZOOM_PER_PIXEL_PINCH: f32 = 0.01;
    pub(crate) const MIN_ZOOM_Y: f32 = 0.5;
    pub(crate) const MAX_ZOOM_Y: f32 = 1.5;
    pub(crate) const ZOOM_Y_PER_PIXEL: f32 = 0.003;

    pub(crate) fn time_at(self, offset: f32) -> f64 {
        (f64::from(offset) + f64::from(self.scroll)) / f64::from(self.zoom)
    }

    pub(crate) fn visible(self, width: f32) -> (f64, f64) {
        (self.time_at(0.), self.time_at(width))
    }

    /// Preserve subpixel motion until paint.
    pub(crate) fn x_of(self, time: f64) -> f32 {
        (time * f64::from(self.zoom) - f64::from(self.scroll)) as f32
    }
}

/// A press below the empty insertion lane is a press on nothing, and the
/// lane stripes stop there too: one rule, so the paint and the hit test
/// cannot come to disagree about where the lanes end.
pub(crate) fn lane_count(clips: &[Clip]) -> usize {
    clips.iter().map(|clip| clip.row + 2).max().unwrap_or(1)
}
