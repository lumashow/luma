//! # Why this is a module and not a call to [`Renderer::render`]
//!
//! An offline golden and a live viewport want the same passes and different
//! everything else. The golden renders once, at a fixed size, accumulating
//! [`crate::DEFAULT_SUBFRAMES`] jitter samples, and hands back an owned `Vec`
//! that becomes a PNG. A viewport renders sixty times a second, at whatever
//! size the window drag left the element at, can afford a fraction of that
//! jitter budget, and hands its pixels to a compositor that wants them in a
//! different channel order. [`Viewport`] is those differences, held in one
//! place, so neither caller carries the other's shape.
//!
//! # The presentation seam
//!
//! Deterministic capture uses [`Viewport::draw`] and its borrowed
//! [`Presentation`]. Live UI uses [`AsyncViewport`]: a bounded ring of slots
//! around a renderer-owned thread, with nonblocking submit/take operations.
//! Where the platform can share memory with the compositor the bytes never
//! cross the CPU at all; where it cannot they are read back, and either way the
//! polling and mapping happen off the UI thread.
//!
//! Deliberately *not* here: frame pacing, resize debouncing and input. Those
//! are the compositor's, because only it knows when a repaint is wanted — this
//! crate has no windowing and gains none.
//!
//! *Measuring* the pacing is here, though, and is not the same thing. Deciding
//! when to repaint needs a window; observing how far apart the repaints landed
//! needs only the seam they cross, which is [`AsyncViewport::take_next`]. See
//! [`Pacing`] for why that measurement has to exist beside the GPU timings
//! rather than instead of them.

use crate::share::Surface;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::frame::Frame;
use crate::gpu::{Channels, FrameFacts, FrameTimings, Gpu, PendingFrame, Renderer};
use crate::gpu::{CpuSpans, ShadowStats};
use crate::light_index::LightIndexStats;
use crate::metrics::MetricSummary;

/// [`RESERVED`] of these are always withheld — a shared surface stays readable
/// by the compositor after the UI has moved on from it — so the renderer's
/// usable depth is the difference.
///
/// # Why five, and why not six
///
/// Six was tried, shipped, measured on the operator's machine, and reverted.
/// It is worth recording why, because the arithmetic for raising it is
/// seductive and wrong.
///
/// There is no async compute in this wgpu/Metal path: one queue, serial
/// dispatch. Frames in flight therefore do not execute in parallel, they
/// execute in turn, so depth cannot raise throughput when the GPU is the
/// bottleneck — it only decides how many frames sit in the queue ahead of
/// yours. Measured live, `until_signalled` against frames already rendering at
/// submit: 5.6 ms at none, 11.9 at one, 20.0 at two, 47.0 at three. Going four
/// to six moved p95 per-frame latency from 12.8 ms to 52.7 ms and left the
/// fraction of wall clock lost to late frames at 49%, exactly where four slots
/// had it.
///
/// A harness measurement did say six was better (−41% interval), and it was
/// honest — but it was taken in a latency-bound regime, where `until_signalled`
/// was 14.5 ms against 0.72 ms of GPU pass time, and latency is precisely what
/// a pipeline hides. The machine that matters is throughput-bound at its window
/// size, and nothing hides that.
///
/// Five, not four, because [`RESERVED`] is three: usable depth is the
/// difference, and it is **two** either way. The count moved to keep that
/// difference while widening the reservation — it does not re-open the finding
/// above, which was about usable depth going from two to four.
pub const PRESENTATION_SLOTS: usize = 5;

/// The renderer and the window compositor submit to one queue, which runs
/// what it is given in order: a compositor frame that samples a surface was
/// submitted before [`AsyncViewport::take_next`] releases that surface, so
/// the renderer's next write to it lands after the read. The one surface that
/// must not be written is the one the UI still holds and will paint again.
///
/// Three is more than that. The count was worked out for a compositor on a
/// second Metal device, where nothing ordered its reads against this
/// renderer's writes; it is safe on one queue and larger than one queue
/// needs. Lowering it moves [`PRESENTATION_SLOTS`] with it, which holds the
/// renderer's usable depth at two.
const RESERVED: usize = 3;

// Reserving every slot would leave the worker nowhere to draw. Checked here
// rather than asserted at runtime because it is a property of two constants.
const _: () = assert!(
    RESERVED < PRESENTATION_SLOTS,
    "at least one presentation slot must stay unreserved"
);

/// Stochastic subframes in a live frame. Deterministic beam and shared-volume
/// work runs once regardless of this budget. Gobos and diagnostic sampled
/// transport retain two jittered passes and valid temporal history.
pub const LIVE_SUBFRAMES: u32 = 2;

/// Live beam integration runs at output resolution so emitter cores, shadow
/// edges, and foreground silhouettes retain pixel precision. Broad far-field
/// lighting is shared in the volume grid; it does not lower this target's size.
pub const LIVE_HAZE_RESOLUTION: f32 = 1.0;

/// The picture below SDR white is the same in both; HDR only keeps the
/// highlights that SDR compresses into white (see `agx_hdr` in
/// `composite.wgsl`). The window says which it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DisplayRange {
    /// Colour values up to 1.0.
    #[default]
    Sdr,
    /// Colour values up to `headroom`, where 1.0 is SDR white. The frame is
    /// half-float linear light instead of sRGB-encoded 8-bit.
    Hdr {
        /// The brightest output, as a multiple of SDR white. At least 1.
        headroom: f32,
    },
}

/// The two are the same picture, and a caller that only paints it need not care
/// which it has — but a caller that *can* hand a surface to its compositor
/// should, because that is the variant that never crossed the memory bus.
pub enum Presented {
    /// Owned bytes: `width * height` texels in the requested channel order,
    /// row-major, no row padding.
    Pixels(Vec<u8>),
    /// Memory the window compositor can address directly, holding the same
    /// BGRA8 texels. Retained, so it outlives the viewport that drew it.
    Shared(Surface),
}

impl Presented {
    /// That copy is the cost this whole type exists to avoid, so this is for
    /// callers that genuinely need bytes — a test comparing two frames, an
    /// encoder — and never for putting a frame on screen.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Self::Pixels(pixels) => pixels.clone(),
            Self::Shared(surface) => surface.to_bytes(),
        }
    }

    #[must_use]
    pub fn into_pixels(self) -> Option<Vec<u8>> {
        match self {
            Self::Pixels(pixels) => Some(pixels),
            Self::Shared(_) => None,
        }
    }
}

/// BGRA8, sRGB-encoded, row-major, no row padding: `pixels.len()` is exactly
/// `width * height * 4`. Borrowed from the [`Viewport`] that drew it, so the
/// buffer is reused frame to frame rather than reallocated.
pub struct Presentation<'a> {
    /// Physical pixels across.
    pub width: u32,
    /// Physical pixels down.
    pub height: u32,
    /// `width * height` BGRA8 texels.
    pub pixels: &'a [u8],
    /// End-to-end wall time for this draw, including synchronous readback.
    pub draw_time: Duration,
}
/// Unlike [`Presentation`], this can cross the worker/UI boundary. Pixels are
/// retained by an `Arc`, so taking the next frame never waits for or borrows
/// the renderer.
pub struct AsyncPresentation {
    pub serial: u64,
    /// When the frame was submitted.
    pub asked: Instant,
    /// Physical pixels across.
    pub width: u32,
    /// Physical pixels down.
    pub height: u32,
    /// `width * height` BGRA8 texels, wherever they live. The GPU may still
    /// be drawing a [`Presented::Shared`] one: what is put on the same queue
    /// from now on runs after it.
    pub image: Presented,
    /// What the fixture-shadow passes submitted for this frame. Always present:
    /// counted while encoding rather than measured by the adapter.
    pub shadows: ShadowStats,
    /// The clustered-light index this frame shaded against. `mean` is the
    /// number that says whether culling works at all: near the cone count,
    /// every fragment is shading every light and the grid is pure overhead.
    pub clusters: LightIndexStats,
    /// How long this frame waited between the UI thread submitting it and the
    /// worker starting it. Non-zero means the renderer was busy, not slow.
    pub queued: Duration,
    /// Where the CPU time between claiming this frame's slot and handing it to
    /// the driver went. Always present, and the only view of the span in which
    /// a slot already reads `Encoding` but nothing has reached the GPU.
    pub cpu: CpuSpans,
    /// Wall time since the previous frame was handed over, or `None` for the
    /// first. Read it against `drawn` to attribute a hitch — see [`Pacing`].
    pub since_previous: Option<Duration>,
    /// The frame the GPU finished last, which is an earlier one than this
    /// when this one is shown while it is drawn. `None` before the first.
    pub drawn: Option<DrawnFrame>,
}

