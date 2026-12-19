//! Local corroboration for a flight-map hover. Only the pointer owner can
//! click. OCR text and the two original frames stay inside this check.
use super::capture::{Apartment, ocr_pixels};
use anyhow::{Context, Result, ensure};
use image::{RgbaImage, imageops};
use windows::{Globalization::Language, Media::Ocr::OcrEngine, core::HSTRING};

// All bounds are in the original WGC frame, with exclusive right/bottom.
struct Line {
    text: String,
    rect: [u32; 4],
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '，' => ',',
            '（' => '(',
            '）' => ')',
            '’' => '\'',
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            _ => c.to_ascii_lowercase(),
        })
        .collect()
}

// Windows sometimes omits a full-width comma between two Han words.
// Recover it only from a glyph-sized gap containing a small, low mark.
// A blank gap, a missing character or a shared prefix is not a separator.
fn comma_gap(frame: &RgbaImage, left: u32, right: u32, top: u32, bottom: u32) -> bool {
    let w = right.saturating_sub(left);
    let h = bottom.saturating_sub(top);
    if h < 8 || w < h * 2 / 3 || w > h * 3 / 2 || right > frame.width() || bottom > frame.height() {
        return false;
    }
    let mut ink = 0;
    for y in top..bottom.saturating_add(2).min(frame.height()) {
        for x in left + 1..right - 1 {
            let pixel = frame.get_pixel(x, y);
            if pixel[0].max(pixel[1]) > 140 {
                if y < top + h / 2 || x > left + w * 2 / 3 {
                    return false;
                }
                ink += 1;
            }
        }
    }
    ink >= 2 && ink * 8 <= w * h
}

fn read(
    engine: &OcrEngine,
    frame: &RgbaImage,
    [x, y, right, bottom]: [u32; 4],
    magnification: f32,
) -> Result<Vec<Line>> {
    let (w, h) = (right - x, bottom - y);
    let crop = imageops::crop_imm(frame, x, y, w, h);
    let scale = (OcrEngine::MaxImageDimension()? as f32 / w.max(h) as f32).min(magnification);
    let pixels = imageops::resize(
        &*crop,
        (w as f32 * scale) as u32,
        (h as f32 * scale) as u32,
        imageops::FilterType::Triangle,
    );
    let mut lines = Vec::new();
    for row in ocr_pixels(engine, pixels)?.Lines()? {
        let mut rect = [right, bottom, x, y];
        let mut text = String::new();
        for word in row.Words()? {
            let b = word.BoundingRect()?;
            let part = compact(&word.Text()?.to_string_lossy());
            let start = x + (b.X / scale) as u32;
            let han = |c: char| ('\u{4e00}'..='\u{9fff}').contains(&c);
            if text.ends_with(han)
                && part.starts_with(han)
                && comma_gap(frame, rect[2], start, rect[1], rect[3])
            {
                text.push(',');
            }
            text.push_str(&part);
            rect[0] = rect[0].min(start);
            rect[1] = rect[1].min(y + (b.Y / scale) as u32);
            rect[2] = rect[2].max(x + ((b.X + b.Width) / scale).ceil() as u32);
            rect[3] = rect[3].max(y + ((b.Y + b.Height) / scale).ceil() as u32);
        }
        // Clipping a longer station name can turn it into an exact match.
        if rect[0] < rect[2]
            && rect[1] < rect[3]
            && rect[0] > x
            && rect[1] > y
            && rect[2] < right
            && rect[3] < bottom
        {
            lines.push(Line { text, rect });
        }
    }
    Ok(lines)
}

fn title(text: &str) -> bool {
    matches!(
        text,
        "飞行地图"
            | "飞行路线"
            | "飞行线路"
            | "飞行航线"
            | "飞行路径"
            | "飞行路线图"
            | "航线地图"
            | "flightmap"
            | "flightpath"
            | "flightpaths"
            | "flightroute"
            | "flightroutes"
            | "flightpathmap"
            | "flightroutemap"
    )
}

