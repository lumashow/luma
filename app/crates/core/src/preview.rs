use std::sync::Arc;

use crate::Luma;
use crate::library::Rig;
use luma_lib::stage_render::Sequence;

/// Read on the UI thread what the preview borrows from the open stage (its
/// render settings), and return the build, which runs off it. `size` is in
/// device pixels.
pub type Install = fn(&Luma) -> Build;

pub type Build = Box<dyn FnOnce(&Rig, (u32, u32)) -> Result<Sequence, String> + Send>;

/// The render size for a preview box of `width` × `height` logical pixels on
/// a display with `scale` device pixels per logical pixel.
///
/// The frame is drawn at the size it is shown. A larger frame costs GPU time
/// the window shares, and a smaller one is soft.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn pixels(width: f32, height: f32, scale: f32) -> (u32, u32) {
    let scale = scale.max(1.0);
    (
        (width * scale).round().max(1.0) as u32,
        (height * scale).round().max(1.0) as u32,
    )
}

pub fn install(
    s: &Luma,
    venue: &str,
    size: (u32, u32),
) -> impl Future<Output = Result<Arc<Sequence>, String>> + Send + 'static + use<> {
    let build = s.stage.preview.map(|link| link(s));
    let rig = s.library.venue_rig(venue);
    let tokio = s.library.tokio();
    async move {
        let build = build.ok_or_else(|| "the stage is not installed".to_string())?;
        let rig = rig.await.map_err(|error| error.to_string())?;
        if rig.is_empty() {
            return Err("This venue has nothing patched".into());
        }
        tokio
            .spawn_blocking(move || build(&rig, size))
            .await
            .map_err(|error| error.to_string())?
            .map(Arc::new)
    }
}
