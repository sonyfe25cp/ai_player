//! Two JPEGs from one capture. The second keeps HUD text at native resolution
//! even when the full window exceeds the overview's 1280 x 800 limit.
use super::capture::{Options, QuestionFrame};
use anyhow::Result;
use azeroth_companion::{realtime::VideoFrame, session_state::FrameStamp};
use image::{Rgba, RgbaImage, codecs::jpeg::JpegEncoder, imageops};
use std::sync::Arc;

const GAP: u32 = 8;

fn jpeg(image: &RgbaImage, quality: u8) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, quality).encode_image(image)?;
    Ok(bytes)
}

// Keep exactly what the user reviewed. Building the sheet on demand releases
// the native frame even if the consent prompt stays open for a long time.
pub(super) struct Frozen {
    pub(super) stamp: FrameStamp,
    pub(super) video: Arc<VideoFrame>,
    pub(super) details: RgbaImage,
}

impl Frozen {
    pub(super) fn new(frame: QuestionFrame, layout: &Options) -> Self {
        Self {
            stamp: frame.stamp(),
            video: frame.video,
            details: details(&frame.original, layout),
        }
    }

    pub(super) fn encode(&self) -> Result<Vec<Vec<u8>>> {
        encode_pair(&self.video.preview, &self.details)
    }
}

fn encode_pair(preview: &RgbaImage, sheet: &RgbaImage) -> Result<Vec<Vec<u8>>> {
    Ok(vec![jpeg(preview, 80)?, jpeg(sheet, 92)?])
}

pub(super) fn encode(
    preview: &RgbaImage,
    original: &RgbaImage,
    layout: &Options,
) -> Result<Vec<Vec<u8>>> {
    if original.width() < 200 || original.height() < 150 {
        return Ok(vec![jpeg(preview, 80)?]);
    }
    encode_pair(preview, &details(original, layout))
}

/// Only select a compact crop when we can locate the relevant UI on this
/// frame. An unrecognised layout must keep the general-purpose detail sheet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Focus {
    Player,
    Selection { top: u32, bottom: u32 },
}

pub(super) fn locate(image: &RgbaImage, layout: &Options) -> Option<Focus> {
    let (w, h) = image.dimensions();
    if w < 960 || h < 540 || (w as f32 / h as f32 - 1922.0 / 1112.0).abs() > 0.035 {
        return None;
    }
    let x = |n: u32| (w * n + 961) / 1922;
    let y = |n: u32| (h * n + 556) / 1112;
    let pixel = |x, y| image.get_pixel(x, y).0;
    // Character selection has a red enter button and a single light outline
    // around the selected row. Never assume a row index, even after scrolling.
    let red = |row| {
        (x(855)..x(1068))
            .filter(|&i| {
                let [r, g, b, _] = pixel(i, y(row));
                r > 110 && g < 60 && b < 55
            })
            .count()
    };
    if (1010..=1041)
        .step_by(2)
        .any(|row| red(row) > x(140) as usize)
    {
        let mut borders = Vec::new();
        for j in y(140)..y(920) {
            let bright = (x(1575)..x(1855))
                .step_by(3)
                .filter(|&i| {
                    let [r, g, b, _] = pixel(i, j);
                    r >= 160 && g >= 142 && b >= 115
                })
                .count();
            if bright * 4 > x(280) as usize {
                if let Some((_, end)) = borders.last_mut()
                    && j <= *end + 2
                {
                    *end = j;
                } else {
                    borders.push((j, j));
                }
            }
        }
        let [(top, _), (_, bottom)] = borders.as_slice() else {
            return None;
        };
        if (y(82)..=y(109)).contains(&(bottom - top)) {
            return Some(Focus::Selection {
                top: *top,
                bottom: *bottom,
            });
        }
        return None;
    }
    // Check the green health bar and its dark separator on this exact frame.
    // Do not require blue mana: the player may use rage or energy.
    let defaults = Options::game_layout();
    if layout.player != defaults.player
        || layout.minimap != defaults.minimap
        || layout.action_bar != defaults.action_bar
    {
        return None;
    }
    let green = |row| {
        (x(518)..x(638))
            .filter(|&i| {
                let [r, g, b, _] = pixel(i, y(row));
                g >= 105 && g.saturating_sub(r) >= 35 && g.saturating_sub(b) >= 60
            })
            .count()
    };
    if green(810) >= x(30) as usize && green(817) >= x(30) as usize && green(821) < x(10) as usize {
        return Some(Focus::Player);
    }
    // At zero health or in spirit form there may be no coloured fill.
    // The calibrated layout still has four thin bronze rails and dark edges.
    if (w, h) != (1922, 1112) {
        return None;
    }
    let bronze = |row| {
        (520..636)
            .filter(|&i| {
                let [r, g, b, _] = pixel(i, row);
                r >= 85 && r.saturating_sub(g) >= 11 && g.saturating_sub(b) >= 12
            })
            .count()
    };
    let rails = [787, 805, 821, 832]
        .iter()
        .all(|&j| bronze(j).max(bronze(j + 1)) >= 99);
    let edges = [789, 807, 820, 834]
        .iter()
        .filter(|&&j| bronze(j) < 15)
        .count();
    (rails && edges >= 3).then_some(Focus::Player)
}

