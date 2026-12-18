//! Local preview for the standard character selection layout. The caller
//! determines the highlighted row. Never search other rows for a better match.
use super::capture::{Apartment, ocr_pixels};
use image::{Rgba, RgbaImage, imageops};
use windows::{Globalization::Language, Media::Ocr::OcrEngine, core::HSTRING};

pub(super) fn preview(image: &RgbaImage, row_top: u32, row_bottom: u32) -> Option<String> {
    if image.dimensions() != (1922, 1112)
        || !(86..=105).contains(&row_bottom.checked_sub(row_top)?)
        || row_top < 150
        || row_bottom > 980
    {
        return None;
    }
    let _apartment = Apartment::new().ok()?;
    let language = Language::CreateLanguage(&HSTRING::from("zh-Hans")).ok()?;
    let engine = OcrEngine::TryCreateFromLanguage(&language).ok()?;
    let region = |x, y, w, h| imageops::crop_imm(image, x, y, w, h).to_image();
    // Stop before the class icon. Size the centered label independently to
    // allow for its larger glyphs and reject text touching either crop edge.
    let row = region(1564, row_top + 12, 244, 29);
    let other = read(&engine, &row, Filter::Light)?;
    let width = (other.chars().count() as u32 * 28 + 36).clamp(224, 372);
    let bottom = region((image.width() - width) / 2, 969, width, 31);
    let name = read(&engine, &bottom, Filter::Gold)?;
    let display = confirmed_name(&name, &other, &bottom, &row)?;
    let line = region(1565, row_top + 39, 181, 29);
    let raw = read(&engine, &line, Filter::Original)?;
    let bright = read(&engine, &line, Filter::Light)?;
    let mut answer = confirmed(&display, &raw, &bright)?;
    let location = region(1564, row_top + 60, 208, 20);
    if let Some(place) = read(&engine, &location, Filter::BlueContrast)
        && (2..=12).contains(&place.chars().count())
        && place
            .chars()
            .all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
        && read(&engine, &location, Filter::Neutral).as_ref() == Some(&place)
    {
        answer.push_str(" · ");
        answer.push_str(&place);
    }
    Some(answer)
}

fn confirmed_name(name: &str, other: &str, bottom: &RgbaImage, row: &RgbaImage) -> Option<String> {
    if name != other || !(2..=12).contains(&name.chars().count())
        || [bottom, row].iter().any(|image| {
            let mut ink = columns(image);
            !matches!((ink.next(), ink.next_back()), (Some(l), Some(r)) if l >= 3 && r + 3 < image.width())
        })
    {
        return None;
    }
    if name.chars().all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        Some(spaced(name, bottom, row))
    } else if name.chars().all(|c| c.is_ascii_alphabetic()) {
        Some(name.to_owned())
    } else {
        None
    }
}

fn confirmed(name: &str, raw: &str, bright: &str) -> Option<String> {
    fn details(text: &str) -> Option<(u8, &str)> {
        let rest = text.strip_prefix("等级")?.trim_start_matches([':', '：']);
        let end = rest.bytes().take_while(u8::is_ascii_digit).count();
        let level = rest[..end].parse::<u8>().ok()?;
        (level > 0).then_some((level, &rest[end..]))
    }
    let (level, class) = details(raw)?;
    let (other, second) = details(bright)?;
    if level != other {
        return None;
    }
    let mut text = format!("{name} · {level} 级");
    if class == second
        && matches!(
            class,
            "战士"
                | "圣骑士"
                | "猎人"
                | "潜行者"
                | "牧师"
                | "死亡骑士"
                | "萨满祭司"
                | "法师"
                | "术士"
                | "武僧"
                | "德鲁伊"
                | "恶魔猎手"
                | "唤魔师"
        )
    {
        text.push_str(" · ");
        text.push_str(class);
    }
    Some(text)
}

// Windows OCR inserts spaces between individual Han characters. Restore a
// separator only where both sizes of the rendered name have an extra-wide gap.
fn spaced(name: &str, bottom: &RgbaImage, row: &RgbaImage) -> String {
    let count = name.chars().count();
    let mut display = name.to_string();
    if let Some(index) = gap(bottom, count)
        && gap(row, count) == Some(index)
        && let Some((byte, _)) = name.char_indices().nth(index)
    {
        display.insert(byte, ' ');
    }
    display
}

fn columns(image: &RgbaImage) -> impl DoubleEndedIterator<Item = u32> + '_ {
    // Ignore stray single highlights from the animated world behind the label.
    (0..image.width()).filter(|&x| {
        (0..image.height())
            .filter(|&y| gold(image.get_pixel(x, y)))
            .nth(1)
            .is_some()
    })
}

fn gap(image: &RgbaImage, count: usize) -> Option<usize> {
    let mut ink = columns(image);
    let first = ink.next()?;
    let mut last = first;
    let (mut width, mut start) = (0, 0);
    for x in ink {
        let blank = x - last - 1;
        if blank > width {
            (width, start) = (blank, last + 1);
        }
        last = x;
    }
    let pitch = (last + 1 - first - width) as f32 / count as f32;
    if width < 9 || (width as f32) < pitch * 0.4 || !(14.0..=33.0).contains(&pitch) {
        return None;
    }
    let split = ((start - first) as f32 / pitch).round() as usize;
    (split > 0 && split < count).then_some(split)
}

