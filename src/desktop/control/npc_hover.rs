//! A green nameplate can be visible above another player. After the pointer
//! settles, independently check the unit tooltip under it, off the UI thread.
use super::boarding::same_label;
use crate::desktop::{
    capture::{Apartment, QuestionFrame, ocr_pixels},
    flight_master::{compact_name, locate_named, requested_name, role},
};
use anyhow::{Context, Result, ensure};
use image::{RgbaImage, imageops};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use windows::{Globalization::Language, Media::Ocr::OcrEngine, core::HSTRING};

type Rect = [u32; 4]; // left, top, exclusive right and bottom

struct Pending {
    sample: QuestionFrame,
    result: mpsc::Receiver<Result<Rect>>,
}

pub(super) struct NpcHover {
    role: &'static str,
    name: Option<String>,
    language: &'static str,
    pending: Option<Pending>,
}

impl NpcHover {
    pub(super) fn new(role: &'static str, name: Option<String>, language: &'static str) -> Self {
        Self {
            role,
            name,
            language,
            pending: None,
        }
    }

    pub(super) fn ready(&mut self, captured: &QuestionFrame, arrived: Instant) -> Result<bool> {
        // Measure the dwell time in *captured* frames. An old image cannot
        // qualify just because the UI or the OCR worker was slow.
        ensure!(
            arrived.elapsed() < Duration::from_millis(2500),
            "等待 NPC 悬停提示超时，未点击"
        );
        if captured.video.time <= arrived + Duration::from_millis(450) {
            return Ok(false);
        }
        let Some(check) = &self.pending else {
            let sample = captured.clone();
            let image = sample.original.clone();
            let (role, name, language) = (self.role, self.name.clone(), self.language);
            let (tx, result) = mpsc::sync_channel(1);
            thread::Builder::new()
                .name("npc-hover".into())
                .spawn(move || {
                    let _ = tx.send(verify(&image, role, name.as_deref(), language));
                })
                .context("无法启动悬停提示核对，未点击")?;
            self.pending = Some(Pending { sample, result });
            return Ok(false);
        };
        let sample = &check.sample;
        if sample.video.seq >= captured.video.seq || sample.video.time >= captured.video.time {
            return Ok(false);
        }
        let rect = match check.result.try_recv() {
            Ok(result) => result?,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(_) => anyhow::bail!("悬停提示核对中断，未点击"),
        };
        ensure!(
            sample.video.time.elapsed() < Duration::from_secs(2)
                && same_label(&sample.original, &captured.original, rect),
            "悬停提示已变化或过期，未点击"
        );
        Ok(true)
    }
}

// Find the dark, gold-framed unit tooltip anchored at the lower right.
// Do not search the whole HUD for a name: the same words may be visible
// in the tracker, in chat, or on a nameplate even with no unit under the cursor.
fn panel(frame: &RgbaImage) -> Option<Rect> {
    let (w, h) = frame.dimensions();
    if w < 320 || h < 200 {
        return None;
    }
    let gold = |x, y| {
        let [r, g, b, _] = frame.get_pixel(x, y).0;
        r >= 100 && g >= 78 && b >= 42 && r.saturating_sub(g) >= 7 && g.saturating_sub(b) >= 7
    };
    let inset = (h / 300).clamp(2, 8);
    let mut lines = Vec::new();
    let left_edge = w * 3 / 4;
    for y in h * 2 / 3..h * 97 / 100 {
        let mut start = left_edge;
        for x in left_edge..w {
            if !gold(x, y) {
                if x >= w - w / 22 && x - start >= (h / 25).max(32) && start > left_edge {
                    lines.push((start, y, x));
                    if lines.len() > 48 {
                        return None;
                    }
                }
                start = x + 1;
            }
        }
    }
    let mut found: Option<Rect> = None;
    for &(l, t, r) in &lines {
        for &(left, b, right) in &lines {
            if b < h * 84 / 100
                || b < t + (h / 32).max(26)
                || b - t > h / 5
                || l.abs_diff(left) > 2 * inset
                || r.abs_diff(right) > 2 * inset
            {
                continue;
            }
            let side = |x: u32| {
                (x.saturating_sub(2 * inset)..=(x + 2 * inset).min(w - 1))
                    .any(|x| (t..b).filter(|&y| gold(x, y)).count() as u32 * 4 >= (b - t) * 3)
            };
            if !side(l) || !side(r) {
                continue;
            }
            let rect = [
                l.max(left) + inset,
                t + inset,
                r.min(right) - inset,
                b - inset,
            ];
            let [x0, y0, x1, y1] = rect;
            let mut dark = 0;
            for y in y0..y1 {
                for x in x0..x1 {
                    let [r, g, b, _] = frame.get_pixel(x, y).0;
                    dark += u32::from(r.max(g).max(b) < 110);
                }
            }
            if 2 * dark < (x1 - x0) * (y1 - y0) {
                continue;
            }
            // The top bevel may occupy more than one adjacent scanline.
            if let Some(prev) = found
                && prev
                    .into_iter()
                    .zip(rect)
                    .any(|(a, b)| a.abs_diff(b) > 2 * inset)
            {
                return None;
            }
            found = Some(rect);
        }
    }
    found
}