fn selection_details(original: &RgbaImage, top: u32, bottom: u32) -> RgbaImage {
    let w = original.width();
    let row = imageops::crop_imm(
        original,
        w * 1545 / 1922,
        top,
        w * 335 / 1922,
        bottom - top + 1,
    )
    .to_image();
    let name = crop_native(original, [0.405, 0.859, 0.19, 0.084], 900, 220);
    let large = enlarge(&row, if row.width() <= 500 { 2 } else { 1 });
    let mut sheet = RgbaImage::from_pixel(
        large.width().max(row.width() + GAP + name.width()),
        large.height() + GAP + row.height().max(name.height()),
        Rgba([18, 21, 25, 255]),
    );
    imageops::replace(&mut sheet, &row, 0, 0);
    imageops::replace(&mut sheet, &name, (row.width() + GAP).into(), 0);
    imageops::replace(
        &mut sheet,
        &large,
        0,
        (row.height().max(name.height()) + GAP).into(),
    );
    sheet
}

/// Only classify an actual filled segment on the lower rail of the standard
/// player frame. Colour alone is never sufficient to classify a character.
pub(super) fn energy_bar(image: &RgbaImage, layout: &Options) -> bool {
    if image.dimensions() != (1922, 1112) || locate(image, layout) != Some(Focus::Player) {
        return false;
    }
    let yellow = |row| {
        (520..637)
            .filter(|&x| {
                let [r, g, b, _] = image.get_pixel(x, row).0;
                r > 150 && g > 120 && g.saturating_sub(b) > 70 && r.saturating_sub(b) > 90
            })
            .count()
    };
    yellow(825) >= 22 && yellow(829) >= 22 && yellow(821) < 10
}

/// Identity and location questions only need the overview for context. Reserve
/// most of the byte budget for the native text, portrait and ability icons.
pub(super) fn encode_focused(
    preview: &RgbaImage,
    original: &RgbaImage,
    layout: &Options,
    focus: Focus,
) -> Result<Vec<Vec<u8>>> {
    const BUDGET: usize = 200_000;
    let scale = (640.0 / preview.width() as f64).min(400.0 / preview.height() as f64);
    let thumbnail = (scale < 1.0).then(|| {
        let size = |n| ((n as f64 * scale).round() as u32).max(1);
        imageops::thumbnail(preview, size(preview.width()), size(preview.height()))
    });
    let view = thumbnail.as_ref().unwrap_or(preview);
    let mut overview = jpeg(view, 54)?;
    if original.width() < 200 || original.height() < 150 {
        return Ok(vec![overview]);
    }
    let sheet = match focus {
        Focus::Player => focused_details(original, layout),
        Focus::Selection { top, bottom } => selection_details(original, top, bottom),
    };
    let mut hud = jpeg(&sheet, 82)?;
    if overview.len() + hud.len() > BUDGET {
        // At most one more pass for busy backgrounds. Keep dimensions and a
        // quality floor even on unusually noisy or very high-resolution HUDs.
        if overview.len() > 45_000 {
            let quality = (52 * 45_000 / overview.len()).clamp(18, 50) as u8;
            overview = jpeg(view, quality)?;
        }
        let available = BUDGET.saturating_sub(overview.len());
        if hud.len() > available {
            let quality = (76 * available / hud.len()).clamp(38, 76) as u8;
            hud = jpeg(&sheet, quality)?;
        }
    }
    Ok(vec![overview, hud])
}