/// What a frame took, known once the GPU has finished it.
#[derive(Debug, Clone)]
pub struct DrawnFrame {
    pub serial: u64,
    /// End-to-end time from the renderer thread starting it to that thread
    /// seeing it finished.
    pub draw_time: Duration,
    /// `draw_time`, split at the driver's completion callback: how long the
    /// GPU took to say it was done, and how long after that the worker
    /// noticed. A big second half is nobody looking, not anything being slow.
    pub until_signalled: Option<Duration>,
    /// The second half of that split: how long after the driver signalled
    /// before the worker looked.
    pub until_noticed: Option<Duration>,
    /// How long the GPU worked on this frame: from when it had it, or from
    /// when it finished the frame before if that was later, until it
    /// finished this one. Unlike `draw_time`, no wait behind another frame
    /// is in it, so it says whether the GPU keeps up with a frame rate.
    pub gpu: Duration,
    /// How long the worker took to prepare and encode it.
    pub encode: Duration,
    /// Independent CPU encode/submit and GPU pass timings from the most
    /// recently profiled frame, one in [`PROFILE_EVERY`], and that frame's
    /// serial: consumers count each serial once. `None` until the first
    /// profile lands, and on adapters without timestamp queries.
    pub profiled: Option<(u64, FrameTimings)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// Used a vacant presentation slot.
    Queued,
    /// Replaced an older frame which had not reached the screen.
    Replaced {
        /// Serial of the obsolete frame.
        dropped_serial: u64,
    },
}

/// Four seconds at 60 Hz. Long enough that a p95 means something, short enough
/// that it still describes what the stage is doing *now* rather than averaging
/// away a hitch that happened when the window was first opened.
const PACING_WINDOW: usize = 240;

/// [`FrameTimings`] says how long the GPU took. This says how long the screen
/// waited. They answer different halves of one question and neither can be
/// derived from the other, which is the whole reason both exist: a 33 ms
/// interval behind a 5 ms `gpu_total_ms` is nobody asking for frames, and the
/// same interval behind a 30 ms one is the renderer unable to make them. A
/// profile that reports only GPU time cannot tell those apart, and they have
/// opposite fixes.
///
/// The cost is one `Instant::now` and one array store per presented frame, so
/// it is always on — a measurement that has to be switched on is a measurement
/// nobody has when the hitch happens.
#[derive(Debug)]
pub struct Pacing {
    previous: Option<Instant>,
    /// Most recent intervals in milliseconds, oldest overwritten first.
    recent: [f64; PACING_WINDOW],
    next: usize,
    /// Live entries in `recent`, saturating at its length.
    len: usize,
    delivered: u64,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            previous: None,
            recent: [0.0; PACING_WINDOW],
            next: 0,
            len: 0,
            delivered: 0,
        }
    }
}

impl Pacing {
    /// `None` for the first frame of a session, which has no predecessor to be
    /// spaced from — deliberately not zero, which would be a real interval and
    /// would drag every percentile down by one sample.
    fn record(&mut self) -> Option<Duration> {
        let now = Instant::now();
        let interval = self.previous.replace(now).map(|previous| now - previous);
        self.delivered += 1;
        if let Some(interval) = interval {
            self.recent[self.next] = interval.as_secs_f64() * 1e3;
            self.next = (self.next + 1) % PACING_WINDOW;
            self.len = (self.len + 1).min(PACING_WINDOW);
        }
        interval
    }

    #[must_use]
    pub fn summary(&self) -> Option<MetricSummary> {
        MetricSummary::of(self.recent[..self.len].iter().copied())
    }

    /// The denominator the intervals are silent about: a stage that presented
    /// four frames in ten seconds has excellent percentiles over three samples.
    #[must_use]
    pub fn delivered(&self) -> u64 {
        self.delivered
    }
}

/// Owns the device, every pipeline, the render targets and the readback
/// buffer, so a frame costs a submit and a copy rather than a reconstruction.
pub struct Viewport {
    renderer: Renderer,
    pixels: Vec<u8>,
    subframes: u32,
}

impl Viewport {
    /// # Errors
    /// Fails when no wgpu adapter or device can be acquired — which is the
    /// honest answer on a machine with no GPU, and is why this is a `Result`
    /// rather than a panic: a host with no viewport is still a host.
    pub fn new() -> anyhow::Result<Self> {
        let mut renderer = Renderer::new()?;
        renderer.set_live_bounce(true);
        Ok(Self {
            renderer,
            pixels: Vec::new(),
            subframes: LIVE_SUBFRAMES,
        })
    }

    /// Trade image quality for frame time. `1` is one jittered sample per
    /// frame; see [`LIVE_SUBFRAMES`].
    pub fn set_subframes(&mut self, subframes: u32) {
        self.subframes = subframes.max(1);
    }

    /// Reallocates render targets only when the size changed, so a resize drag
    /// costs one reallocation per distinct size rather than one per frame.
    pub fn draw(
        &mut self,
        frame: &Frame,
        width: u32,
        height: u32,
    ) -> anyhow::Result<Presentation<'_>> {
        // A zero-sized element is a laid-out element that has not been given
        // room yet, not an error — wgpu would reject the extent, so clamp.
        let width = width.max(1);
        let height = height.max(1);
        let started = Instant::now();
        let result = self.renderer.render_live_into(
            frame,
            width,
            height,
            self.subframes,
            Channels::Bgra,
            &mut self.pixels,
        );
        let draw_time = started.elapsed();
        result?;
        Ok(Presentation {
            width,
            height,
            pixels: &self.pixels,
            draw_time,
        })
    }
}

/// Frames [`Recorder`] keeps in flight: one drawing, one copying out, one
/// being read. Bounded by the presentation slots, which hold one readback each.
const RECORDER_DEPTH: usize = 3;

const _: () = assert!(RECORDER_DEPTH <= PRESENTATION_SLOTS);

/// The same pass chain, [`LIVE_SUBFRAMES`] budget and temporal history as the
/// viewport, read back in the order they were pushed as sRGB at ten bits a
/// channel: little-endian 32-bit words with red in the low ten bits, then
/// green, blue and two bits of alpha (ffmpeg's `x2bgr10le`). Nothing is
/// paced to a display. Up to [`RECORDER_DEPTH`] frames are in flight, each in
/// its own presentation slot, so copying one frame out never stalls the draw
/// of the next.
pub struct Recorder {
    renderer: Renderer,
    in_flight: std::collections::VecDeque<PendingFrame>,
    next_slot: usize,
}

impl Recorder {
    /// A renderer of its own on the process-wide device, so its temporal
    /// history is not the viewport's.
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            renderer: Renderer::new()?,
            in_flight: std::collections::VecDeque::new(),
            next_slot: 0,
        })
    }

    pub fn push(
        &mut self,
        frame: &Frame,
        width: u32,
        height: u32,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let oldest = if self.in_flight.len() == RECORDER_DEPTH {
            self.pop()?
        } else {
            None
        };
        // Slots are claimed in turn and retired oldest first, so the slot
        // taken here is the one `pop` just emptied.
        let slot = self.next_slot;
        self.next_slot = (slot + 1) % RECORDER_DEPTH;
        let pending = self.renderer.submit_live_bytes(
            frame,
            width.max(1),
            height.max(1),
            LIVE_SUBFRAMES,
            Channels::Rgb10,
            slot,
        );
        self.in_flight.push_back(pending);
        Ok(oldest)
    }

    pub fn pop(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(mut pending) = self.in_flight.pop_front() else {
            return Ok(None);
        };
        let completed = pending.complete_blocking(self.renderer.gpu().device())?;
        Ok(Some(
            completed
                .image
                .into_pixels()
                .expect("a Bytes destination reads its pixels back"),
        ))
    }
}
/// A bounded set of GPU output slots ([`PRESENTATION_SLOTS`]) binds in-flight
/// work. The UI only submits and takes, both short mutex operations; device
/// creation, queue submission, `map_async` polling and retirement all live on
/// the owned renderer thread. One additional descriptor is coalesced
/// newest-wins while all GPU slots are occupied, rather than back-pressuring
/// the UI thread.
///
/// # Every frame drawn is shown, once and in order
///
/// A descriptor that waits may be replaced by a newer one, for nothing was
/// drawn. Once the worker starts it, a frame is never dropped:
/// [`Self::take_next`] hands out the oldest frame not yet handed out, and no
/// slot is drawn into again before its frame was. So a caller that shows what
/// it takes shows every frame the GPU spent time on, and the rate of frames
/// drawn is the rate of frames shown.
///
/// Handing out the oldest would add a frame of delay for each one that waits,
/// so none should: [`Self::wait`] says when to start a frame, and it never
/// starts one while another is there to be taken.
///
/// # A shared frame is shown while the GPU draws it
///
/// Where the frame is a texture on the window's own device, the window's
/// commands run after the frame's on the one queue whether or not they read
/// it. To have the CPU see the frame finished before the window may sample it
/// bought nothing, and cost up to a refresh. So such a frame is there to be
/// taken as soon as its commands are on the queue. A frame read back over the
/// CPU is there once its pixels are.
pub struct AsyncViewport {
    shared: Arc<Shared<FrameRequest, AsyncPresentation, anyhow::Error>>,
    next_serial: u64,
    subframes: u32,
    range: DisplayRange,
    /// Behind a lock because [`Self::take_next`] takes `&self`: the caller
    /// holding a shared viewport is the one presenting frames, and making it
    /// take `&mut` to be measured would push this measurement's cost into
    /// every call site's borrow shape.
    pacing: Mutex<Pacing>,
}

struct FrameRequest {
    frame: Frame,
    width: u32,
    height: u32,
    subframes: u32,
    range: DisplayRange,
    /// The worker takes the newest request whenever it is free, so a frame can
    /// sit here while an older one finishes. That wait is invisible in
    /// `draw_time`, which starts at *submit to the GPU* — without it, a
    /// renderer that is simply backed up and one that is slow look identical.
    submitted: Instant,
}

struct Shared<J, P, E> {
    slots: Mutex<Slots<J, P, E>>,
    work: Condvar,
}