fn verify(frame: &RgbaImage, expected: &str, name: Option<&str>, language: &str) -> Result<Rect> {
    let rect @ [l, t, r, b] = panel(frame).context("右下角未找到清晰的 NPC 悬停提示，未点击")?;
    let _apartment = Apartment::new()?;
    let language = Language::CreateLanguage(&HSTRING::from(language))?;
    let engine =
        OcrEngine::TryCreateFromLanguage(&language).context("无法加载悬停提示 OCR，未点击")?;
    let crop = imageops::crop_imm(frame, l, t, r - l, b - t);
    let zoom = (OcrEngine::MaxImageDimension()? / (r - l).max(b - t)).clamp(1, 3);
    let pixels = imageops::resize(
        &*crop,
        (r - l) * zoom,
        (b - t) * zoom,
        imageops::FilterType::Triangle,
    );
    let mut lines = Vec::new();
    for row in ocr_pixels(&engine, pixels)?.Lines()? {
        lines.push(row.Text()?.to_string_lossy());
    }
    check_lines(&lines, expected, name, |heading| {
        // A thin tooltip font can make 鹫 unreadable. For a role-only order
        // the complete hovered name must then agree with the unique green
        // plate carrying the exact requested role in this same native frame.
        Ok(locate_named(&engine, frame, Some(heading))?.map(|hit| hit.role))
    })?;
    Ok(rect)
}

