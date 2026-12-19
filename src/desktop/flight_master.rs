//! Locate a green, two-line NPC label in the captured game only. Screen text
//! and player names stay local. A title match is an aiming hint, not proof
//! of interaction distance, authorization, or a successful conversation.
use super::capture::ocr_pixels;
use anyhow::Result;
use image::{Rgba, RgbaImage, imageops};
use windows::Media::Ocr::OcrEngine;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FlightMaster {
    pub role: &'static str,
    /// Full-frame coordinates in the same thousandths as a Pi scene proposal.
    pub title: (u16, u16),
    pub point: (u16, u16),
    size: (u32, u32),
    label: Pair,
    fingerprint: [u64; 2],
}

// Inclusive pixel extents. The portrait, minimap, tracker, chat, and action
// bars are deliberately outside the search area.
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
struct Row {
    l: u32,
    t: u32,
    r: u32,
    b: u32,
}

impl Row {
    fn w(self) -> u32 {
        self.r - self.l + 1
    }
    fn h(self) -> u32 {
        self.b - self.t + 1
    }
    fn x(self) -> u32 {
        (self.l + self.r).div_ceil(2)
    }
    fn y(self) -> u32 {
        (self.t + self.b).div_ceil(2)
    }

    fn union(self, other: Self) -> Self {
        Self {
            l: self.l.min(other.l),
            r: self.r.max(other.r),
            t: self.t.min(other.t),
            b: self.b.max(other.b),
        }
    }
    fn close(self, other: Self) -> bool {
        self.x().abs_diff(other.x()) <= 3
            && self.y().abs_diff(other.y()) <= 3
            && self.w().abs_diff(other.w()) <= 2
            && self.h().abs_diff(other.h()) <= 2
    }
    // A translation-invariant, low-resolution ink mask for arrival checks.
    fn ink(self, frame: &RgbaImage) -> u64 {
        let mut cells = [0u16; 64];
        for y in self.t..=self.b {
            for x in self.l..=self.r {
                if green(&frame.get_pixel(x, y).0) {
                    let index = 16 * ((y - self.t) * 4 / self.h()) + (x - self.l) * 16 / self.w();
                    cells[index as usize] += 1;
                }
            }
        }
        let threshold = self.h() * self.w();
        cells.into_iter().enumerate().fold(0, |mask, (i, n)| {
            if u32::from(n) * 256 >= threshold {
                mask | (1 << i)
            } else {
                mask
            }
        })
    }
}

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
struct Pair {
    name: Row,
    title: Row,
}

impl Pair {
    fn ink(self, frame: &RgbaImage) -> [u64; 2] {
        [self.name.ink(frame), self.title.ink(frame)]
    }
    fn hint(self, frame: &RgbaImage, role: &'static str) -> Option<FlightMaster> {
        let (w, h) = frame.dimensions();
        let position = |px: u32, span: u32| ((px * 1000 + (span - 1) / 2) / (span - 1)) as u16;
        let title = (position(self.title.x(), w), position(self.title.y(), h));
        // Aim below the title, at the upper torso. Never clamp an out-of-
        // bounds position to the nearest unrelated object in the scene.
        let y = self.title.y() + (self.title.h() * 4).min(h / 12);
        let point = (title.0, position(y, h));
        if !(120..=820).contains(&point.0) || !(180..=760).contains(&point.1) {
            return None;
        }
        Some(FlightMaster {
            role,
            title,
            point,
            size: (w, h),
            label: self,
            fingerprint: self.ink(frame),
        })
    }
}

impl FlightMaster {
    #[cfg(test)]
    pub(crate) fn synthetic(role: &'static str, title: (u16, u16), point: (u16, u16)) -> Self {
        Self {
            role,
            title,
            point,
            size: (0, 0),
            label: Pair::default(),
            fingerprint: [0; 2],
        }
    }

    /// No OCR on the input thread. Re-find both lines close to the original
    /// position and reject disappearance, displacement or changed lettering.
    pub fn still_visible(&self, frame: &RgbaImage) -> bool {
        let (w, h) = frame.dimensions();
        if (w, h) != self.size || w < 320 || h < 200 {
            return false;
        }
        let both = self.label.name.union(self.label.title);
        let pad = both.h();
        let rect = Row {
            l: both.l.saturating_sub(pad),
            r: (both.r + pad).min(w - 1),
            t: both.t.saturating_sub(pad),
            b: (both.b + pad).min(h - 1),
        };
        pairs(frame, rect).into_iter().any(|p| {
            p.name.close(self.label.name)
                && p.title.close(self.label.title)
                && p.ink(frame)
                    .into_iter()
                    .zip(self.fingerprint)
                    .all(|(a, b)| (a ^ b).count_ones() <= 6)
        })
    }
}

fn green(p: &[u8]) -> bool {
    p[1] >= 145 && p[1].saturating_sub(p[0].max(p[2])) >= 95
}