impl<J, P, E> Shared<J, P, E> {
    fn new() -> Self {
        Self {
            slots: Mutex::new(Slots::default()),
            work: Condvar::new(),
        }
    }

    fn slots(&self) -> MutexGuard<'_, Slots<J, P, E>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_turn(&self, during: u64) {
        drop(
            self.work
                .wait_timeout_while(self.slots(), TURN, |slots| !slots.may_go(during))
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

/// The frames between the UI thread and the renderer's worker: the one that
/// waits, the ones in the presentation slots, and what they have lately cost.
struct Slots<J, P, E> {
    gpu: [GpuSlot<P>; PRESENTATION_SLOTS],
    queued: Option<Queued<J>>,
    /// Slots handed to the presentation caller, most recent first, that no new
    /// frame may be rendered into.
    ///
    /// A frame used to stop belonging to its slot the moment its pixels were
    /// copied out. A shared frame is never copied out, so the slot *is* the
    /// picture for as long as the picture is on screen, and drawing into it
    /// would tear the frame being displayed. Reserving here rather than in the
    /// renderer is deliberate: this is the only place that knows which frame
    /// reached the screen.
    reserved: [Option<usize>; RESERVED],
    /// Why the renderer stopped, or lost a frame. It is about the renderer
    /// and not about a frame, so it goes out before any picture.
    fault: Option<E>,
    window: WindowTurn,
    /// What frames lately cost, or `None` before one has come home.
    cost: Option<FrameCost>,
    /// The frame the GPU finished last.
    drawn: Option<DrawnFrame>,
    /// Frames the GPU has finished since the viewport opened.
    finished: u64,
    stopped: bool,
}

struct Queued<J> {
    serial: u64,
    /// The window's frame this one was submitted during, by [`WindowTurn`].
    during: u64,
    job: J,
}

/// Which of the window's own frames are on the GPU's queue, counted from the
/// first that was announced.
///
/// The window submits a stage frame while it builds a frame of its own. The
/// queue runs in order, so whichever of the two reaches it first is done
/// first, and a window frame behind a stage frame shows what was typed or
/// scrolled that much later. It goes first: the stage frame's commands wait
/// until the window's are on the queue.
#[derive(Default)]
struct WindowTurn {
    begun: u64,
    queued: u64,
}

/// What a stage frame lately cost, smoothed, for telling when the GPU will be
/// free.
#[derive(Clone, Copy)]
struct FrameCost {
    /// [`DrawnFrame::gpu`].
    gpu: Duration,
    /// [`DrawnFrame::encode`].
    encode: Duration,
    /// When the GPU finished its last frame.
    free: Instant,
}

impl FrameCost {
    fn after(lately: Option<Self>, now: Self) -> Self {
        let smooth = |lately: Duration, now: Duration| lately.mul_f32(0.8) + now.mul_f32(0.2);
        lately.map_or(now, |lately| Self {
            gpu: smooth(lately.gpu, now.gpu),
            encode: smooth(lately.encode, now.encode),
            free: now.free,
        })
    }
}

/// The counts, not just a "full" flag: `RESERVED` slots are held because their
/// shared surface is still on screen, and a pipeline stalled on *that* is a
/// different fault from one stalled on slow rendering. With
/// [`PRESENTATION_SLOTS`] and [`RESERVED`], only the difference between them may
/// be startable at once, which is a ceiling worth being able to see rather than
/// infer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Occupancy {
    /// Slots with nothing in them.
    pub idle: u8,
    /// Slots with a frame being encoded or on the GPU.
    pub rendering: u8,
    /// Slots holding a finished frame nobody has taken yet.
    pub ready: u8,
    /// Slots withheld because the frame in them is still being displayed. One
    /// of them may be rendering too: it is shown while it is drawn.
    pub reserved: u8,
    /// Whether this submission could have been started immediately. False is
    /// the state that makes a frame wait, and so the state `queued_ms`
    /// measures.
    pub startable: bool,
}

/// A window that draws faster than this is not held to its pace: nobody sees a
/// frame of it come this much late.
const UNSEEN: Duration = Duration::from_millis(8);

/// How long a stage frame waits for the window's own at most ([`WindowTurn`]).
/// The window says when it is done, a few milliseconds later. Going first
/// costs that window frame time, and waiting for one that never says costs
/// the stage.
const TURN: Duration = Duration::from_millis(8);

/// Why a frame started now would not be shown sooner than one started later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// A frame is there that the window has not shown.
    Window,
    /// The worker is still encoding the frame before, and takes longer over
    /// one than the window does.
    Renderer,
    /// The GPU has enough to do until the window asks again.
    Gpu,
}

static TIMINGS_WATCH: std::sync::OnceLock<Box<dyn Fn(&FrameTimings) + Send + Sync>> =
    std::sync::OnceLock::new();

/// The first call's `watch` stays.
pub fn watch_timings(watch: impl Fn(&FrameTimings) + Send + Sync + 'static) {
    let _ = TIMINGS_WATCH.set(Box::new(watch));
}

/// What became of a live stage frame, for a tool that counts them.
#[derive(Debug, Clone, Copy)]
pub enum StageMoment {
    /// The renderer finished drawing it, shown or not.
    Drawn,
    /// The window took it to show, from its next frame on. `asked` is when
    /// the frame was submitted, right after its inputs were read.
    Taken { serial: u64, asked: Instant },
}

static FRAMES_WATCH: std::sync::OnceLock<Box<dyn Fn(StageMoment) + Send + Sync>> =
    std::sync::OnceLock::new();

/// The first call's `watch` stays.
pub fn watch_frames(watch: impl Fn(StageMoment) + Send + Sync + 'static) {
    let _ = FRAMES_WATCH.set(Box::new(watch));
}

fn tell(moment: StageMoment) {
    if let Some(watch) = FRAMES_WATCH.get() {
        watch(moment);
    }
}

/// One presentation slot: a target the renderer draws into and the window
/// shows from.
enum GpuSlot<P> {
    Idle,
    /// The worker is preparing and encoding the frame: nothing of it is on
    /// the GPU.
    Encoding {
        serial: u64,
    },
    /// The GPU has had it since `since`.
    Drawing {
        serial: u64,
        since: Instant,
        shows: Shows<P>,
    },
    /// Drawn, and not yet taken.
    Ready {
        serial: u64,
        picture: P,
    },
}

/// What the window can do with a frame the GPU has not finished.
enum Shows<P> {
    /// Nothing: its pixels come back when it is done.
    WhenDrawn,
    /// Show it. The window's commands run after the frame's.
    Now(P),
    /// It does already.
    Taken,
}

impl<J, P, E> Default for Slots<J, P, E> {
    fn default() -> Self {
        Self {
            gpu: std::array::from_fn(|_| GpuSlot::Idle),
            queued: None,
            reserved: [None; RESERVED],
            fault: None,
            window: WindowTurn::default(),
            cost: None,
            drawn: None,
            finished: 0,
            stopped: false,
        }
    }
}

impl<J, P, E> Slots<J, P, E> {
    fn submit(&mut self, serial: u64, job: J) -> (SubmitOutcome, Option<J>) {
        let replaced = self.queued.replace(Queued {
            serial,
            during: self.window.begun,
            job,
        });
        replaced.map_or((SubmitOutcome::Queued, None), |old| {
            (
                SubmitOutcome::Replaced {
                    dropped_serial: old.serial,
                },
                Some(old.job),
            )
        })
    }

    /// A census of the slots, for telemetry. Cheap: four enum discriminants.
    fn occupancy(&self) -> Occupancy {
        let mut census = Occupancy {
            startable: self.startable_slot().is_some(),
            reserved: self.reserved.iter().flatten().count() as u8,
            ..Occupancy::default()
        };
        for slot in &self.gpu {
            match slot {
                GpuSlot::Idle => census.idle += 1,
                GpuSlot::Encoding { .. } | GpuSlot::Drawing { .. } => census.rendering += 1,
                GpuSlot::Ready { .. } => census.ready += 1,
            }
        }
        census
    }

    /// The slot a new frame would be rendered into: one with no frame in it,
    /// that the window no longer reads.
    ///
    /// Never one whose frame is still to be shown, however many wait behind
    /// it. Recycling the newest finished frame because the worker had more to
    /// do once cost 15 finished frames across a 163 ms freeze.
    fn startable_slot(&self) -> Option<usize> {
        (0..PRESENTATION_SLOTS).find(|index| {
            matches!(self.gpu[*index], GpuSlot::Idle) && !self.reserved.contains(&Some(*index))
        })
    }

    /// Asks [`Self::startable_slot`] rather than restating its rule. A second
    /// opinion here does not produce a wrong frame — it produces a worker that
    /// spins on a queue it will not be allowed to begin, which is a live-lock
    /// with no stack trace and no failing assertion.
    fn can_begin(&self) -> bool {
        self.queued.is_some() && self.startable_slot().is_some()
    }

    /// When the GPU is done with what it has and with the frame being
    /// encoded, by what frames lately cost.
    fn gpu_free_at(&self, cost: FrameCost, now: Instant) -> Instant {
        let mut frames: Vec<(u64, Instant)> = self
            .gpu
            .iter()
            .filter_map(|slot| match slot {
                GpuSlot::Encoding { serial } => Some((*serial, now)),
                GpuSlot::Drawing { serial, since, .. } => Some((*serial, *since)),
                GpuSlot::Idle | GpuSlot::Ready { .. } => None,
            })
            .collect();
        frames.sort_unstable();
        // A frame that is late is not finished before now.
        frames.into_iter().fold(cost.free, |free, (_, had_it)| {
            (free.max(had_it) + cost.gpu).max(now)
        })
    }