fn crop_native(source: &RgbaImage, [x, y, w, h]: [f32; 4], max_w: u32, max_h: u32) -> RgbaImage {
    // Cap the extent, never shrink the pixels. A miscalibrated 8K window
    // should not produce several additional full-size buffers.
    let bounds = |start: f32, length: f32, total: u32, limit: u32| {
        let start = ((start * total as f32).round() as u32).min(total - 1);
        let len = ((length * total as f32).round() as u32).clamp(1, limit.min(total - start));
        (start, len)
    };
    let (left, width) = bounds(x, w, source.width(), max_w);
    let (top, height) = bounds(y, h, source.height(), max_h);
    imageops::crop_imm(source, left, top, width, height).to_image()
}

fn enlarge(image: &RgbaImage, zoom: u32) -> RgbaImage {
    imageops::resize(
        image,
        image.width() * zoom,
        image.height() * zoom,
        imageops::FilterType::CatmullRom,
    )
}

fn focused_details(source: &RgbaImage, layout: &Options) -> RgbaImage {
    let player = crop_native(source, layout.player, 480, 240);
    let title = crop_native(source, layout.minimap, 256, 64);
    let bar = crop_native(source, layout.action_bar, 2560, 290);
    let enlarged = enlarge(&player, 3);
    let title_zoom = enlarge(&title, 4);
    let title_x = player.width() + GAP;
    let middle = player
        .height()
        .max(title.height() + GAP + title_zoom.height())
        + GAP;
    let bottom = middle + enlarged.height() + GAP;
    let width = (title_x + title_zoom.width())
        .max(enlarged.width())
        .max(bar.width().div_ceil(2));
    let mut sheet = RgbaImage::from_pixel(
        width,
        bottom + bar.height() * 2 + GAP,
        Rgba([18, 21, 25, 255]),
    );
    imageops::replace(&mut sheet, &player, 0, 0);
    imageops::replace(&mut sheet, &title, title_x.into(), 0);
    imageops::replace(
        &mut sheet,
        &title_zoom,
        title_x.into(),
        (title.height() + GAP).into(),
    );
    imageops::replace(&mut sheet, &enlarged, 0, middle.into());
    place_bar(&mut sheet, &bar, bottom);
    sheet
}

pub(super) fn details(source: &RgbaImage, layout: &Options) -> RgbaImage {
    let crop = |region, width, height| crop_native(source, region, width, height);
    let player = crop(layout.player, 384, 200);
    let zoom = if player.width() <= 260 { 3 } else { 2 };
    let enlarged = enlarge(&player, zoom);
    let defaults = Options::game_layout();
    // The calibrated OCR boxes tightly wrap text. Include the portrait,
    // target level and the full right-hand list in the default layout.
    let target = crop(
        if layout.target == defaults.target {
            [0.652, 0.682, 0.134, 0.122]
        } else {
            layout.target
        },
        560,
        240,
    );
    let map = crop(
        if layout.minimap == defaults.minimap {
            [0.875, 0.025, 0.125, 0.048]
        } else {
            layout.minimap
        },
        520,
        210,
    );
    // The default minimap title is only 16 px high. Keep the original
    // strip and use the remaining space below the bars for a closer look.
    let title = crop(layout.minimap, 160, 40);
    let title_zoom = enlarge(&title, 4);
    let tracker = crop(
        if layout.tracker == defaults.tracker {
            [0.807, 0.08, 0.193, 0.74]
        } else {
            layout.tracker
        },
        640,
        1080,
    );
    let bar = crop(layout.action_bar, 1920, 290);
    let split = bar.width().div_ceil(2);
    let right = (player.width() + GAP + target.width())
        .max(enlarged.width())
        .max(title_zoom.width())
        .max(split)
        + GAP;
    let middle = player.height().max(target.height()) + GAP;
    let bottom = middle + enlarged.height() + GAP;
    let title_y = bottom + bar.height() * 2 + GAP * 2;
    let mut sheet = RgbaImage::from_pixel(
        right + map.width().max(tracker.width()),
        (title_y + title_zoom.height()).max(map.height() + GAP + tracker.height()),
        Rgba([18, 21, 25, 255]),
    );
    imageops::replace(&mut sheet, &player, 0, 0);
    imageops::replace(&mut sheet, &target, (player.width() + GAP).into(), 0);
    imageops::replace(&mut sheet, &enlarged, 0, middle.into());
    imageops::replace(&mut sheet, &map, right.into(), 0);
    imageops::replace(&mut sheet, &title_zoom, 0, title_y.into());
    imageops::replace(
        &mut sheet,
        &tracker,
        right.into(),
        (map.height() + GAP).into(),
    );
    place_bar(&mut sheet, &bar, bottom);
    sheet
}