// Join letters on a baseline, then join adjacent scanlines by horizontal
// overlap. A blank row separates name from role, even at a small UI scale.
fn rows(frame: &RgbaImage, rect: Row) -> Vec<Row> {
    let gap = (frame.height() / 33).clamp(12, 55);
    let mut lines = vec![];
    let mut working: Vec<Row> = vec![];
    for y in rect.t..=rect.b {
        working.retain(|r| {
            if r.b + 1 >= y {
                return true;
            }
            if r.h() >= 7 && r.h() <= 64 && r.w() >= r.h() {
                lines.push(*r);
            }
            false
        });
        if working.len() > 64 || lines.len() > 128 {
            return vec![];
        }
        let offset = (y as usize * frame.width() as usize + rect.l as usize) * 4;
        let bytes = &frame.as_raw()[offset..offset + (rect.w() as usize) * 4];
        let mut xs = bytes
            .chunks_exact(4)
            .enumerate()
            .filter(|(_, p)| green(p))
            .map(|(i, _)| rect.l + i as u32)
            .peekable();
        while let Some(l) = xs.next() {
            if working.len() > 64 {
                return vec![];
            }
            let mut r = l;
            while xs.peek().is_some_and(|x| *x <= r + gap) {
                r = xs.next().unwrap();
            }
            let mut line = Row { l, t: y, r, b: y };
            working.retain(|old| {
                if old.r + gap < line.l || line.r + gap < old.l {
                    return true;
                }
                line = line.union(*old);
                false
            });
            working.push(line);
        }
    }
    lines
}

fn brackets(frame: &RgbaImage, row: Row) -> bool {
    let width = row.h() / 3;
    [row.l, row.r - width + 1].into_iter().all(|x| {
        let mut ys =
            (row.t..=row.b).filter(|&y| (x..x + width).any(|x| green(&frame.get_pixel(x, y).0)));
        let Some(first) = ys.next() else {
            return false;
        };
        let last = ys.next_back().unwrap_or(first);
        first >= row.t + row.h() / 7 && last <= row.b - row.h() / 8 && last - first >= row.h() / 6
    })
}

fn pairs(frame: &RgbaImage, rect: Row) -> Vec<Pair> {
    let lines = rows(frame, rect);
    let mut out = vec![];
    for &title in &lines {
        if title.w() < 4 * title.h() || title.w() > 16 * title.h() || !brackets(frame, title) {
            continue;
        }
        let mut names = lines.iter().filter(|name| {
            name.b < title.t
                && title.t - name.b <= title.h().div_ceil(2) + 2
                && name.h() * 3 >= title.h() * 2
                && name.h() * 2 <= title.h() * 3
                && name.x().abs_diff(title.x()) <= title.h() / 2
                && name.w() <= title.h() * 16
        });
        if let Some(&name) = names.next()
            && names.next().is_none()
        {
            out.push(Pair { name, title });
        }
    }
    out
}

fn role(text: &str) -> Option<&'static str> {
    let text = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    let text = text
        .strip_prefix('<')
        .and_then(|txt| txt.strip_suffix('>'))
        .unwrap_or(&text);
    Some(match text {
        "狮鹫管理员" | "gryphonmaster" => "狮鹫管理员",
        "飞行管理员" | "flightmaster" => "飞行管理员",
        "双足飞龙管理员" | "windridermaster" | "wyvernmaster" => "双足飞龙管理员",
        "角鹰兽管理员" | "hippogryphmaster" => "角鹰兽管理员",
        "蝙蝠管理员" | "bathandler" => "蝙蝠管理员",
        "龙鹰管理员" | "dragonhawkmaster" => "龙鹰管理员",
        _ => return None,
    })
}

fn read(engine: &OcrEngine, frame: &RgbaImage, row: Row) -> Result<Option<&'static str>> {
    // On thin fonts the brackets can turn 鹫 into 鴛. Re-read the same
    // candidate at different scales instead of accepting a fuzzy title.
    let edge = row.h().div_ceil(2);
    let mut plausible = false;
    for (trim, cap_height, green_only) in [
        (edge, 95, false),
        (0, 72, false),
        (edge, 52, true),
        (0, 42, false),
    ] {
        if cap_height < 72 && !plausible {
            break;
        }
        let mut page = RgbaImage::from_pixel(row.w() - 2 * trim + 24, row.h() + 20, Rgba([255; 4]));
        for y in row.t..=row.b {
            for x in (row.l + trim)..=(row.r - trim) {
                let p = frame.get_pixel(x, y);
                let shade = 255
                    - if green_only {
                        p[1]
                    } else {
                        p[1].saturating_sub(p[0].max(p[2]))
                    };
                page.put_pixel(
                    x - row.l - trim + 12,
                    y - row.t + 10,
                    Rgba([shade, shade, shade, 255]),
                );
            }
        }
        let large = imageops::resize(
            &page,
            page.width() * cap_height / row.h(),
            page.height() * cap_height / row.h(),
            imageops::FilterType::Triangle,
        );
        let text = ocr_pixels(engine, large)?.Text()?.to_string_lossy();
        if let Some(title) = role(&text) {
            return Ok(Some(title));
        }
        plausible |=
            text.contains(['管', '理', '狮']) || text.to_ascii_lowercase().contains("master");
    }
    Ok(None)
}