    /// Whether to start a frame now, for a window that asks again in
    /// `window`. `None`: start it.
    ///
    /// Frames on one queue run in turn, so one started behind another does
    /// not finish sooner for being early: it only reads older inputs, and
    /// puts more in front of the window's own frames. But one started after
    /// the GPU ran out of work left it idle, for most of a refresh on a GPU
    /// that takes a little longer than one. So a frame starts at the last of
    /// the window's frames at which the GPU still has work: when it will be
    /// free before the window asks again and that frame is encoded.
    ///
    /// Unless that makes the window late: its next frame runs behind this
    /// one. A frame that can be drawn without doing so waits until it can. One
    /// that is longer than the window has to spare makes a window frame late
    /// whenever it starts, and does not wait for that.
    fn wait(&self, now: Instant, window: Duration) -> Option<Wait> {
        if self.queued.is_some() || self.startable_slot().is_none() {
            return Some(Wait::Window);
        }
        let mut unshown = 0;
        let mut encoding = false;
        for slot in &self.gpu {
            match slot {
                GpuSlot::Ready { .. }
                | GpuSlot::Drawing {
                    shows: Shows::Now(_),
                    ..
                } => return Some(Wait::Window),
                GpuSlot::Encoding { .. } => {
                    unshown += 1;
                    encoding = true;
                }
                GpuSlot::Drawing {
                    shows: Shows::WhenDrawn,
                    ..
                } => unshown += 1,
                GpuSlot::Idle
                | GpuSlot::Drawing {
                    shows: Shows::Taken,
                    ..
                } => {}
            }
        }
        if unshown > 1 {
            return Some(Wait::Window);
        }
        let busy = self
            .gpu
            .iter()
            .any(|slot| matches!(slot, GpuSlot::Encoding { .. } | GpuSlot::Drawing { .. }));
        if !busy {
            return None;
        }
        let Some(cost) = self.cost else {
            return Some(Wait::Gpu);
        };
        if encoding && cost.encode >= window {
            return Some(Wait::Renderer);
        }
        let free = self.gpu_free_at(cost, now);
        let next = now + window;
        if free >= next + cost.encode {
            return Some(Wait::Gpu);
        }
        // The window's next frame runs after this one, and has until the
        // frame after that to be done.
        let spare = window.max(UNSEEN);
        let done = free.max(now + cost.encode) + cost.gpu;
        (cost.gpu <= window + spare && done > next + spare).then_some(Wait::Gpu)
    }

    /// Whether a frame is on its way that has not been taken.
    fn owes(&self) -> bool {
        self.queued.is_some()
            || self.fault.is_some()
            || self.gpu.iter().any(|slot| {
                !matches!(
                    slot,
                    GpuSlot::Idle
                        | GpuSlot::Drawing {
                            shows: Shows::Taken,
                            ..
                        }
                )
            })
    }

    /// The frame that waited, and the slot it is drawn into.
    fn begin(&mut self) -> Option<(usize, Queued<J>)> {
        let slot = self.startable_slot()?;
        let next = self.queued.take()?;
        self.gpu[slot] = GpuSlot::Encoding {
            serial: next.serial,
        };
        Some((slot, next))
    }

    /// The window builds a frame of its own. The one before is on the queue.
    fn window_draws(&mut self) {
        self.window.queued = self.window.begun;
        self.window.begun += 1;
    }

    /// That frame is on the queue.
    fn window_drew(&mut self) {
        self.window.queued = self.window.begun;
    }

    /// Whether a frame submitted `during` one of the window's may go on the
    /// queue. Always, once nobody is left to announce the window's.
    fn may_go(&self, during: u64) -> bool {
        self.stopped || self.window.queued >= during
    }

    /// The frame's commands are on the GPU's queue. `picture` is what the
    /// window can show of it from here on, if it need not wait for the end.
    fn drawing(&mut self, slot: usize, since: Instant, picture: Option<P>) {
        let GpuSlot::Encoding { serial } = self.gpu[slot] else {
            panic!("a frame reaches the GPU from the worker");
        };
        self.gpu[slot] = GpuSlot::Drawing {
            serial,
            since,
            shows: picture.map_or(Shows::WhenDrawn, Shows::Now),
        };
    }

    /// The GPU has finished the frame. Hands `picture` back when the window
    /// had it already.
    fn finish(
        &mut self,
        slot: usize,
        picture: P,
        finished: Instant,
        drawn: DrawnFrame,
    ) -> Option<P> {
        let drawing = std::mem::replace(&mut self.gpu[slot], GpuSlot::Idle);
        let GpuSlot::Drawing { serial, shows, .. } = drawing else {
            panic!("a finished frame was on the GPU");
        };
        self.finished += 1;
        self.cost = Some(FrameCost::after(
            self.cost,
            FrameCost {
                gpu: drawn.gpu,
                encode: drawn.encode,
                free: finished,
            },
        ));
        self.drawn = Some(drawn);
        if matches!(shows, Shows::Taken) {
            return Some(picture);
        }
        self.gpu[slot] = GpuSlot::Ready { serial, picture };
        None
    }

    /// The frame in `slot` will never be finished. One that was not taken is
    /// not there to be taken either: `fault` is what the caller hears.
    fn lose(&mut self, slot: usize, fault: E) {
        self.gpu[slot] = GpuSlot::Idle;
        self.fault = Some(fault);
    }

    /// The thread that would have finished what is in flight is gone, and with
    /// it the frame that waited. Whether a frame was on its way. A new worker
    /// draws into targets of its own, so the slots are free to it.
    fn worker_died(&mut self) -> bool {
        self.queued = None;
        let mut owed = false;
        for slot in &mut self.gpu {
            if matches!(slot, GpuSlot::Encoding { .. } | GpuSlot::Drawing { .. }) {
                *slot = GpuSlot::Idle;
                owed = true;
            }
        }
        owed
    }

    /// The oldest frame not yet taken, once it can be shown; a fault before
    /// any frame. A frame that cannot be shown yet holds back the ones after
    /// it, which would otherwise be shown out of order.
    fn take(&mut self) -> Option<Result<P, E>> {
        if let Some(fault) = self.fault.take() {
            return Some(Err(fault));
        }
        let (_, next) = self
            .gpu
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| match slot {
                GpuSlot::Encoding { serial }
                | GpuSlot::Ready { serial, .. }
                | GpuSlot::Drawing {
                    serial,
                    shows: Shows::WhenDrawn | Shows::Now(_),
                    ..
                } => Some((*serial, index)),
                GpuSlot::Idle
                | GpuSlot::Drawing {
                    shows: Shows::Taken,
                    ..
                } => None,
            })
            .min()?;
        let picture = match std::mem::replace(&mut self.gpu[next], GpuSlot::Idle) {
            GpuSlot::Ready { picture, .. } => picture,
            GpuSlot::Drawing {
                serial,
                since,
                shows: Shows::Now(picture),
            } => {
                self.gpu[next] = GpuSlot::Drawing {
                    serial,
                    since,
                    shows: Shows::Taken,
                };
                picture
            }
            pending => {
                self.gpu[next] = pending;
                return None;
            }
        };
        self.reserved.rotate_right(1);
        self.reserved[0] = Some(next);
        Some(Ok(picture))
    }
}

impl AsyncViewport {
    #[must_use]
    pub fn new() -> Self {
        let shared = Arc::new(Shared::new());
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("luma-render".into())
            .spawn(move || supervised_worker(&worker))
            .expect("renderer worker thread must start");
        Self {
            shared,
            next_serial: 0,
            subframes: LIVE_SUBFRAMES,
            range: DisplayRange::Sdr,
            pacing: Mutex::new(Pacing::default()),
        }
    }

    /// Trade image quality for frame time. Applied to subsequently submitted
    /// frames and clamped to at least one sample.
    pub fn set_subframes(&mut self, subframes: u32) {
        self.subframes = subframes.max(1);
    }

    /// Present subsequently submitted frames for a display in `range`. The
    /// window compositor decides this, not the scene.
    pub fn set_display_range(&mut self, range: DisplayRange) {
        self.range = range;
    }

    pub fn submit(&mut self, frame: Frame, width: u32, height: u32) -> SubmitOutcome {
        self.submit_numbered(frame, width, height).1
    }

    /// Editor hit-test snapshots use this to stay paired with
    /// the exact pixels that eventually reach the screen.
    pub fn submit_numbered(
        &mut self,
        frame: Frame,
        width: u32,
        height: u32,
    ) -> (u64, SubmitOutcome, Occupancy) {
        self.next_serial = self.next_serial.wrapping_add(1);
        let serial = self.next_serial;
        let mut slots = self.shared.slots();
        let (outcome, displaced) = slots.submit(
            serial,
            FrameRequest {
                frame,
                width: width.max(1),
                height: height.max(1),
                subframes: self.subframes,
                range: self.range,
                submitted: Instant::now(),
            },
        );
        // Read under the same lock as the submission, so the census describes
        // the pipeline this frame actually joined rather than one a microsecond
        // of worker progress later.
        let occupancy = slots.occupancy();
        drop(slots);
        drop(displaced);
        self.shared.work.notify_one();
        (serial, outcome, occupancy)
    }