// A fare may share the tooltip's first row. Never strip arbitrary suffixes
// or use the zone (the second component) as the station.
fn fare(mut s: &str) -> bool {
    s = s
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    for units in [
        ["金币", "金", "g"],
        ["银币", "银", "s"],
        ["铜币", "铜", "c"],
    ] {
        let suffix = s.trim_start_matches(|c: char| c.is_ascii_digit());
        if suffix.len() != s.len()
            && let Some(rest) = units.iter().find_map(|unit| suffix.strip_prefix(unit))
        {
            s = rest;
        }
    }
    s.is_empty()
}

fn place(text: &str) -> bool {
    (2..=48).contains(&text.chars().count())
        && text.chars().any(char::is_alphabetic)
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '\'' | '-' | '·'))
}

fn station_name(text: &str) -> bool {
    text.split(',').count() <= 2 && text.split(',').all(place)
}

fn matches_station(text: &str, destination: &str) -> bool {
    let Some(rest) = text.strip_prefix(destination) else {
        return false;
    };
    if rest.is_empty() || fare(rest) {
        return true;
    }
    let Some(zone) = rest
        .strip_prefix(',')
        .filter(|_| !destination.contains(','))
    else {
        return false;
    };
    place(zone)
        || zone
            .char_indices()
            .any(|(i, c)| (c == '(' || c.is_ascii_digit()) && place(&zone[..i]) && fare(&zone[i..]))
}

impl Line {
    fn same_position(&self, other: &Self) -> bool {
        let [x, y, _, bottom] = self.rect;
        let tolerance = (bottom - y).max(5);
        x.abs_diff(other.rect[0]) <= tolerance && y.abs_diff(other.rect[1]) <= tolerance
    }

    fn near(&self, (x, y): (u32, u32), h: u32) -> bool {
        let [l, t, r, b] = self.rect;
        x.abs_diff(x.clamp(l, r)) <= h / 20 && y.abs_diff(y.clamp(t, b)) <= h / 12
    }

    // A hovered icon changes colour too. Require a newly visible dark
    // tooltip background as well as new bright lettering at the OCR row.
    fn appeared(&self, before: &RgbaImage, after: &RgbaImage) -> bool {
        let [l, t, r, b] = self.rect;
        let mut dark = 0;
        let mut changed_dark = 0;
        let mut ink = 0;
        for y in t..b {
            for x in l..r {
                let old = before.get_pixel(x, y);
                let new = after.get_pixel(x, y);
                let changed = (0..3).any(|i| new[i].abs_diff(old[i]) > 35);
                if new[0].max(new[1]).max(new[2]) < 120 {
                    dark += 1;
                    changed_dark += u32::from(changed);
                } else if changed && new[1] > 130 && new[0].max(new[1]) > 160 {
                    ink += 1;
                }
            }
        }
        let area = (r - l) * (b - t);
        dark * 2 >= area && changed_dark * 6 >= area && ink * 50 >= area
    }
}

fn corroborate(
    before: &RgbaImage,
    after: &RgbaImage,
    old: &[Line],
    new: &[Line],
    point: (u32, u32),
    destination: &str,
) -> Result<[u32; 4]> {
    let h = after.height();
    ensure!(
        new.iter().any(|line| title(&line.text)
            && line.rect[3] < point.1
            && line.rect[3] <= h / 3
            && old
                .iter()
                .any(|prev| prev.text == line.text && line.same_position(prev))),
        "未核实飞行地图标题，未点击"
    );
    // A newly opened list can contain the requested name among other stops.
    // Look for a single new label, not merely the first matching row.
    let mut candidates = new.iter().filter(|line| {
        let [l, t, r, b] = line.rect;
        let matches = matches_station(&line.text, destination);
        !title(&line.text)
            && line.near(point, h)
            && !((l..r).contains(&point.0) && (t..b).contains(&point.1))
            && (matches || (station_name(&line.text) && !fare(&line.text)))
            && !old.iter().any(|prev| {
                line.same_position(prev)
                    && (prev.text == line.text
                        || (matches && matches_station(&prev.text, destination)))
            })
            && line.appeared(before, after)
    });
    let tooltip = candidates
        .next()
        .context("鼠标附近未出现对应飞行站点的提示，未点击")?;
    ensure!(
        candidates.next().is_none() && matches_station(&tooltip.text, destination),
        "无法确认唯一的新站点提示，未点击"
    );
    ensure!(
        !new.iter().any(|line| line.near(point, h)
            && [
                "无法",
                "不可",
                "未开通",
                "未解锁",
                "未发现",
                "未连接",
                "尚未",
                "不能",
                "没有",
                "不足",
                "当前所在",
                "当前地点",
                "当前站点",
                "你在这里",
                "unavailable",
                "undiscovered",
                "unknown",
                "notconnected",
                "notyet",
                "notenough",
                "currentlocation",
                "youarehere"
            ]
            .iter()
            .any(|s| line.text.contains(s))),
        "无法确认该航线可用，未点击"
    );
    Ok(tooltip.rect)
}