fn gold(pixel: &Rgba<u8>) -> bool {
    let [r, g, b, _] = pixel.0;
    r > 165 && g > 100 && b < 130
}

pub(super) enum Filter {
    Gold,
    Light,
    Original,
    BlueContrast,
    Neutral,
}

pub(super) fn read(engine: &OcrEngine, image: &RgbaImage, filter: Filter) -> Option<String> {
    let background = if matches!(filter, Filter::Original) {
        0
    } else {
        255
    };
    let mut padded = RgbaImage::from_pixel(
        image.width() + 16,
        image.height() + 20,
        Rgba([background; 4]),
    );
    for (x, y, pixel) in image.enumerate_pixels() {
        let [r, g, b, _] = pixel.0;
        let color = match filter {
            Filter::Original => *pixel,
            Filter::Gold if r > 125 && g > 90 && b < 130 && r.saturating_sub(b) > 35 => {
                Rgba([0, 0, 0, 255])
            }
            Filter::Light if r > 150 && g > 125 => Rgba([0, 0, 0, 255]),
            Filter::BlueContrast => {
                let v = 255 - b.saturating_sub(20).saturating_mul(2);
                Rgba([v, v, v, 255])
            }
            Filter::Neutral if b > 65 && g > 65 && r.abs_diff(b) < 22 => Rgba([0, 0, 0, 255]),
            _ => continue,
        };
        padded.put_pixel(x + 8, y + 10, color);
    }
    let crop = imageops::resize(
        &padded,
        padded.width() * 3,
        padded.height() * 3,
        imageops::FilterType::Triangle,
    );
    let mut text = String::new();
    for line in ocr_pixels(engine, crop).ok()?.Lines().ok()? {
        text.extend(
            line.Text()
                .ok()?
                .to_string_lossy()
                .chars()
                .filter(|c| !c.is_whitespace()),
        );
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_unrecognized_layouts_before_ocr() {
        assert_eq!(preview(&RgbaImage::new(1280, 741), 370, 463), None);
        let image = RgbaImage::new(1922, 1112);
        for (top, bottom) in [(370, 369), (10, 103), (390, 600), (1050, 1143)] {
            assert_eq!(preview(&image, top, bottom), None);
        }
    }

    #[test]
    fn conflicting_details_do_not_produce_claims() {
        let blank = RgbaImage::new(10, 10);
        assert_eq!(confirmed_name("云松", "云杉", &blank, &blank), None);
        assert_eq!(confirmed_name("", "", &blank, &blank), None);
        assert_eq!(confirmed_name("云松1", "云松1", &blank, &blank), None);
        assert_eq!(confirmed("云松", "等级18法师", "等级19法师"), None);
        assert_eq!(confirmed("云松", "等级18法师", "18法师"), None);
        assert_eq!(
            confirmed("云松", "等级18法师", "等级18术士").unwrap(),
            "云松 · 18 级"
        );
        assert_eq!(
            confirmed("云松", "等级18法师", "等级18法师").unwrap(),
            "云松 · 18 级 · 法师"
        );
    }

    #[test]
    fn long_names_must_fit_both_label_regions() {
        let name = "春风吹过山岗和田野";
        let label = |width, advance| {
            RgbaImage::from_fn(width, 8, |x, _| {
                let col = x.saturating_sub(6);
                if x >= 6 && col < advance * 9 && col % advance < advance - 4 {
                    Rgba([255, 200, 0, 255])
                } else {
                    Rgba([0; 4])
                }
            })
        };
        let bottom = label(288, 28);
        let row = label(244, 23);
        assert_eq!(
            confirmed_name(name, name, &bottom, &row).as_deref(),
            Some(name)
        );
        assert_eq!(confirmed_name(name, name, &label(224, 28), &row), None);
        assert_eq!(confirmed_name(name, name, &bottom, &label(200, 23)), None);
    }

    #[test]
    fn spacing_requires_corresponding_gaps_in_both_labels() {
        let sample = |pitch, after| {
            RgbaImage::from_fn(pitch * 4 + 20, 8, |x, _| {
                let ink = (0..4).any(|i| {
                    let start = 4 + pitch * i + if i >= after { 12 } else { 0 };
                    (start..start + pitch - 4).contains(&x)
                });
                if ink {
                    Rgba([255, 200, 0, 255])
                } else {
                    Rgba([0; 4])
                }
            })
        };
        let name = "千里云松";
        let mut bottom = sample(28, 2);
        bottom.put_pixel(131, 3, Rgba([255, 200, 0, 255]));
        assert_eq!(
            confirmed_name(name, name, &bottom, &sample(22, 2)).unwrap(),
            "千里 云松"
        );
        assert_eq!(spaced(name, &sample(28, 2), &sample(22, 1)), name);
        assert_eq!(spaced(name, &sample(28, 4), &sample(22, 4)), name);
    }
}