    /// The window begins a frame of its own, and says [`Self::window_drew`]
    /// when that frame's commands are on the queue: a stage frame submitted in
    /// between goes on the queue after them. A window that never announces its
    /// frames has none waited for.
    pub fn window_draws(&self) {
        self.shared.slots().window_draws();
        self.shared.work.notify_one();
    }

    pub fn window_drew(&self) {
        self.shared.slots().window_drew();
        self.shared.work.notify_one();
    }

    /// Whether a frame submitted now is worth starting, for a window that
    /// asks again in `window`: `None` when it is. Take what there is to take
    /// first.
    #[must_use]
    pub fn wait(&self, window: Duration) -> (Option<Wait>, Occupancy) {
        let slots = self.shared.slots();
        (slots.wait(Instant::now(), window), slots.occupancy())
    }

    #[must_use]
    pub fn occupancy(&self) -> Occupancy {
        self.shared.slots().occupancy()
    }

    /// Whether a submitted frame has not been taken yet.
    #[must_use]
    pub fn owes(&self) -> bool {
        self.shared.slots().owes()
    }

    /// The next frame to show, or why the renderer stopped; `None` when there
    /// is nothing newer than the last frame taken.
    ///
    /// This is the presentation seam, so it is also where the frame is timed
    /// against its predecessor — see [`Pacing`]. A failed frame is not paced:
    /// an error is not a picture, and spacing one against the last good frame
    /// would report an interval no viewer experienced.
    #[must_use]
    pub fn take_next(&self) -> Option<anyhow::Result<AsyncPresentation>> {
        let (taken, drawn) = {
            let mut slots = self.shared.slots();
            (slots.take()?, slots.drawn.clone())
        };
        Some(taken.map(|mut presentation| {
            tell(StageMoment::Taken {
                serial: presentation.serial,
                asked: presentation.asked,
            });
            presentation.drawn = drawn;
            presentation.since_previous = self
                .pacing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .record();
            presentation
        }))
    }

    /// Frames the GPU has finished, and how long the last one took it from
    /// its submission. Read this against the slot census. A stall in which the
    /// count does not move is the GPU not signalling; one in which it climbs
    /// is the window not showing what is there.
    #[must_use]
    pub fn finished(&self) -> (u64, Duration) {
        let slots = self.shared.slots();
        let last = slots.drawn.as_ref().and_then(|drawn| drawn.until_signalled);
        (slots.finished, last.unwrap_or_default())
    }

    /// The compositor declares a deliberate pause in presentation: the next
    /// presented frame starts a new stream instead of being spaced against
    /// the frame before the pause.
    ///
    /// A chosen gap is not an interval any viewer experienced — pacing it
    /// would report a stall, and fire everything downstream that watches for
    /// one, for a stage that was resting on purpose. Deciding *when* to pause
    /// stays the compositor's job (see the module doc); this only keeps the
    /// measurement honest about it.
    pub fn rest(&self) {
        self.pacing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .previous = None;
    }

    /// Always available and independent of adapter timestamp support, which is
    /// why it is the metric to look at first: it says whether there is a
    /// problem, and [`DrawnFrame`] says whose.
    #[must_use]
    pub fn pacing(&self) -> Option<MetricSummary> {
        self.pacing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .summary()
    }

    #[must_use]
    pub fn delivered(&self) -> u64 {
        self.pacing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .delivered()
    }
}

impl Default for AsyncViewport {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncViewport {
    /// A worker still tearing down its GPU objects while the process exits
    /// crashes in the driver.
    pub fn close(self, wait: Duration) -> bool {
        let shared = Arc::clone(&self.shared);
        drop(self);
        let until = Instant::now() + wait;
        while Arc::strong_count(&shared) > 1 {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }
}

impl Drop for AsyncViewport {
    fn drop(&mut self) {
        self.shared.slots().stopped = true;
        // Deliberately do not join: a GPU frame already in flight must not
        // turn closing a tab into a UI-thread wait.
        self.shared.work.notify_one();
    }
}

/// The worker owns a GPU device, and the ways it can die are not all in this
/// crate's control: a wgpu validation error, a lost device, a driver fault and
/// an ordinary bug all arrive as a panic on this thread. Without supervision
/// that panic is *silent* — the thread disappears, `take_next` returns `None`
/// for ever, and the stage goes on painting its last good frame while the UI
/// stays responsive. The picture freezes and nothing anywhere says why.
///
/// So a panic here is turned into two things it can be acted on as: an error
/// delivered to whoever is waiting for a frame, so the screen can say the
/// renderer failed instead of lying with a stale image, and a fresh renderer.
///
/// What a restart deliberately does *not* rebuild is the device: [`Gpu`] is
/// process-wide and lives outside this thread's blast radius, so re-entering
/// `render_worker` costs one set of shadow atlases and no shader compilation.
/// A device that is genuinely gone is a different event with a different
/// remedy — see [`Gpu::shared`].
fn supervised_worker(shared: &Shared<FrameRequest, AsyncPresentation, anyhow::Error>) {
    supervise(shared, render_worker);
}

/// Split out only so the give-up branch can be driven from a test. It is the
/// least reachable branch in this file and the most expensive one to get wrong
/// — it runs exactly when the renderer is permanently broken, which is when the
/// user most needs to be told — and a GPU-owning worker gives a test no seam to
/// reach it through.
fn supervise<J, P>(
    shared: &Shared<J, P, anyhow::Error>,
    worker: impl Fn(&Shared<J, P, anyhow::Error>),
) {
    // Bounded: a renderer that dies immediately and for ever would otherwise
    // spin here rebuilding devices. After this many consecutive failures the
    // stage keeps the last error rather than flickering between it and a
    // doomed restart.
    const RESTARTS: usize = 3;
    for attempt in 0..=RESTARTS {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            worker(shared);
        }));
        let Err(payload) = outcome else {
            return;
        };
        let reason = panic_reason(&payload);
        // Deliberately stderr and not a logging facade: this is the line that
        // has to reach a terminal a user is looking at, and it is the whole
        // difference between "it froze" and a diagnosis.
        eprintln!(
            "luma-render worker panicked ({}/{RESTARTS}): {reason}",
            attempt + 1
        );
        let mut slots = shared.slots();
        if slots.stopped {
            return;
        }
        // With nothing in flight a worker that comes back owes the caller
        // nothing: an error over a good picture would be a lie. One that does
        // not come back is reported whatever was in flight, for a worker that
        // dies on entry never has anything in flight to say it with.
        let owed = slots.worker_died();
        if owed || attempt == RESTARTS {
            // Not "restarting": the worker may, but the stage holds this until
            // the pane is reopened.
            slots.fault = Some(anyhow::anyhow!(
                "the renderer stopped and this view will not resume \
                 until it is reopened: {reason}"
            ));
        }
    }
}

pub(crate) fn panic_reason(payload: &Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|reason| (*reason).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panicked with a non-string payload".to_string())
}

/// A profiled frame carries a second command submission — the query resolve,
/// which cannot ride in the frame's own buffer and stay honest (see
/// `PendingProfile`). On the shared-surface path that extra work lands inside
/// the queue-wide drain every frame already waits on, so profiling *every*
/// frame roughly halves delivery. One in sixteen is enough to watch a trend
/// and cheap enough to leave on.
const PROFILE_EVERY: u64 = 16;

/// A frame on the GPU.
struct InFlight {
    serial: u64,
    asked: Instant,
    /// When its commands were on the queue.
    since: Instant,
    pending: PendingFrame,
}

fn presentation(
    serial: u64,
    asked: Instant,
    facts: FrameFacts,
    image: Presented,
) -> AsyncPresentation {
    AsyncPresentation {
        serial,
        asked,
        width: facts.width,
        height: facts.height,
        image,
        shadows: facts.shadows,
        clusters: facts.clusters,
        queued: facts.queued,
        cpu: facts.cpu,
        // Both are the hand-over's to say.
        since_previous: None,
        drawn: None,
    }
}

