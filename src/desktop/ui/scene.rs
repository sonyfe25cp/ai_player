//! The empty preview shares the capture frame's proportions, so connecting a
//! window never moves the capture controls. Draw at the current display scale.
use super::*;
use egui::{Pos2, Rect, Shape};

pub(super) fn preview(ui: &mut Ui, watch: &mut crate::desktop::watch::Watch) {
    let width = ui.available_width();
    let size = vec2(width, width * 9. / 16.);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    if !ui.is_rect_visible(rect) || ui.input(|i| i.viewport().minimized == Some(true)) {
        watch.hide_preview();
        return;
    }
    let p = ui.painter_at(rect);
    if let Some(texture) = watch.preview(ui.ctx(), size) {
        p.rect_filled(rect, 10, BACKGROUND);
        let scale = (size / texture.size_vec2()).min_elem();
        let target = Rect::from_center_size(rect.center(), texture.size_vec2() * scale);
        egui::Image::new((texture.id(), target.size()))
            .corner_radius(9)
            .paint_at(ui, target);
        if let Some(info) = watch.frame_info() {
            response.on_hover_text(info);
        }
    } else {
        landscape(&p, rect);
    }
    p.rect_stroke(rect, 10, Stroke::new(1., LINE), egui::StrokeKind::Inside);
}

fn landscape(p: &egui::Painter, rect: Rect) {
    let point = |x: f32, y: f32| rect.left_top() + rect.size() * vec2(x, y);
    let rgb = Color32::from_rgb;
    p.rect_filled(rect, 10, rgb(27, 49, 60));
    let moon = point(0.64, 0.32);
    for (radius, opacity) in [(0.27, 5), (0.20, 8), (0.14, 12), (0.105, 21)] {
        p.circle_filled(
            moon,
            rect.height() * radius,
            Color32::from_rgba_unmultiplied(255, 218, 152, opacity),
        );
    }
    p.circle_filled(moon, rect.height() * 0.079, rgb(247, 212, 154));
    for i in 1..32 {
        let x = ((i * 79) % 101) as f32 / 105. + 0.02;
        let y = ((i * i * 17) % 47) as f32 / 110. + 0.05;
        p.circle_filled(
            point(x, y),
            if i % 4 == 0 { 1. } else { 0.55 },
            rgb(156, 178, 175),
        );
    }
    // A strip of trapezoids keeps the irregular ridges free of diagonal seams.
    let ridge = |points: &[(f32, f32)], bottom: f32, color| {
        let mut mesh = egui::Mesh::default();
        for &(x, y) in points {
            let n = mesh.vertices.len() as u32;
            mesh.colored_vertex(point(x, y), color);
            mesh.colored_vertex(point(x, bottom), color);
            if n > 0 {
                mesh.add_triangle(n - 2, n - 1, n);
                mesh.add_triangle(n, n - 1, n + 1);
            }
        }
        p.add(mesh);
    };
    ridge(
        &[
            (0., 0.44),
            (0.10, 0.49),
            (0.21, 0.34),
            (0.29, 0.46),
            (0.35, 0.4),
            (0.52, 0.61),
            (0.63, 0.50),
            (0.72, 0.58),
            (0.88, 0.36),
            (1., 0.45),
        ],
        0.75,
        rgb(55, 83, 89),
    );
    ridge(
        &[
            (0., 0.46),
            (0.16, 0.60),
            (0.31, 0.54),
            (0.51, 0.70),
            (0.7, 0.63),
            (0.79, 0.5),
            (0.84, 0.54),
            (1., 0.4),
        ],
        0.76,
        rgb(36, 67, 74),
    );
    p.rect_filled(
        Rect::from_min_max(point(0., 0.74), rect.max),
        egui::CornerRadius {
            nw: 0,
            ne: 0,
            sw: 10,
            se: 10,
        },
        rgb(40, 70, 77),
    );
    for i in 0..11 {
        let y = 0.75 + i as f32 * 0.021;
        let half = (11 - i) as f32 * 0.004;
        let x = 0.64 + (i as f32 * 2.4).sin() * 0.022;
        p.line_segment(
            [point(x - half, y), point(x + half, y)],
            Stroke::new(1., rgb(170, 151, 111)),
        );
    }
    let pine = |base: Pos2, height: f32, color| {
        let h = rect.height() * height;
        for (top, bottom, w) in [(1., 0.48, 0.13), (0.79, 0.22, 0.18), (0.58, 0., 0.23)] {
            p.add(Shape::convex_polygon(
                vec![
                    base - vec2(0., h * top),
                    base - vec2(w * h, h * bottom),
                    base + vec2(w * h, -h * bottom),
                ],
                color,
                Stroke::NONE,
            ));
        }
    };
    for (x, y, h) in [
        (0.045, 0.76, 0.4),
        (0.12, 0.78, 0.57),
        (0.19, 0.80, 0.33),
        (0.27, 0.83, 0.26),
        (0.33, 0.84, 0.12),
        (0.88, 0.76, 0.28),
        (0.95, 0.78, 0.44),
    ] {
        pine(point(x, y), h, rgb(16, 41, 46));
    }
    ridge(
        &[
            (0., 0.70),
            (0.15, 0.74),
            (0.24, 0.79),
            (0.34, 0.81),
            (0.48, 0.90),
            (0.57, 0.94),
        ],
        0.94,
        rgb(16, 41, 46),
    );
    ridge(
        &[(0.73, 0.83), (0.84, 0.74), (1., 0.68)],
        0.83,
        rgb(16, 41, 46),
    );
    // Mask the bottom corners where the shoreline meets the frame.
    p.rect_stroke(
        rect.expand(5.),
        15,
        Stroke::new(5., SIDEBAR),
        egui::StrokeKind::Inside,
    );
}
