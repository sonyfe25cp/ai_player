//! Fast local preview for the calibrated in-world player frame. Do not infer
//! class from a resource bar, or return text from another unit's frame.
use super::{
    capture::Apartment,
    selection_ocr::{Filter, read},
};
use azeroth_companion::companion_state::PlayerReading;
use image::{Rgba, RgbaImage, imageops};
use windows::{Globalization::Language, Media::Ocr::OcrEngine, core::HSTRING};

pub(super) fn preview(image: &RgbaImage) -> Option<String> {
    if image.dimensions() != (1922, 1112) {
        return None;
    }
    let _apartment = Apartment::new().ok()?;
    let language = Language::CreateLanguage(&HSTRING::from("zh-Hans")).ok()?;
    let engine = OcrEngine::TryCreateFromLanguage(&language).ok()?;
    let PlayerReading { name, level } = reading(&engine, image)?;
    let mut answer = format!("{name} · {level} 级");
    let map = imageops::crop_imm(image, 1723, 35, 101, 16).to_image();
    if let Some(zone) = read(&engine, &map, Filter::Original)
        && (2..=8).contains(&zone.chars().count())
        && zone.chars().all(han)
        && green(&engine, &map).as_ref() == Some(&zone)
    {
        answer.push_str(" · ");
        answer.push_str(&zone);
    }
    Some(answer)
}

// The capture worker already owns a WinRT apartment and an OCR engine.
// Keep the two readings structured and local, separate from the OCR request.
pub(super) fn reading(engine: &OcrEngine, image: &RgbaImage) -> Option<PlayerReading> {
    if image.dimensions() != (1922, 1112) {
        return None;
    }
    let crop = |x, y, w, h| imageops::crop_imm(image, x, y, w, h).to_image();
    // Backgrounds change through the translucent frame. Compare the continuous
    // green channel with an independent mask on the gold strokes.
    let label = crop(519, 790, 119, 16);
    let first = green(engine, &label)?;
    let mask = read(engine, &label, Filter::Gold)?;
    let name = confirmed_name(&label, &first, &mask).or_else(|| {
        // A translucent background can merge two glyphs at a tight crop.
        // Change the surrounding pixels, then require two identical readings.
        let wider = read(engine, &crop(514, 777, 132, 27), Filter::Gold)?;
        confirmed_name(&label, &first, &wider).or_else(|| confirmed_name(&label, &mask, &wider))
    })?;
    let digits = crop(449, 828, 24, 15);
    // The light mask can erase thin strokes. Only retry an empty read,
    // never choose between conflicting numbers based on a third reading.
    let raw = read(engine, &crop(448, 826, 26, 19), Filter::Original)?;
    let bright = read(engine, &digits, Filter::Light)?;
    let level = confirmed_level(
        &raw,
        &if bright.is_empty() {
            green(engine, &digits)?
        } else {
            bright
        },
    )?;
    Some(PlayerReading { name, level })
}

fn green(engine: &OcrEngine, image: &RgbaImage) -> Option<String> {
    let grey = RgbaImage::from_fn(image.width(), image.height(), |x, y| {
        let g = image.get_pixel(x, y)[1];
        Rgba([g, g, g, 255])
    });
    read(engine, &grey, Filter::Original)
}

fn han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn confirmed_level(a: &str, b: &str) -> Option<u8> {
    if a != b || a.starts_with('0') || !a.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    a.parse().ok()
}

fn confirmed_name(image: &RgbaImage, a: &str, b: &str) -> Option<String> {
    let n = a.chars().count();
    if a != b || !(2..=12).contains(&n) {
        return None;
    }
    let mut name = a.to_owned();
    let is_han = a.chars().all(han);
    if !is_han && !a.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    // Estimate spacing from the rendered strokes, not Windows OCR's automatic
    // spaces between all Han characters. Require the same break at two cutoffs.
    let first = spacing(image, n, is_han, 165)?;
    let second = spacing(image, n, is_han, 185)?;
    if first != second {
        return None;
    }
    if let Some(i) = first {
        let (byte, _) = name.char_indices().nth(i)?;
        name.insert(byte, ' ');
    }
    Some(name)
}

// Outer None means an invalid or clipped field. Inner None means no space.
fn spacing(image: &RgbaImage, n: usize, is_han: bool, threshold: u8) -> Option<Option<usize>> {
    let mut ink = (0..image.width()).filter(|&x| {
        // Omit the top and bottom rim, whose bronze pixels span the label.
        (1..image.height().saturating_sub(1)).any(|y| {
            let [r, g, b, _] = image.get_pixel(x, y).0;
            r > threshold && g > 90 && b < 130 && r.saturating_sub(b) > 35
        })
    });
    let first = ink.next()?;
    let mut last = first;
    let (mut max, mut next, mut start) = (0, 0, 0);
    for x in ink {
        let gap = x - last - 1;
        if gap > max {
            (max, next, start) = (gap, max, last + 1);
        } else {
            next = next.max(gap);
        }
        last = x;
    }
    if first < 2 || last + 2 >= image.width() {
        return None;
    }
    if !is_han {
        return Some(None);
    }
    let separate = max >= 8 && max >= next + 3;
    let span = last + 1 - first - if separate { max } else { 0 };
    let pitch = span as f32 / n as f32;
    if !(9.0..=18.0).contains(&pitch) {
        return None;
    }
    if !separate {
        return Some(None);
    }
    let split = ((start - first) as f32 / pitch).round() as usize;
    (split > 0 && split < n).then_some(Some(split))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;
    #[test]
    fn requires_layout_and_matching_level() {
        assert_eq!(preview(&RgbaImage::new(1280, 720)), None);
        assert_eq!(preview(&RgbaImage::new(1922, 1112)), None);
        assert_eq!(confirmed_level("19", "19"), Some(19));
        for (a, b) in [("19", "10"), ("01", "01"), ("", ""), ("I9", "I9")] {
            assert_eq!(confirmed_level(a, b), None);
        }
    }
    #[test]
    fn name_spacing_scales_with_the_text_and_rejects_clipped_edges() {
        let sample = |count: u32, pitch: u32, after: u32, left: u32| {
            RgbaImage::from_fn(119, 16, |x, _| {
                let ink = (0..count).any(|i| {
                    let start = left + i * pitch + if i >= after { 8 } else { 0 };
                    (start..start + pitch - 3).contains(&x)
                });
                if ink {
                    Rgba([240, 195, 0, 255])
                } else {
                    Rgba([0; 4])
                }
            })
        };
        let text = "山间明月";
        let im = sample(4, 16, 2, 22);
        assert_eq!(
            confirmed_name(&im, text, text).as_deref(),
            Some("山间 明月")
        );
        assert_eq!(confirmed_name(&im, text, "山间朗月"), None);
        assert_eq!(
            confirmed_name(&sample(4, 16, 4, 23), text, text).as_deref(),
            Some(text)
        );
        assert_eq!(confirmed_name(&sample(4, 16, 2, 0), text, text), None);
        assert_eq!(confirmed_name(&sample(4, 16, 2, 52), text, text), None);
        let long = "春风吹过山岗和田野";
        assert_eq!(
            confirmed_name(&sample(9, 12, 6, 2), long, long).as_deref(),
            Some("春风吹过山岗 和田野")
        );
    }
}