pub(super) fn locate(engine: &OcrEngine, frame: &RgbaImage) -> Result<Option<FlightMaster>> {
    identify(frame, |row| read(engine, frame, row))
}

fn identify(
    frame: &RgbaImage,
    mut recognize: impl FnMut(Row) -> Result<Option<&'static str>>,
) -> Result<Option<FlightMaster>> {
    let (w, h) = frame.dimensions();
    if w < 320 || h < 200 {
        return Ok(None);
    }
    let labels = pairs(
        frame,
        Row {
            l: w / 14,
            r: w * 88 / 100,
            t: h / 20,
            b: h * 76 / 100,
        },
    );
    if labels.len() > 4 {
        return Ok(None);
    }
    let mut found = None;
    for pair in labels {
        if let Some(role) = recognize(pair.title)? {
            if found.is_some() {
                return Ok(None);
            }
            found = Some((pair, role));
        }
    }
    Ok(found.and_then(|(pair, role)| pair.hint(frame, role)))
}

#[cfg(test)]
pub(crate) use tests::test_plate;

#[cfg(test)]
mod tests {
    use super::*;

    fn plate(frame: &mut RgbaImage, x: u32, y: u32) {
        let mut mark = |x, y| frame.put_pixel(x, y, Rgba([0, 255, 0, 255]));
        for i in 0..19 {
            for j in 0..100 {
                if (i + j) % 3 != 0 {
                    mark(x + 10 + j, y + i);
                }
                if (i + j) % 4 == 0 {
                    mark(x + 10 + j, y + i - 21);
                }
            }
            if (6..=12).contains(&i) {
                for j in 0..9 {
                    mark(x + j, y + i);
                    mark(x + 119 - j, y + i);
                }
            }
        }
    }
    fn sample(x: u32, y: u32) -> RgbaImage {
        let mut frame = RgbaImage::new(1200, 800);
        plate(&mut frame, x, y);
        frame
    }
    fn master(frame: &RgbaImage) -> Option<FlightMaster> {
        identify(frame, |_| Ok(Some("狮鹫管理员"))).unwrap()
    }

    pub(crate) fn test_plate() -> (RgbaImage, FlightMaster) {
        let frame = sample(410, 200);
        let hit = master(&frame).unwrap();
        (frame, hit)
    }

    #[test]
    fn exact_roles_only_no_fuzzy_guild_or_plain_names() {
        assert_eq!(role("<狮 鹫 管 理 员>"), Some("狮鹫管理员"));
        assert_eq!(role("双足飞龙管理员"), Some("双足飞龙管理员"));
        assert_eq!(role("Gryphon Master"), Some("狮鹫管理员"));
        assert_eq!(role("<Flight Master>"), Some("飞行管理员"));
        for bad in [
            "<公会>",
            "<管理员>",
            "狮鴛管理员",
            "猎人 · 狮鹫管理员",
            "狮鹫管理员协会",
            "狮鹫",
            "<Flight Master Guild>",
        ] {
            assert_eq!(role(bad), None);
        }
    }

    #[test]
    fn requires_one_two_line_nameplate_and_an_in_bounds_torso() {
        let (mut frame, hit) = super::test_plate();
        assert_eq!(hit.title, (392, 262));
        assert_eq!(hit.point, (392, 344));
        assert!(hit.still_visible(&frame));
        plate(&mut frame, 780, 200);
        assert!(master(&frame).is_none());
        let one = identify(&frame, |row| Ok((row.l == 410).then_some("狮鹫管理员"))).unwrap();
        assert_eq!(one, Some(hit));
        assert!(master(&sample(410, 560)).is_none());
        assert!(master(&RgbaImage::new(1, 1)).is_none());
    }

    #[test]
    fn revalidates_both_lines_without_ocr_after_pointer_travel() {
        let mut frame = sample(410, 200);
        let hit = master(&frame).unwrap();
        assert!(hit.still_visible(&sample(411, 201)));
        assert!(!hit.still_visible(&sample(421, 200)));
        assert!(!hit.still_visible(&RgbaImage::new(1200, 799)));
        for x in 410..530 {
            for y in 179..198 {
                frame.put_pixel(x, y, Rgba([0; 4]));
            }
        }
        assert!(!hit.still_visible(&frame));
        assert!(
            identify(&frame, |_| panic!("no name above the role"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rejects_overlapping_labels_mixed_text_and_annotation_colors() {
        let mut frame = sample(410, 200);
        for y in 200..219 {
            for x in 410..530 {
                frame.put_pixel(x, y, Rgba([0, 255, 0, 255]));
            }
        }
        assert!(
            identify(&frame, |_| panic!("no title delimiters"))
                .unwrap()
                .is_none()
        );
        let mut frame = sample(410, 200);
        for p in frame.pixels_mut().filter(|p| p[1] > 0) {
            *p = Rgba([149, 207, 0, 255]);
        }
        assert!(
            identify(&frame, |_| panic!("not bright green"))
                .unwrap()
                .is_none()
        );
        let mut frame = sample(410, 200);
        plate(&mut frame, 450, 202);
        assert!(master(&frame).is_none());
    }
}