fn place_bar(sheet: &mut RgbaImage, bar: &RgbaImage, bottom: u32) {
    let split = bar.width().div_ceil(2);
    for x in [0, split] {
        if x < bar.width() {
            let part = imageops::crop_imm(bar, x, 0, split.min(bar.width() - x), bar.height());
            let y = if x == 0 {
                bottom
            } else {
                bottom + bar.height() + GAP
            };
            imageops::replace(sheet, &*part, 0, y.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_only_one_complete_highlight_and_preserves_its_text() {
        let mut frame = RgbaImage::new(1922, 1112);
        let options = Options::game_layout();
        let line = |img: &mut RgbaImage, y| {
            for x in 1560..1860 {
                img.put_pixel(x, y, Rgba([193, 171, 150, 255]));
            }
        };
        line(&mut frame, 561);
        line(&mut frame, 562);
        line(&mut frame, 654);
        // Without the enter button a bright pair of lines is ambiguous.
        assert_eq!(locate(&frame, &options), None);
        for x in 855..1068 {
            frame.put_pixel(x, 1012, Rgba([190, 20, 12, 255]));
        }
        let Some(Focus::Selection { top, bottom }) = locate(&frame, &options) else {
            panic!("expected a selected row");
        };
        assert_eq!((top, bottom), (561, 654));
        frame.put_pixel(1640, 583, Rgba([245, 220, 10, 255]));
        frame.put_pixel(946, 977, Rgba([244, 212, 12, 255]));
        let sheet = selection_details(&frame, top, bottom);
        assert_eq!(sheet[(95, 22)], frame[(1640, 583)]);
        assert_eq!(sheet[(343 + 946 - 778, 977 - 955)], frame[(946, 977)]);
        line(&mut frame, 370);
        line(&mut frame, 463);
        assert_eq!(locate(&frame, &options), None);
        assert_eq!(locate(&RgbaImage::new(1, 1), &options), None);
    }

    #[test]
    fn only_recognized_player_layouts_get_the_small_overview() {
        let mut frame = RgbaImage::new(1922, 1112);
        let mut options = Options::game_layout();
        for x in 518..638 {
            for y in 809..819 {
                frame.put_pixel(x, y, Rgba([20, 182, 32, 255]));
            }
        }
        assert_eq!(locate(&frame, &options), Some(Focus::Player));
        options.minimap[0] = 0.55;
        assert_eq!(locate(&frame, &options), None);
        let green = RgbaImage::from_pixel(1922, 1112, Rgba([20, 182, 32, 255]));
        assert_eq!(locate(&green, &Options::game_layout()), None);
    }

    #[test]
    fn energy_requires_a_separate_lower_bar_on_a_recognized_player_frame() {
        let mut frame = RgbaImage::new(1922, 1112);
        let opts = Options::game_layout();
        for x in 518..638 {
            for y in 809..819 {
                frame.put_pixel(x, y, Rgba([20, 179, 37, 255]));
            }
        }
        assert!(!energy_bar(&frame, &opts));
        for x in 518..638 {
            for y in 825..831 {
                frame.put_pixel(x, y, Rgba([230, 195, 15, 255]));
            }
        }
        assert!(energy_bar(&frame, &opts));
        for x in 518..638 {
            frame.put_pixel(x, 821, Rgba([230, 195, 15, 255]));
        }
        assert!(!energy_bar(&frame, &opts));
    }

    #[test]
    fn empty_player_bars_need_all_four_separate_borders() {
        let mut frame = RgbaImage::new(1922, 1112);
        let options = Options::game_layout();
        for y in [787, 806, 821, 833] {
            assert_eq!(locate(&frame, &options), None);
            for x in 520..636 {
                frame.put_pixel(x, y, Rgba([128, 99, 65, 255]));
            }
        }
        assert_eq!(locate(&frame, &options), Some(Focus::Player));
        for y in 787..835 {
            for x in 520..636 {
                frame.put_pixel(x, y, Rgba([128, 99, 65, 255]));
            }
        }
        assert_eq!(locate(&frame, &options), None);
    }

    #[test]
    fn focused_sheet_preserves_full_player_title_and_both_bar_halves() {
        let frame = RgbaImage::from_fn(1922, 1112, |x, y| {
            Rgba([x as u8, y as u8, (x >> 8) as u8, 255])
        });
        let sheet = focused_details(&frame, &Options::game_layout());
        assert_eq!(sheet.dimensions(), (660, 680));
        for (origin, source, size) in [
            ((0, 0), (444, 764), (220, 100)),
            ((228, 0), (1723, 35), (101, 16)),
            ((0, 416), (344, 984), (616, 128)),
            ((0, 552), (960, 984), (616, 128)),
        ] {
            let tile = |img, (x, y)| imageops::crop_imm(img, x, y, size.0, size.1).to_image();
            assert_eq!(tile(&sheet, origin), tile(&frame, source));
        }
        // The enlarged player and title start at (0,108) and (228,24).
        assert_eq!(sheet[(1, 109)], frame[(444, 764)]);
        assert_eq!(sheet[(229, 25)], frame[(1723, 35)]);
    }

    #[test]
    fn focused_pair_keeps_the_full_window_and_limits_bytes_on_a_textured_scene() {
        let frame = RgbaImage::from_fn(1922, 1112, |x, y| {
            let n = ((x / 3) + (y / 3) * 641).wrapping_mul(2_654_435_761);
            Rgba([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, 255])
        });
        let preview = imageops::thumbnail(&frame, 1280, 741);
        let pair =
            encode_focused(&preview, &frame, &Options::game_layout(), Focus::Player).unwrap();
        let bytes = pair.iter().map(Vec::len).sum::<usize>();
        assert!(bytes <= 200_000, "encoded {bytes} bytes");
        assert_eq!(pair.len(), 2);
        for (jpeg, size) in pair.iter().zip([(640, 371), (660, 680)]) {
            assert_eq!(
                image::load_from_memory(jpeg)
                    .unwrap()
                    .into_rgb8()
                    .dimensions(),
                size
            );
        }
    }

    #[test]
    fn configured_regions_keep_native_pixels_even_at_frame_edges() {
        let frame = RgbaImage::from_fn(901, 550, |x, y| Rgba([x as u8, y as u8, 42, 255]));
        let layout = Options {
            player: [0.1, 0.1, 0.2, 0.2],
            target: [0.5, 0.1, 0.2, 0.2],
            minimap: [0.8, 0.02, 0.2, 0.1],
            tracker: [0.8, 0.3, 0.2, 0.6],
            action_bar: [0.0, 0.9, 1.0, 0.1],
            ..Options::default()
        };
        let sheet = details(&frame, &layout);
        let focused = focused_details(&frame, &layout);
        assert_eq!(focused[(0, 0)], frame[(90, 55)]);
        assert_eq!(focused[(188, 0)], frame[(721, 11)]);
        assert_eq!(focused[(449, focused.height() - 1)], frame[(900, 549)]);
        assert_eq!(sheet[(0, 0)], frame[(90, 55)]);
        assert_eq!(sheet[(188, 0)], frame[(451, 55)]);
        assert_eq!(sheet[(648, 0)], frame[(721, 11)]);
        assert_eq!(sheet[(648, 63)], frame[(721, 165)]);
        assert_eq!(sheet[(449, 573)], frame[(900, 549)]);
        let edge = Options {
            player: [1., 1., 0., 0.],
            ..layout
        };
        assert_eq!(details(&frame, &edge)[(0, 0)], frame[(900, 549)]);
        assert_eq!(focused_details(&frame, &edge)[(0, 0)], frame[(900, 549)]);
    }
}
