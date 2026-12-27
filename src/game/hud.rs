//! Pixel readers for the configured WoW frame layout.
use image::RgbaImage;

#[derive(Clone, Copy, PartialEq)]
enum Pixel {
    Health,
    Mana,
    Empty,
    Other,
}

fn classify([r, g, b, _]: [u8; 4]) -> Pixel {
    if g >= 105 && g.saturating_sub(r) >= 35 && g.saturating_sub(b) >= 60 {
        Pixel::Health
    } else if b >= 115 && b.saturating_sub(g) >= 35 && b.saturating_sub(r) >= 65 {
        Pixel::Mana
    } else if (10..=78).contains(&r) && g <= 60 && b <= 45 && r + 4 >= g && g + 5 >= b {
        Pixel::Empty
    } else {
        Pixel::Other
    }
}

/// Only use the configured target frame, at its native capture dimensions.
/// Gold frame lines bound the left-aligned health fill and empty background.
pub fn target_health(image: &RgbaImage) -> Option<u8> {
    if image.dimensions() != (1922, 1112) {
        return None;
    }
    let width = 118;
    let mut filled = 0;
    let mut empty = 0;
    for x in 1286..1286 + width {
        let agrees = |kind| {
            (807..817)
                .filter(|&y| classify(image.get_pixel(x, y).0) == kind)
                .count()
                >= 7
        };
        if agrees(Pixel::Health) {
            if empty > 0 {
                return None;
            }
            filled += 1;
        } else if agrees(Pixel::Empty) {
            empty += 1;
        }
    }
    (width - filled - empty <= width / 12)
        .then_some((100 * filled / width).max(u32::from(filled > 0)) as u8)
}

fn combat_rim(image: &RgbaImage, x: u32) -> bool {
    image.dimensions() == (1922, 1112)
        && (x + 9..x + 53)
            .flat_map(|x| (776..791).map(move |y| (x, y)))
            .filter(|&(x, y)| {
                let [r, g, b, _] = image.get_pixel(x, y).0;
                r >= 160 && r.saturating_sub(g) >= 80 && r.saturating_sub(b) >= 80
            })
            .count()
            >= 35
}

pub fn player_in_combat(image: &RgbaImage) -> bool {
    combat_rim(image, 448)
}

pub fn target_engaged(image: &RgbaImage) -> bool {
    player_in_combat(image) && combat_rim(image, 1407)
}

pub fn native_player_health(image: &RgbaImage) -> Option<u8> {
    if image.dimensions() != (1922, 1112) {
        return None;
    }
    let width = 118;
    let mut green = 0;
    let mut empty = 0;
    for x in 519..519 + width {
        let count = |kind| {
            (809..818)
                .filter(|&y| classify(image.get_pixel(x, y).0) == kind)
                .count()
        };
        if count(Pixel::Health) >= 6 && empty == 0 {
            green += 1;
        } else if count(Pixel::Empty) >= 6 {
            empty += 1;
        }
    }
    (green > 0 && width - green - empty <= width / 12).then_some((100 * green / width) as u8)
}

/// Rogue energy uses the lower player bar. Require an independently visible
/// player health bar and a contiguous yellow fill or dark empty background.
pub fn rogue_energy(image: &RgbaImage) -> Option<u8> {
    native_player_health(image)?;
    let (mut filled, mut empty) = (0, 0);
    for x in 519..637 {
        let mut yellow = 0;
        let mut dark = 0;
        for y in 825..831 {
            let p @ [r, g, b, _] = image.get_pixel(x, y).0;
            if r >= 140 && g >= 105 && g.saturating_sub(b) >= 65 && r.abs_diff(g) <= 90 {
                yellow += 1;
            } else if classify(p) == Pixel::Empty {
                dark += 1;
            }
        }
        if yellow >= 4 {
            if empty != 0 {
                return None;
            }
            filled += 1;
        } else if dark >= 4 {
            empty += 1;
        }
    }
    (filled + empty >= 114).then_some((filled * 100 / 118) as u8)
}

pub fn read(image: &RgbaImage) -> Option<[u8; 2]> {
    let (w, h) = image.dimensions();
    if w < 800 || (w as f32 / h as f32 - 1922.0 / 1112.0).abs() > 0.035 {
        return None;
    }
    let x = |n: u32| (w * n + 961) / 1922;
    let y = |n: u32| (h * n + 556) / 1112;
    let columns = x(518) + 1..x(638) - 1;
    let width = columns.len();
    let pixel = |x, y| classify(image.get_pixel(x, y).0);
    // A continuous patch spanning both rows is not a pair of bars.
    if columns
        .clone()
        .filter(|&x| matches!(pixel(x, y(821)), Pixel::Health | Pixel::Mana))
        .count()
        > width / 8
    {
        return None;
    }
    let bar = |color, rows: std::ops::Range<u32>| {
        let (mut filled, mut empty) = (0, 0);
        for x in columns.clone() {
            let count = |kind| rows.clone().filter(|&y| pixel(x, y) == kind).count();
            if count(color) * 3 >= rows.len() * 2 {
                if empty > 0 {
                    return None;
                } // fill must be contiguous and left-aligned
                filled += 1;
            } else if count(Pixel::Empty) * 3 >= rows.len() * 2 {
                empty += 1;
            }
        }
        // A completely empty or covered bar cannot establish the player's identity.
        (filled >= 3 && width - filled - empty <= width / 12)
            .then_some((100 * filled / width) as u8)
    };
    Some([
        bar(Pixel::Health, y(809)..y(818))?,
        bar(Pixel::Mana, y(825)..y(831))?,
    ])
}