fn check_lines(
    lines: &[String],
    expected: &str,
    name: Option<&str>,
    plate_role: impl FnOnce(&str) -> Result<Option<&'static str>>,
) -> Result<()> {
    let rows: Vec<_> = lines.iter().map(|line| compact_name(line)).collect();
    for row in &rows {
        ensure!(
            !row.contains("玩家") && !row.contains("player"),
            "鼠标指向了玩家，未点击。请调整视角避开遮挡。"
        );
        ensure!(
            !matches!(row.as_str(), "尸体" | "死亡" | "corpse" | "dead")
                && !row.contains("的宠物")
                && !row.contains("(pet)"),
            "鼠标没有指向可互动的 NPC，未点击"
        );
    }
    let level = rows.iter().position(|row| {
        row.strip_prefix("等级")
            .or_else(|| row.strip_prefix("level"))
            .is_some_and(|value| {
                value
                    .trim_start_matches([':', '：'])
                    .starts_with(|c: char| {
                        c.is_ascii_digit() || matches!(c, '?' | '？' | '０'..='９')
                    })
            })
    });
    ensure!(
        matches!(level, Some(1 | 2)),
        "未读清 NPC 的姓名和等级提示，未点击"
    );
    let title = (level == Some(2)).then(|| rows[1].trim_matches(['<', '>', '＜', '＞']));
    let actual_role = title.and_then(role);
    let matches = if let Some(name) = name {
        let name = requested_name(name);
        !name.is_empty()
            && (expected == "友方 NPC"
                || expected == "飞行管理员"
                || actual_role.is_none_or(|actual| actual == expected))
            && (rows[0] == name || (expected == "友方 NPC" && title == Some(name.as_str())))
    } else if let Some(actual) = actual_role {
        actual == expected || expected == "飞行管理员"
    } else {
        // Speech aliases never apply to either OCR result.
        expected != "友方 NPC"
            && rows[0].chars().count() >= 2
            && requested_name(&rows[0]) == rows[0]
            && title.is_none_or(|s| s.ends_with("管理员") || s.ends_with("master"))
            && plate_role(&rows[0])?
                .is_some_and(|actual| actual == expected || expected == "飞行管理员")
    };
    ensure!(
        matches,
        "鼠标指向的 NPC 与指令不符，未点击。请调整视角避开遮挡。"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn only_the_tooltip_heading_can_identify_a_living_npc() {
        let check = |body: &str, role, name| {
            check_lines(
                &body.lines().map(str::to_string).collect::<Vec<_>>(),
                role,
                name,
                |_| Ok(None),
            )
        };
        let master = "杜 加 尔 · 朗 德 瑞 克\n<狮 鹫 管 理 员>\n等 级 55";
        assert!(check(master, "狮鹫管理员", Some("杜假尔朗德瑞克")).is_ok());
        assert!(check(master, "狮鹫管理员", None).is_ok());
        assert!(check(master, "双足飞龙管理员", None).is_err());
        assert!(check(master, "蝙蝠管理员", Some("杜加尔朗德瑞克")).is_err());
        assert!(check(master, "狮鹫管理员", Some("杜加尔")).is_err());
        let unclear = [
            "杜 加 尔 · 朗 德 瑞 克".into(),
            "狮 鸳 管 理 员".into(),
            "等 级 55".into(),
        ];
        assert!(check_lines(&unclear, "狮鹫管理员", None, |_| Ok(None)).is_err());
        assert!(
            check_lines(&unclear, "狮鹫管理员", None, |s| {
                assert_eq!(s, "杜加尔朗德瑞克");
                Ok(Some("狮鹫管理员"))
            })
            .is_ok()
        );
        assert!(
            check_lines(&unclear, "狮鹫管理员", None, |_| Ok(Some(
                "蝙蝠管理员"
            )))
            .is_err()
        );
        assert!(check("维尔\n杂 货 商\n等级 15", "友方 NPC", Some("杂货商")).is_ok());
        assert!(check("维尔\n等级 15", "友方 NPC", Some("维尔")).is_ok());
        for reason in [
            "维尔\n等 级 27 人 类 （ 玩 家 ）\n圣骑士\n联盟",
            "维尔\n等级 15\n尸体",
            "另一个名字\n等级 15\n维尔",
            "维尔\n公告",
            "维尔\n等级奖励",
            "",
        ] {
            assert!(check(reason, "友方 NPC", Some("维尔")).is_err());
        }
    }

    #[test]
    fn a_worker_result_requires_a_newer_frame_and_unchanged_ink() {
        use azeroth_companion::realtime::VideoFrame;
        use std::sync::Arc;
        let arrived = Instant::now() - Duration::from_millis(700);
        let photo = |seq: u64, bright| {
            let mut pixels = RgbaImage::new(80, 40);
            if bright {
                pixels.put_pixel(10, 14, Rgba([240; 4]));
            }
            QuestionFrame {
                original: Arc::new(pixels.clone()),
                video: Arc::new(VideoFrame {
                    seq,
                    time: arrived + Duration::from_millis(300 + 100 * seq),
                    preview: pixels,
                }),
            }
        };
        for visible in [true, false] {
            let mut hover = NpcHover::new("狮鹫管理员", None, "zh-Hans");
            assert!(!hover.ready(&photo(1, true), arrived).unwrap());
            assert!(hover.pending.is_none());
            let sample = photo(2, true);
            let (tx, result) = mpsc::sync_channel(1);
            tx.send(Ok([2, 10, 35, 21])).unwrap();
            hover.pending = Some(Pending {
                sample: sample.clone(),
                result,
            });
            assert!(!hover.ready(&sample, arrived).unwrap());
            assert_eq!(
                hover.ready(&photo(3, visible), arrived).ok(),
                visible.then_some(true)
            );
            assert!(
                hover
                    .ready(&sample, arrived - Duration::from_secs(3))
                    .is_err()
            );
        }
    }

    #[test]
    fn only_a_closed_tooltip_near_the_lower_right_is_considered() {
        for (w, h) in [(1280, 720), (1922, 1112)] {
            let mut frame = RgbaImage::new(w, h);
            let (l, t, r, b) = (w - 180, h - 155, w - 12, h - 80);
            let gold = Rgba([207, 169, 130, 255]);
            for x in l..=r {
                frame.put_pixel(x, t, gold);
                frame.put_pixel(x, b, gold);
            }
            assert!(panel(&frame).is_none());
            for y in t..=b {
                frame.put_pixel(l, y, gold);
                frame.put_pixel(r, y, gold);
            }
            let [left, top, right, bottom] = panel(&frame).unwrap();
            assert!(left > l && top > t && right <= r && bottom <= b);
            assert!(panel(&imageops::flip_horizontal(&frame)).is_none());
        }
        assert!(panel(&RgbaImage::new(0, 0)).is_none());
    }
}
