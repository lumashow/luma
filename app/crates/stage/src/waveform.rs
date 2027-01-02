use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use luma_core::stage_links::{GpuWaveform, WaveformLayout, WaveformLink};
use luma_lib::audio::SAMPLE_RATE;
use luma_lib::models::waveforms::WaveformSignal;
use luma_render::device::DeviceContext;
pub use luma_render::waveform::{View, Waveform};
use rune::El;

use crate::{Image, Pixels};

pub const MARK: u32 = 0x5748;

/// How far every strip softens its shape along time, in logical pixels: see
/// [`View::smoothing`].
pub const SMOOTHING: f32 = 1.;

/// A waveform built before the window's GPU device is the renderer's would be on
/// a device of its own that the window cannot sample.
pub fn device_ready() -> bool {
    luma_render::device::is_the_windows()
}

/// Call on a worker.
pub fn build(signal: &WaveformSignal) -> Result<Arc<Waveform>, String> {
    let context = DeviceContext::shared().map_err(|error| error.to_string())?;
    Waveform::new(
        context,
        &signal.bands,
        [signal.gains.low, signal.gains.mid, signal.gains.high],
        signal.ceilings,
        SAMPLE_RATE,
    )
    .map(Arc::new)
    .map_err(|error| error.to_string())
}

/// The element's drawn size, in device pixels, and its device pixels per
/// point.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

/// The view to draw for a frame of this size, and how many device pixels
/// right of the element's left edge it starts.
pub type Layout = dyn Fn(Frame) -> Option<(View, f32)>;

/// Nothing is rendered ahead or kept to stretch: a frame whose view differs
/// from the last one drawn draws its own, at its own zoom, and a frame whose
/// view is the same paints what is already there.
#[derive(Clone)]
pub struct Strip(Rc<RefCell<State>>);

struct State {
    id: u32,
    want: Option<(Arc<Waveform>, Rc<Layout>)>,
    drawn: Option<Drawn>,
    failed: Option<(Arc<Waveform>, View)>,
}

struct Drawn {
    of: Arc<Waveform>,
    strip: luma_render::waveform::Strip,
    view: View,
    image: Image,
}

thread_local! {
    static STRIPS: RefCell<HashMap<u32, Weak<RefCell<State>>>> = RefCell::new(HashMap::new());
}

static NEXT: AtomicU32 = AtomicU32::new(1);

impl Default for Strip {
    fn default() -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let state = Rc::new(RefCell::new(State {
            id,
            want: None,
            drawn: None,
            failed: None,
        }));
        STRIPS.with(|strips| {
            let mut strips = strips.borrow_mut();
            strips.retain(|_, strip| strip.strong_count() > 0);
            strips.insert(id, Rc::downgrade(&state));
        });
        Self(state)
    }
}

impl Strip {
    pub fn element(
        &self,
        gpu: Arc<Waveform>,
        layout: impl Fn(Frame) -> Option<(View, f32)> + 'static,
    ) -> El {
        let mut state = self.0.borrow_mut();
        state.want = Some((gpu, Rc::new(layout)));
        rune::effect(MARK).effect_data([f32::from_bits(state.id), 0., 0., 0.])
    }
}

/// `rect` is in window device pixels.
pub(crate) fn draw(id: u32, rect: [f32; 4], scale: f32) -> Option<(Image, [f32; 4])> {
    let state = STRIPS.with(|strips| strips.borrow().get(&id).and_then(Weak::upgrade))?;
    let mut state = state.borrow_mut();
    let (gpu, layout) = state.want.clone()?;
    if gpu.is_lost() {
        return None;
    }
    let frame = Frame {
        width: rect[2].ceil().max(1.) as u32,
        height: rect[3].round().max(1.) as u32,
        scale,
    };
    let (view, lead) = layout(frame)?;
    let same = |of: &Arc<Waveform>, drawn: View| Arc::ptr_eq(of, &gpu) && drawn == view;
    if state
        .failed
        .as_ref()
        .is_some_and(|(of, view)| same(of, *view))
    {
        return None;
    }
    if !state
        .drawn
        .as_ref()
        .is_some_and(|drawn| same(&drawn.of, drawn.view))
    {
        let mut strip = state.drawn.take().map(|drawn| drawn.strip);
        let image = gpu
            .draw(&mut strip, view)
            .map_err(|error| error.to_string())
            .and_then(|()| image(strip.as_ref().expect("drawn into"), view));
        match image {
            Ok(image) => {
                state.failed = None;
                state.drawn = strip.map(|strip| Drawn {
                    of: gpu,
                    strip,
                    view,
                    image,
                });
            }
            Err(error) => {
                log::warn!("Could not draw the waveform: {error}");
                state.failed = Some((gpu, view));
                return None;
            }
        }
    }
    let drawn = state.drawn.as_ref()?;
    let place = [
        rect[0] + lead,
        rect[1],
        drawn.view.width as f32,
        drawn.view.height as f32,
    ];
    Some((drawn.image.clone(), place))
}

fn image(strip: &luma_render::waveform::Strip, view: View) -> Result<Image, String> {
    let frame = strip.frame();
    if let Some(surface) = frame.surface() {
        return Ok(Image::Shared(surface));
    }
    let bytes = frame.pixels().map_err(|error| error.to_string())?;
    Ok(Image::Pixels(Arc::new(Pixels {
        width: view.width,
        height: view.height,
        hdr: false,
        bytes,
    })))
}

pub(crate) fn link() -> WaveformLink {
    WaveformLink {
        ready: device_ready,
        build: |signal| build(signal).map(|gpu| gpu as GpuWaveform),
        strip: linked_strip,
    }
}

fn linked_strip() -> Rc<dyn Fn(GpuWaveform, WaveformLayout) -> El> {
    let strip = Strip::default();
    Rc::new(move |gpu, layout| {
        let Ok(gpu) = gpu.downcast::<Waveform>() else {
            return rune::el();
        };
        strip.element(gpu, move |frame| {
            let scale = frame.scale.max(1.);
            let points = [frame.width as f32 / scale, frame.height as f32 / scale];
            let (view, lead) = layout(points)?;
            let per_pixel = view.seconds_per_point / f64::from(scale);
            if !(per_pixel.is_finite() && per_pixel > 0.) {
                return None;
            }
            // A whole pixel of the scroll, so the sampling doesn't shimmer as
            // it moves.
            let start = (view.start / per_pixel).floor().max(0.) * per_pixel;
            Some((
                View {
                    start,
                    seconds_per_pixel: per_pixel,
                    width: frame.width,
                    height: frame.height,
                    padding: view.padding * scale,
                    smoothing: view.smoothing * scale,
                    colors: view.colors.map(luma_ui::color::to_srgb),
                },
                // Whole pixels here too, as the scroll moves in once it starts.
                (lead * scale).ceil(),
            ))
        })
    })
}