/// Returns the verified station row in original pixels, right/bottom exclusive.
pub(super) fn verify_hover(
    before: &RgbaImage,
    after: &RgbaImage,
    point: (u32, u32),
    destination: &str,
) -> Result<[u32; 4]> {
    let (w, h) = after.dimensions();
    ensure!(
        before.dimensions() == (w, h) && w >= 320 && h >= 200,
        "飞行地图尺寸已变化或过小，未点击"
    );
    let (x, y) = point;
    ensure!(
        ((w - 1) * 25 / 1000..=(w - 1) * 900 / 1000).contains(&x)
            && ((h - 1) * 65 / 1000..=(h - 1) * 915 / 1000).contains(&y),
        "站点超出飞行地图范围，未点击"
    );
    let destination = compact(destination);
    ensure!(station_name(&destination), "请指定完整的飞行站点名");
    let _apartment = Apartment::new()?;
    let tag = if destination.is_ascii() {
        "en-US"
    } else {
        "zh-Hans"
    };
    let language = Language::CreateLanguage(&HSTRING::from(tag))?;
    let engine = OcrEngine::TryCreateFromLanguage(&language)
        .map_err(|_| anyhow::anyhow!("未能加载 Windows {tag} OCR，请检查对应语言包，未点击"))?;
    let mut old = read(&engine, before, [0, 0, w, h / 3], 2.)?;
    old.retain(|line| title(&line.text));
    let [header] = old.as_slice() else {
        anyhow::bail!("未确认唯一的飞行地图标题，未点击")
    };
    // Re-read just the known heading on the hovered frame.
    let [l, t, r, b] = header.rect;
    let pad = (b - t) * 2;
    let mut new = read(
        &engine,
        after,
        [
            l.saturating_sub(pad),
            t.saturating_sub(pad),
            (r + pad).min(w),
            (b + pad).min(h),
        ],
        2.,
    )?;
    new.retain(|line| title(&line.text));
    let region = [
        x.saturating_sub(h / 3),
        y.saturating_sub(h / 8),
        (x + h / 3).min(w),
        (y + h / 8).min(h),
    ];
    for (lines, image) in [(&mut old, before), (&mut new, after)] {
        lines.extend(
            read(&engine, image, region, 3.)?
                .into_iter()
                .filter(|line| !title(&line.text)),
        );
    }
    corroborate(before, after, &old, &new, point, &destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn a_missing_comma_needs_low_ink_in_a_full_character_gap() {
        let mut pixels = RgbaImage::new(32, 32);
        assert!(!comma_gap(&pixels, 0, 14, 0, 14));
        for (x, y) in [(3, 11), (3, 12), (2, 13)] {
            pixels.put_pixel(x, y, Rgba([225; 4]));
        }
        assert!(comma_gap(&pixels, 0, 14, 0, 14));
        assert!(!comma_gap(&pixels, 0, 6, 0, 14));
        pixels.put_pixel(4, 4, Rgba([225; 4]));
        assert!(!comma_gap(&pixels, 0, 14, 0, 14));
    }

    #[test]
    fn accepts_station_or_full_label_with_optional_fare_not_a_substring() {
        for (tooltip, destination) in [
            ("湖 畔 镇", "湖畔镇"),
            ("湖畔镇，赤脊山", "湖畔镇"),
            ("湖畔镇，赤脊山 （１银 ２５铜）", "湖畔镇，赤脊山"),
            ("湖畔镇 1银币5铜币", "湖畔镇"),
            ("Lakeshire, Redridge Mountains (1s 25c)", "Lakeshire"),
        ] {
            assert!(
                matches_station(&compact(tooltip), &compact(destination)),
                "{tooltip}"
            );
        }
        for (tooltip, destination) in [
            ("北湖畔镇", "湖畔镇"),
            ("湖畔镇北站", "湖畔镇"),
            ("湖畔镇，赤脊山", "赤脊山"),
            ("湖畔镇，赤脊山", "湖畔镇，暮色森林"),
            ("湖畔镇 赤脊山", "湖畔镇"),
            ("湖畔镇（未解锁）", "湖畔镇"),
            ("湖畔镇、夜色镇", "湖畔镇"),
            ("湖畔镇 1银点击购买", "湖畔镇"),
            ("Lakeshire, Redridge Mountains", "Lake"),
        ] {
            assert!(
                !matches_station(&compact(tooltip), &compact(destination)),
                "{tooltip}"
            );
        }
    }

    fn line(text: &str, x: u32, y: u32) -> Line {
        Line {
            text: compact(text),
            rect: [x, y, x + 110, y + 16],
        }
    }

    #[test]
    fn requires_a_stable_map_and_a_single_new_tooltip_near_the_pointer() {
        let before = RgbaImage::from_pixel(900, 600, Rgba([200, 160, 105, 255]));
        let mut after = before.clone();
        for y in 196..248 {
            for x in 270..414 {
                let v = if x % 5 == 0 { 235 } else { 35 };
                after.put_pixel(x, y, Rgba([v, v, v, 255]));
            }
        }
        let header = || line("飞行路线", 120, 55);
        let label = || line("湖畔镇，赤脊山", 280, 200);
        let point = (260, 240);
        let check = |old: &[Line], new: &[Line], p| {
            corroborate(&before, &after, old, new, p, "湖畔镇").is_ok()
        };
        assert_eq!(
            corroborate(
                &before,
                &after,
                &[header()],
                &[header(), label()],
                point,
                "湖畔镇"
            )
            .unwrap(),
            label().rect
        );
        let en = || line("Flight Map", 120, 55);
        assert!(check(&[en()], &[en(), label()], point));
        assert!(!check(&[header()], &[header(), label()], (170, 240)));
        assert!(!check(&[header()], &[header(), label()], (260, 315)));
        assert!(!check(&[header()], &[header(), label()], (300, 209)));
        assert!(!check(&[header(), label()], &[header(), label()], point));
        assert!(!check(&[], &[header(), label()], point));
        assert!(!check(
            &[header()],
            &[line("飞行路线", 200, 52), label()],
            point
        ));
        assert!(!check(
            &[header()],
            &[line("世界地图", 120, 55), label()],
            point
        ));
        assert!(!check(
            &[header()],
            &[header(), line("夜色镇", 280, 200)],
            point
        ));
        for text in ["夜色镇，暮色森林", "湖畔镇", "未解锁！", "Not connected."] {
            assert!(!check(
                &[header()],
                &[header(), label(), line(text, 280, 225)],
                point
            ));
        }
        assert!(
            corroborate(
                &after,
                &after,
                &[header()],
                &[header(), label()],
                point,
                "湖畔镇"
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_wrong_size_bad_station_and_edge_coordinates_before_ocr() {
        let frame = RgbaImage::new(900, 600);
        assert!(verify_hover(&RgbaImage::new(500, 500), &frame, (250, 200), "湖畔镇").is_err());
        for (point, name) in [
            ((899, 250), "湖畔镇"),
            ((300, 0), "湖畔镇"),
            ((300, 300), "湖畔镇,赤脊山,夜色镇"),
            ((300, 300), ""),
        ] {
            assert!(verify_hover(&frame, &frame, point, name).is_err());
        }
    }
}
