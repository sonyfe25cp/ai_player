//! Fast path for full-HD capture to the 1280×800 preview. For downscales
//! up to 2:1 the box filter covers only one or two pixels per axis.
use image::{RgbaImage, imageops};

fn spans(source: u32, target: u32) -> impl Iterator<Item = (usize, usize)> {
    // Keep the same floating-point boundaries as imageops::thumbnail,
    // including the rounding of the second edge on odd window sizes.
    let scale = source as f32 / target as f32;
    (0..target).map(move |index| {
        let left = index as f32 * scale;
        let first = (left.ceil() as u32).min(source - 1);
        let last = ((left + scale).ceil() as u32).min(source) - 1;
        (first as usize, last as usize)
    })
}

pub(super) fn downscale(frame: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    let (width, height) = frame.dimensions();
    if w == 0
        || h == 0
        || !(w..=w.saturating_mul(2)).contains(&width)
        || !(h..=h.saturating_mul(2)).contains(&height)
    {
        return imageops::thumbnail(frame, w, h);
    }
    let columns: Vec<_> = spans(width, w).collect();
    let rgba = frame.as_raw().as_chunks::<4>().0;
    let row = |y: usize| &rgba[y * width as usize..(y + 1) * width as usize];
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for (top, bottom) in spans(height, h) {
        let (a, b) = (row(top), row(bottom));
        for &(left, right) in &columns {
            // A one-pixel span repeats both endpoints. This gives exactly
            // the rounded mean of the box without a per-channel division.
            let (p, q, r, s) = (a[left], a[right], b[left], b[right]);
            let mean =
                |i: usize| ((p[i] as u16 + q[i] as u16 + r[i] as u16 + s[i] as u16 + 2) / 4) as u8;
            out.extend_from_slice(&[mean(0), mean(1), mean(2), mean(3)]);
        }
    }
    RgbaImage::from_raw(w, h, out).expect("four channels per output pixel")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_matches_reference_including_alpha_and_odd_borders() {
        for (width, height, w, h) in [
            (1, 1, 1, 1),
            (32, 24, 16, 12),
            (17, 18, 16, 11),
            (53, 38, 23, 18),
            (1922, 31, 1280, 23),
            (17, 1112, 12, 741),
            (2560, 24, 1280, 24),
        ] {
            let frame = RgbaImage::from_fn(width, height, |x, y| {
                image::Rgba([x as u8, y as u8, (x * y * 37) as u8, (x ^ y) as u8])
            });
            assert_eq!(downscale(&frame, w, h), imageops::thumbnail(&frame, w, h));
        }
    }
}
