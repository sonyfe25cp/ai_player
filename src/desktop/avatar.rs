use eframe::egui::{self, Color32, Rect, Stroke, Vec2, pos2, vec2};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Mood {
    #[default]
    Idle,
    Listening,
    Thinking,
    Speaking,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Skin {
    Lantern,
    Glacier,
}

impl Skin {
    pub fn name(self) -> &'static str {
        match self {
            Self::Lantern => "苔金旅人",
            Self::Glacier => "冰蓝旅人",
        }
    }
    pub fn colors(self) -> (Color32, Color32, Color32) {
        match self {
            Self::Lantern => (
                Color32::from_rgb(224, 186, 110),
                Color32::from_rgb(66, 102, 88),
                Color32::from_rgb(31, 56, 57),
            ),
            Self::Glacier => (
                Color32::from_rgb(142, 223, 255),
                Color32::from_rgb(89, 102, 157),
                Color32::from_rgb(37, 50, 77),
            ),
        }
    }
}

pub fn draw(ui: &mut egui::Ui, size: f32, skin: Skin, mood: Mood) {
    let (area, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    if !ui.is_rect_visible(area) || ui.input(|i| i.viewport().minimized == Some(true)) {
        return;
    }
    let (accent, light, shadow) = skin.colors();
    let time = ui.input(|input| input.time) as f32;
    let unit = size / 128.0;
    let lift = (time * if mood == Mood::Listening { 4.0 } else { 1.9 }).sin() * 3.0;
    let point = |horizontal, vertical| area.min + vec2(horizontal, vertical + lift) * unit;
    let paint = ui.painter();
    paint.circle_filled(
        point(64.0, 62.0),
        48.0 * unit,
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 19),
    );
    paint.circle_stroke(
        point(64.0, 62.0),
        48.0 * unit,
        Stroke::new(unit, accent.gamma_multiply(0.5)),
    );
    for angle in [0.0_f32, 2.1, 4.2] {
        let orbit = angle + time * if mood == Mood::Thinking { 3.0 } else { 0.55 };
        paint.circle_filled(
            point(64.0 + orbit.cos() * 51.0, 60.0 + orbit.sin() * 45.0),
            2.2 * unit,
            accent,
        );
    }
    paint.add(egui::Shape::convex_polygon(
        vec![
            point(36.0, 89.0),
            point(64.0, 76.0),
            point(92.0, 89.0),
            point(100.0, 108.0),
            point(28.0, 108.0),
        ],
        shadow,
        Stroke::new(unit, light),
    ));
    paint.add(egui::Shape::convex_polygon(
        vec![
            point(33.0, 65.0),
            point(35.0, 45.0),
            point(49.0, 32.0),
            point(66.0, 23.0),
            point(88.0, 41.0),
            point(95.0, 65.0),
            point(84.0, 83.0),
            point(43.0, 83.0),
        ],
        light,
        Stroke::new(1.5 * unit, accent),
    ));
    paint.circle(
        point(64.0, 64.0),
        21.0 * unit,
        Color32::from_rgb(25, 31, 39),
        Stroke::new(1.5 * unit, shadow),
    );
    paint.circle_filled(point(66.0, 37.0), 3.0 * unit, accent);
    let blinking = time % 4.4 > 4.23;
    for center in [55.0, 73.0] {
        if blinking {
            paint.line_segment(
                [point(center - 3.0, 60.0), point(center + 3.0, 60.0)],
                Stroke::new(1.3 * unit, accent),
            );
        } else {
            paint.circle_filled(point(center, 60.0), 2.7 * unit, accent);
        }
    }
    if mood == Mood::Speaking {
        paint.rect_filled(
            Rect::from_center_size(
                point(64.0, 73.0),
                vec2(8.0, 3.0 + (time * 20.0).sin().abs() * 7.0) * unit,
            ),
            3,
            accent,
        );
    } else {
        paint.line_segment(
            [point(60.0, 71.0), point(68.0, 71.0)],
            Stroke::new(1.6 * unit, accent),
        );
    }
    let lantern = point(96.0, 94.0);
    paint.circle_filled(lantern, 12.0 * unit, accent.gamma_multiply(0.27));
    paint.rect_filled(
        Rect::from_center_size(lantern, vec2(9.0, 13.0) * unit),
        3,
        accent,
    );
    paint.line_segment(
        [
            pos2(lantern.x, lantern.y - 9.0 * unit),
            pos2(lantern.x, lantern.y + 6.0 * unit),
        ],
        Stroke::new(unit, shadow),
    );
    // The idle orbit is slow. Keep the tighter cadence for speech and
    // listening; capture and controls schedule their own updates.
    let interval = if mood == Mood::Idle { 120 } else { 50 };
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(interval));
}
