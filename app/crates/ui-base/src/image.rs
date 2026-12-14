//! One bilinear sample per device pixel from the full-size texture reads crisp
//! and a little aliased when art is shrunk several times. Rune's
//! `ImageFilter::Linear` samples prefiltered mips (smooth) and `Nearest` takes
//! single texels; neither is that. Resampled here to the device size and drawn
//! 1:1, an image is.

/// `rgba` is `width` x `height` straight RGBA8; the result is `out_w` x
/// `out_h`. Edges clamp, as the atlas sampler's default address mode does.
pub fn scaled_bilinear(rgba: &[u8], width: u32, height: u32, out_w: u32, out_h: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut out = Vec::with_capacity(out_w as usize * out_h as usize * 4);
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        out.resize(out_w as usize * out_h as usize * 4, 0);
        return out;
    }
    let texel = |x: isize, y: isize| {
        let x = x.clamp(0, w as isize - 1) as usize;
        let y = y.clamp(0, h as isize - 1) as usize;
        &rgba[(y * w + x) * 4..(y * w + x) * 4 + 4]
    };
    for oy in 0..out_h {
        let v = (oy as f32 + 0.5) * height as f32 / out_h as f32 - 0.5;
        let (y0, fy) = (v.floor() as isize, v - v.floor());
        for ox in 0..out_w {
            let u = (ox as f32 + 0.5) * width as f32 / out_w as f32 - 0.5;
            let (x0, fx) = (u.floor() as isize, u - u.floor());
            let (a, b) = (texel(x0, y0), texel(x0 + 1, y0));
            let (c, d) = (texel(x0, y0 + 1), texel(x0 + 1, y0 + 1));
            for i in 0..4 {
                let top = a[i] as f32 * (1.0 - fx) + b[i] as f32 * fx;
                let bottom = c[i] as f32 * (1.0 - fx) + d[i] as f32 * fx;
                out.push((top * (1.0 - fy) + bottom * fy).round() as u8);
            }
        }
    }
    out
}