fn render_worker(shared: &Shared<FrameRequest, AsyncPresentation, anyhow::Error>) {
    // The frame-stats panel should show honest GPU time where the adapter can provide it,
    // without making timestamp support a requirement for opening a viewport.
    // Both arms borrow the same process-wide device, so the fallback costs a
    // second set of query buffers rather than a second device.
    let mut renderer = Gpu::shared()
        .map(|gpu| Renderer::profiling_on(Arc::clone(&gpu)).unwrap_or_else(|_| Renderer::on(gpu)))
        .map(|mut renderer| {
            renderer.set_live_bounce(true);
            renderer
        })
        .map_err(|error| error.to_string());
    let mut pending: [Option<InFlight>; PRESENTATION_SLOTS] = std::array::from_fn(|_| None);
    // Timestamp queries use a single ordered measurement stream. Ordinary
    // frames continue to occupy the remaining presentation slots around it.
    let mut profile_slot = None;
    let mut submitted = 0_u64;
    // Outlives the frame it was measured on, per `DrawnFrame::profiled`.
    let mut profiled = None;
    // When the GPU finished the frame before, for `DrawnFrame::gpu`.
    let mut gpu_free: Option<Instant> = None;
    loop {
        let next = {
            let mut slots = shared.slots();
            if slots.stopped {
                return;
            }
            slots.begin()
        };
        if let Some((
            slot,
            Queued {
                serial,
                during,
                job: request,
            },
        )) = next
        {
            submitted += 1;
            let measure = profile_slot.is_none() && submitted.is_multiple_of(PROFILE_EVERY);
            match &mut renderer {
                Ok(renderer) => {
                    // A device of its own has a queue of its own.
                    let adopted = renderer.gpu().is_adopted();
                    let frame = renderer.submit_live(
                        &request.frame,
                        request.width,
                        request.height,
                        request.subframes,
                        request.range,
                        slot,
                        measure,
                        request.submitted.elapsed(),
                        &|| {
                            if adopted {
                                shared.wait_turn(during);
                            }
                        },
                    );
                    if measure {
                        profile_slot = Some(slot);
                    }
                    let (asked, since) = (request.submitted, Instant::now());
                    let picture = frame
                        .shared()
                        .map(|image| presentation(serial, asked, frame.facts, image));
                    shared.slots().drawing(slot, since, picture);
                    pending[slot] = Some(InFlight {
                        serial,
                        asked,
                        since,
                        pending: frame,
                    });
                }
                Err(error) => shared.slots().lose(slot, anyhow::anyhow!(error.clone())),
            }
        }

        if let Ok(renderer) = &renderer {
            if let Err(error) = renderer.poll_live() {
                let message = error.to_string();
                for (slot, in_flight) in pending.iter_mut().enumerate() {
                    if in_flight.take().is_some() {
                        shared.slots().lose(slot, anyhow::anyhow!(message.clone()));
                    }
                }
                profile_slot = None;
            }
        }

        for (slot, in_flight) in pending.iter_mut().enumerate() {
            let completed = match in_flight.as_mut() {
                Some(frame) => frame.pending.try_complete(),
                None => continue,
            };
            if matches!(completed, Ok(None)) {
                continue;
            }
            let InFlight {
                serial,
                asked,
                since,
                ..
            } = in_flight.take().expect("it just answered");
            if profile_slot == Some(slot) {
                profile_slot = None;
            }
            let frame = match completed {
                Ok(frame) => frame.expect("one still in flight went on above"),
                Err(error) => {
                    shared.slots().lose(slot, error);
                    continue;
                }
            };
            if let Some(timings) = frame.profile {
                if let Some(watch) = TIMINGS_WATCH.get() {
                    watch(&timings);
                }
                profiled = Some((serial, timings));
            }
            let begun = Instant::now()
                .checked_sub(frame.draw_time)
                .unwrap_or_else(Instant::now);
            let finished = begun + frame.until_signalled.unwrap_or(frame.draw_time);
            let had_it = gpu_free.map_or(since, |free| free.max(since));
            gpu_free = Some(finished);
            tell(StageMoment::Drawn);
            let shown = shared.slots().finish(
                slot,
                presentation(serial, asked, frame.facts, frame.image),
                finished,
                DrawnFrame {
                    serial,
                    draw_time: frame.draw_time,
                    until_signalled: frame.until_signalled,
                    until_noticed: frame.until_noticed,
                    gpu: finished.saturating_duration_since(had_it),
                    encode: frame.facts.cpu.total,
                    profiled: profiled.clone(),
                },
            );
            // Pixel storage can be large. Release it once the state lock is
            // gone so UI submission/take cannot wait on its deallocation.
            drop(shown);
        }

        let slots = shared.slots();
        if slots.stopped {
            return;
        }
        if slots.can_begin() {
            continue;
        }
        if pending.iter().any(Option::is_some) {
            let (guard, _) = shared
                .work
                .wait_timeout(slots, Duration::from_millis(1))
                .unwrap_or_else(PoisonError::into_inner);
            drop(guard);
        } else {
            drop(
                shared
                    .work
                    .wait(slots)
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
    }
}

#[cfg(test)]
fn drawn(serial: u64, gpu: Duration, encode: Duration) -> DrawnFrame {
    DrawnFrame {
        serial,
        draw_time: encode + gpu,
        until_signalled: None,
        until_noticed: None,
        gpu,
        encode,
        profiled: None,
    }
}

#[cfg(test)]
mod supervision {
    use super::*;

    fn shared() -> Shared<(), u64, anyhow::Error> {
        Shared::new()
    }

    fn heard(shared: &Shared<(), u64, anyhow::Error>) -> Option<Result<u64, String>> {
        let taken = shared.slots().take();
        taken.map(|taken| taken.map_err(|error| error.to_string()))
    }

    /// Everything a slot can hold, by number.
    const SHAPES: usize = 6;

    fn shape(code: usize, serial: u64, since: Instant) -> GpuSlot<u64> {
        let drawing = |shows| GpuSlot::Drawing {
            serial,
            since,
            shows,
        };
        match code {
            0 => GpuSlot::Idle,
            1 => GpuSlot::Encoding { serial },
            2 => drawing(Shows::WhenDrawn),
            3 => drawing(Shows::Now(serial)),
            4 => drawing(Shows::Taken),
            _ => GpuSlot::Ready {
                serial,
                picture: serial,
            },
        }
    }

    /// If the renderer died with any frame on its way, the thread that would
    /// have finished it is gone, and a caller that is not told keeps painting
    /// its last good frame for ever. So this enumerates every census — each
    /// slot in each state, with and without an earlier fault nobody has heard
    /// yet — and asks the one question the panic path exists to answer.
    ///
    /// With nothing on its way a worker that comes back owes nothing, and must
    /// not take away what is there: an error over a good picture would be a
    /// lie. One that gives up is heard whatever there was, over any picture
    /// and any older fault, and no slot the window reads becomes one to draw
    /// into.
    #[test]
    fn a_dead_worker_is_heard_whatever_the_slots_were_holding() {
        let since = Instant::now();
        for code in 0..SHAPES.pow(PRESENTATION_SLOTS as u32) {
            let shapes: [usize; PRESENTATION_SLOTS] =
                std::array::from_fn(|slot| code / SHAPES.pow(slot as u32) % SHAPES);
            let on_its_way = shapes.iter().any(|shape| (1..=4).contains(shape));
            let ready = shapes.iter().position(|shape| *shape == 5);
            for earlier in [false, true] {
                for gives_up in [false, true] {
                    let shared = shared();
                    {
                        let mut slots = shared.slots();
                        for (slot, code) in shapes.iter().enumerate() {
                            slots.gpu[slot] = shape(*code, slot as u64 + 1, since);
                        }
                        slots.fault = earlier.then(|| anyhow::anyhow!("an earlier fault"));
                        slots.reserved[0] = shapes.iter().position(|shape| *shape == 4);
                    }
                    let runs = std::cell::Cell::new(0);
                    supervise(&shared, |_| {
                        runs.set(runs.get() + 1);
                        assert!(!gives_up && runs.get() > 1, "device lost");
                    });
                    let census = format!("{shapes:?}, earlier {earlier}, gives up {gives_up}");
                    {
                        let slots = shared.slots();
                        let reserved = slots.reserved[0];
                        assert!(
                            reserved.is_none() || slots.startable_slot() != reserved,
                            "the slot on screen would be drawn into: {census}"
                        );
                    }
                    match heard(&shared) {
                        Some(Err(said)) if on_its_way || gives_up => {
                            assert!(said.contains("device lost"), "{said}: {census}");
                            assert!(said.contains("reopened"), "{said}: {census}");
                        }
                        Some(Err(said)) => {
                            assert!(earlier, "{said}: {census}");
                            assert_eq!(said, "an earlier fault", "{census}");
                        }
                        Some(Ok(picture)) => {
                            assert!(!on_its_way && !gives_up && !earlier, "{census}");
                            assert_eq!(Some(picture as usize - 1), ready, "{census}");
                        }
                        None => {
                            assert!(!on_its_way && !gives_up, "died silently: {census}");
                            assert!(!earlier && ready.is_none(), "lost a frame: {census}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_panic_reason_survives_both_payload_shapes() {
        let str_payload: Box<dyn std::any::Any + Send> = Box::new("index out of bounds");
        let string_payload: Box<dyn std::any::Any + Send> = Box::new(String::from("device lost"));
        let odd_payload: Box<dyn std::any::Any + Send> = Box::new(7_u32);
        assert_eq!(panic_reason(&str_payload), "index out of bounds");
        assert_eq!(panic_reason(&string_payload), "device lost");
        assert!(panic_reason(&odd_payload).contains("non-string"));
    }

    /// The frame that waited went with the thread that would have drawn it,
    /// and the next one is drawn by the worker that comes back.
    #[test]
    fn a_restarted_worker_starts_from_free_slots() {
        let shared = shared();
        {
            let mut slots = shared.slots();
            slots.submit(1, ());
            slots.begin().expect("a free slot");
            slots.submit(2, ());
        }
        let runs = std::cell::Cell::new(0);
        supervise(&shared, |shared| {
            runs.set(runs.get() + 1);
            assert!(runs.get() > 1, "a transient fault");
            let mut slots = shared.slots();
            assert!(slots.begin().is_none(), "nothing waits any more");
            assert_eq!(slots.occupancy().idle as usize, PRESENTATION_SLOTS);
        });
        assert_eq!(runs.get(), 2, "it panicked once and then ran clean");
        assert!(matches!(heard(&shared), Some(Err(_))));
        assert_eq!(heard(&shared), None, "said once");
    }

    /// Dying is not reported into a viewport the UI has already torn down, and
    /// nothing is restarted for it.
    #[test]
    fn a_stopped_viewport_is_told_nothing_and_not_restarted() {
        let shared = shared();
        shared.slots().stopped = true;
        let runs = std::cell::Cell::new(0);
        supervise(&shared, |_| {
            runs.set(runs.get() + 1);
            panic!("device lost");
        });
        assert_eq!(runs.get(), 1);
        assert_eq!(heard(&shared), None);
    }

    /// One frame's own failure is heard too, and does not hold back the rest.
    #[test]
    fn a_lost_frame_is_heard_and_leaves_its_slot_free() {
        let shared = shared();
        let mut slots = shared.slots();
        slots.submit(1, ());
        let (slot, _) = slots.begin().expect("a free slot");
        slots.lose(slot, anyhow::anyhow!("out of memory"));
        assert_eq!(slots.startable_slot(), Some(slot));
        drop(slots);
        assert_eq!(heard(&shared), Some(Err("out of memory".into())));
        assert_eq!(heard(&shared), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Ring = Slots<u64, u64, &'static str>;

    const MS: Duration = Duration::from_millis(1);

    /// The frame that waited reaches the GPU. `shared`: its picture can be
    /// shown from then on.
    fn start(slots: &mut Ring, at: Instant, shared: bool) -> usize {
        let (slot, next) = slots.begin().expect("a free slot");
        slots.drawing(slot, at, shared.then_some(next.serial));
        slot
    }

    fn finish(slots: &mut Ring, slot: usize, at: Instant) {
        let GpuSlot::Drawing { serial, .. } = slots.gpu[slot] else {
            panic!("only a frame on the GPU finishes");
        };
        slots.finish(slot, serial, at, drawn(serial, MS, MS));
    }

    /// Where the frame is a texture on the window's device, its commands are
    /// ahead of the window's; where it comes back over the CPU, it is not
    /// there before it is done.
    #[test]
    fn a_shared_frame_is_shown_while_it_is_drawn_and_a_read_back_one_after() {
        let now = Instant::now();
        for shared in [true, false] {
            let mut slots = Ring::default();
            slots.submit(1, 1);
            assert_eq!(slots.take(), None, "it waits for the worker");
            let (slot, _) = slots.begin().expect("a free slot");
            assert_eq!(slots.take(), None, "nothing of it is on the GPU");
            slots.drawing(slot, now, shared.then_some(1));
            assert_eq!(slots.take(), shared.then_some(Ok(1)));
            finish(&mut slots, slot, now);
            assert_eq!(slots.take(), (!shared).then_some(Ok(1)));
            assert_eq!(slots.take(), None, "shown once");
            assert!(!slots.owes());
        }
    }

    #[test]
    fn a_waiting_frame_is_replaced_and_the_submitter_never_waits() {
        let mut slots = Ring::default();
        assert_eq!(slots.submit(1, 10).0, SubmitOutcome::Queued);
        assert_eq!(
            slots.submit(2, 20),
            (SubmitOutcome::Replaced { dropped_serial: 1 }, Some(10))
        );
        let (_, next) = slots.begin().expect("a free slot");
        assert_eq!((next.serial, next.job), (2, 20));
        for serial in 3..=PRESENTATION_SLOTS as u64 + 1 {
            slots.submit(serial, serial);
            assert!(slots.begin().is_some(), "a free slot while the ring fills");
        }
        slots.submit(98, 98);
        assert!(slots.begin().is_none(), "every slot is being drawn into");
        assert_eq!(
            slots.submit(99, 99).1,
            Some(98),
            "the one that waits gives way, not the submitter"
        );
    }

    /// The invariant a shared surface depends on: a frame that reached the
    /// screen, and the [`RESERVED`] - 1 before it, are not drawn over — because
    /// the window's command buffers may still be sampling them.
    #[test]
    fn presented_slots_stay_reserved_for_three_generations() {
        let now = Instant::now();
        let mut slots = Ring::default();
        let mut shown = Vec::new();
        for serial in 1..=12 {
            slots.submit(serial, serial);
            let slot = start(&mut slots, now, true);
            let held = &shown[shown.len().saturating_sub(RESERVED)..];
            assert!(!held.contains(&slot), "drawn over slot {slot}: {shown:?}");
            assert_eq!(slots.take(), Some(Ok(serial)));
            finish(&mut slots, slot, now);
            shown.push(slot);
        }
        shown.sort_unstable();
        shown.dedup();
        assert!(shown.len() > RESERVED, "a slot does come free again");
    }

    /// The window's own frame goes on the queue before a stage frame that was
    /// submitted while it was built.
    #[test]
    fn a_stage_frame_waits_for_the_window_frame_it_was_submitted_in() {
        let mut slots = Ring::default();
        slots.submit(1, 1);
        let during = slots.begin().expect("a free slot").1.during;
        assert!(slots.may_go(during), "a window that says nothing");

        slots.window_draws();
        slots.submit(2, 2);
        let during = slots.begin().expect("a free slot").1.during;
        assert!(!slots.may_go(during));
        slots.window_drew();
        assert!(slots.may_go(during));

        slots.window_draws();
        assert!(slots.may_go(during), "it waits for no later one");
        slots.submit(3, 3);
        let during = slots.begin().expect("a free slot").1.during;
        assert!(!slots.may_go(during));
        slots.window_draws();
        assert!(slots.may_go(during), "the next one follows it on the queue");

        slots.submit(4, 4);
        let during = slots.begin().expect("a free slot").1.during;
        slots.stopped = true;
        assert!(slots.may_go(during), "closing waits for nobody");
    }

    /// Hand-written interleavings pin the ones someone thought of, so this
    /// enumerates the rest: a breadth-first search over every order of submit,
    /// begin, reach the GPU, finish and take, for both kinds of frame, with
    /// serials collapsed to their rank so the space is finite.
    ///
    /// - **Shown once, in order.** What was taken is what was begun, from the
    ///   first on, with nothing left out.
    /// - **Safety.** A slot the window reads is never one to draw into.
    /// - **Progress.** Whenever work waits and nothing can start, a frame is
    ///   on its way or there to be taken. Without either the worker would park
    ///   for ever holding a descriptor.
    /// - **Agreement.** `can_begin` and `begin` answer the same question, or
    ///   the worker spins on a queue it will not be allowed to start.
    #[test]
    fn every_frame_begun_is_shown_once_in_order_from_every_reachable_census() {
        use std::collections::{HashSet, VecDeque};

        #[derive(Clone, Copy, Debug)]
        enum Step {
            Submit,
            Begin,
            Draw { slot: usize, shared: bool },
            Finish(usize),
            Take,
        }

        /// Slot states with serials replaced by their rank, which is all the
        /// rules read them for.
        type Key = (
            [(u8, usize); PRESENTATION_SLOTS],
            bool,
            [Option<usize>; RESERVED],
        );

        fn state(slot: &GpuSlot<u64>) -> (u8, u64) {
            match slot {
                GpuSlot::Idle => (0, 0),
                GpuSlot::Encoding { serial } => (1, *serial),
                GpuSlot::Drawing { serial, shows, .. } => match shows {
                    Shows::WhenDrawn => (2, *serial),
                    Shows::Now(_) => (3, *serial),
                    Shows::Taken => (4, *serial),
                },
                GpuSlot::Ready { serial, .. } => (5, *serial),
            }
        }

        fn key(slots: &Ring) -> Key {
            let mut serials: Vec<u64> = slots.gpu.iter().map(|slot| state(slot).1).collect();
            serials.sort_unstable();
            serials.dedup();
            let rank = |serial| serials.binary_search(&serial).expect("collected");
            let gpu = std::array::from_fn(|index| {
                let (kind, serial) = state(&slots.gpu[index]);
                (kind, rank(serial))
            });
            (gpu, slots.queued.is_some(), slots.reserved)
        }

        /// The ring after `history`, and the frames begun and taken on the way.
        fn replay(history: &[Step], now: Instant) -> (Ring, Vec<u64>, Vec<u64>) {
            let mut slots = Ring::default();
            let (mut next, mut begun, mut taken) = (0, Vec::new(), Vec::new());
            for step in history {
                match *step {
                    Step::Submit => {
                        next += 1;
                        slots.submit(next, next);
                    }
                    Step::Begin => {
                        let can = slots.can_begin();
                        let began = slots.begin();
                        assert_eq!(can, began.is_some(), "{history:?}");
                        begun.extend(began.map(|(_, frame)| frame.serial));
                    }
                    Step::Draw { slot, shared } => {
                        if let GpuSlot::Encoding { serial } = slots.gpu[slot] {
                            slots.drawing(slot, now, shared.then_some(serial));
                        }
                    }
                    Step::Finish(slot) => {
                        if matches!(slots.gpu[slot], GpuSlot::Drawing { .. }) {
                            finish(&mut slots, slot, now);
                        }
                    }
                    Step::Take => taken.extend(slots.take().map(|frame| frame.expect("no fault"))),
                }
            }
            (slots, begun, taken)
        }

        let now = Instant::now();
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([Vec::<Step>::new()]);
        seen.insert(key(&replay(&[], now).0));
        let mut full = false;
        while let Some(history) = queue.pop_front() {
            let (slots, begun, taken) = replay(&history, now);
            assert!(
                begun.starts_with(&taken),
                "began {begun:?}, showed {taken:?}: {history:?}"
            );
            if let Some(slot) = slots.startable_slot() {
                assert!(
                    !slots.reserved.contains(&Some(slot)),
                    "the slot on screen was offered for drawing: {history:?}"
                );
            }
            for slot in slots.reserved.iter().flatten() {
                assert!(
                    matches!(state(&slots.gpu[*slot]).0, 0 | 4),
                    "the slot on screen holds another frame: {history:?}"
                );
            }
            if slots.queued.is_some() && slots.startable_slot().is_none() {
                full = true;
                assert!(
                    slots.gpu.iter().any(|slot| !matches!(slot, GpuSlot::Idle)),
                    "wedged with work waiting: {history:?}"
                );
            }

            let mut steps = vec![Step::Submit, Step::Begin, Step::Take];
            for slot in 0..PRESENTATION_SLOTS {
                steps.push(Step::Finish(slot));
                steps.extend([true, false].map(|shared| Step::Draw { slot, shared }));
            }
            for step in steps {
                let mut next = history.clone();
                next.push(step);
                if seen.insert(key(&replay(&next, now).0)) {
                    queue.push_back(next);
                }
            }
        }
        assert!(full, "the search never filled the ring");
    }

    /// A window that asks for a frame every `window` and is never held up, a
    /// worker that encodes in `encode`, and a GPU that draws a stage frame in
    /// `gpu` and runs what it is given in turn.
    struct Stage {
        window: Duration,
        encode: Duration,
        gpu: Duration,
        shared: bool,
        /// Starts a frame only when the GPU has nothing to do.
        one_at_a_time: bool,
    }

    struct Run {
        begun: Vec<u64>,
        shown: Vec<u64>,
        /// The longest a window frame took from being asked for to being done.
        window_late: Duration,
        /// The most window frames in a row that showed no new stage frame.
        repeated: usize,
    }

    const TICKS: u32 = 600;

    impl Stage {
        fn run(&self) -> Run {
            let begin = Instant::now();
            let mut slots = Ring::default();
            let mut gpu_free = begin;
            // Slot, and when the GPU is done with it.
            let mut drawing: Vec<(usize, Instant)> = Vec::new();
            let (mut serial, mut repeats) = (0, 0);
            let mut run = Run {
                begun: Vec::new(),
                shown: Vec::new(),
                window_late: Duration::ZERO,
                repeated: 0,
            };
            for tick in 0..TICKS {
                let now = begin + self.window * tick;
                drawing.retain(|&(slot, done)| {
                    if done <= now {
                        let GpuSlot::Drawing { serial, .. } = slots.gpu[slot] else {
                            panic!("it was on the GPU");
                        };
                        slots.finish(slot, serial, done, drawn(serial, self.gpu, self.encode));
                    }
                    done > now
                });
                match slots.take() {
                    Some(frame) => {
                        run.shown.push(frame.expect("no fault"));
                        repeats = 0;
                    }
                    // The first frames have yet to come, and teach the rule
                    // what a frame costs.
                    None if tick > 60 => repeats += 1,
                    None => {}
                }
                run.repeated = run.repeated.max(repeats);
                let starts = if self.one_at_a_time {
                    drawing.is_empty()
                } else {
                    slots.wait(now, self.window).is_none()
                };
                // The window's own frame goes on the queue first.
                let window_done = gpu_free.max(now) + self.window / 20;
                gpu_free = window_done;
                if tick > 60 {
                    run.window_late = run.window_late.max(window_done - now);
                }
                if starts {
                    serial += 1;
                    slots.submit(serial, serial);
                    let had_it = now + self.encode;
                    run.begun.push(serial);
                    let slot = start(&mut slots, had_it, self.shared);
                    gpu_free = gpu_free.max(had_it) + self.gpu;
                    drawing.push((slot, gpu_free));
                }
            }
            run
        }
    }

    fn stages() -> impl Iterator<Item = Stage> {
        let window = Duration::from_micros(16_667);
        [2, 8, 14, 18, 20, 24, 28, 36, 40, 55, 90]
            .into_iter()
            .flat_map(move |gpu| {
                [true, false].map(|shared| Stage {
                    window,
                    encode: 2 * MS,
                    gpu: gpu * MS,
                    shared,
                    one_at_a_time: false,
                })
            })
    }

    #[test]
    fn every_frame_drawn_is_shown_whatever_a_frame_costs() {
        for stage in stages() {
            let run = stage.run();
            assert!(run.begun.starts_with(&run.shown), "{:?}", stage.gpu);
            // All but the ones still on their way when the run ends.
            assert!(run.begun.len() - run.shown.len() <= 2, "{:?}", stage.gpu);
        }
    }

    #[test]
    fn a_gpu_that_keeps_up_shows_a_new_frame_in_every_window_frame() {
        for stage in stages().filter(|stage| stage.gpu < stage.window * 3 / 4) {
            assert_eq!(stage.run().repeated, 0, "{:?}", stage.gpu);
        }
    }

    /// Started one at a time, a frame that takes a little longer than a
    /// refresh is shown every second one and leaves the GPU idle in between.
    #[test]
    fn a_slow_gpu_is_not_left_idle_between_frames() {
        let mut faster = 0;
        for stage in stages() {
            let rate = stage.run().shown.len();
            let one = Stage {
                one_at_a_time: true,
                ..stage
            };
            let alone = one.run().shown.len();
            assert!(rate + 1 >= alone, "{:?}: {rate} against {alone}", one.gpu);
            faster += usize::from(rate * 5 > alone * 6);
        }
        assert!(faster > 0, "no GPU gained a fifth by overlapping frames");
    }

    /// The window's frames run behind the stage's on the one queue. A stage
    /// frame that fits beside them does not make one late, but for the few
    /// window frames' own work that the rule does not count; and a longer one
    /// holds it up no longer than it takes itself.
    #[test]
    fn a_slow_stage_frame_holds_the_window_up_for_no_more_than_itself() {
        for stage in stages() {
            let run = stage.run();
            let fits = stage.gpu < stage.window * 7 / 4;
            let most = if fits {
                stage.window * 6 / 5
            } else {
                stage.gpu + stage.encode + stage.window * 6 / 5
            };
            assert!(
                run.window_late <= most,
                "{:?}: {:?} over {most:?}",
                stage.gpu,
                run.window_late
            );
        }
    }

    /// Until a frame has come home nothing says how long one takes, and the
    /// first builds every pipeline.
    #[test]
    fn frames_go_one_at_a_time_until_one_was_timed() {
        let now = Instant::now();
        let mut slots = Ring::default();
        let window = 16 * MS;
        assert_eq!(slots.wait(now, window), None);
        slots.submit(1, 1);
        assert_eq!(slots.wait(now, window), Some(Wait::Window), "one waits");
        let slot = start(&mut slots, now, true);
        assert_eq!(slots.wait(now, window), Some(Wait::Window), "take it first");
        assert_eq!(slots.take(), Some(Ok(1)));
        assert_eq!(slots.wait(now, window), Some(Wait::Gpu));
        finish(&mut slots, slot, now + 4 * MS);
        assert_eq!(slots.wait(now + 5 * MS, window), None);
    }

    /// A worker slower than the window would have one more frame wait behind
    /// the one it encodes, each time.
    #[test]
    fn a_worker_that_falls_behind_is_given_no_more() {
        let now = Instant::now();
        let mut slots = Ring::default();
        slots.submit(1, 1);
        let slot = start(&mut slots, now, true);
        assert_eq!(slots.take(), Some(Ok(1)));
        slots.finish(slot, 1, now, drawn(1, MS, 5 * MS));
        slots.submit(2, 2);
        slots.begin().expect("a free slot");
        assert_eq!(slots.wait(now, 4 * MS), Some(Wait::Renderer));
        assert_eq!(slots.wait(now, 12 * MS), None);
    }
}

#[cfg(test)]
// The window holds intervals verbatim, so the assertions below compare exactly
// the values that were stored. A tolerance would only blur the boundary the
// test is checking.
#[allow(clippy::float_cmp)]
mod pacing {
    use super::{Pacing, PACING_WINDOW};

    /// The first delivery has nothing to be spaced from, and saying "0 ms"
    /// there is not a harmless default — it is a perfect frame in the
    /// distribution that no one rendered.
    #[test]
    fn the_first_frame_has_no_interval_and_does_not_enter_the_distribution() {
        let mut pacing = Pacing::default();
        assert!(pacing.record().is_none());
        assert_eq!(pacing.delivered(), 1);
        assert!(
            pacing.summary().is_none(),
            "one frame is no interval at all"
        );
        assert!(pacing.record().is_some());
        assert!(pacing.summary().is_some());
    }

    /// The window is what makes this describe now rather than since-launch.
    #[test]
    fn the_window_forgets_intervals_older_than_its_length() {
        // A single catastrophic frame, then a long clean run that displaces it.
        let mut recent = [0.0; PACING_WINDOW];
        recent[0] = 900.0;
        let mut pacing = Pacing {
            previous: Some(std::time::Instant::now()),
            recent,
            next: 1,
            len: 1,
            ..Pacing::default()
        };
        assert_eq!(pacing.summary().expect("one interval").max_ms, 900.0);
        for _ in 0..PACING_WINDOW {
            pacing.record();
        }
        let summary = pacing.summary().expect("a full window");
        assert!(
            summary.max_ms < 900.0,
            "the stale hitch is still being reported: {summary:?}"
        );
        assert_eq!(pacing.delivered(), PACING_WINDOW as u64);
    }
}
