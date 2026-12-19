use super::{Update::*, *};
use image::{Rgba, RgbaImage};

const SIZE: (u32, u32) = (1920, 1080);
const FRAME: Duration = Duration::from_millis(80);

// A textured stone on an otherwise unchanging road. No game window, timers,
// model service or desktop input are involved in the sequence.
fn road(start: Instant, n: u32, x: i32, y: i32) -> VideoFrame {
    let mut preview = RgbaImage::new(400, 240);
    for dy in -9_i32..=9 {
        for dx in -9_i32..=9 {
            let value = 20 + (dx * dy * 19 + dx * 79 + dy * 13).rem_euclid(180) as u8;
            let v = value + (n % 8) as u8;
            preview.put_pixel((x + dx) as u32, (y + dy) as u32, Rgba([v, v, v, 255]));
        }
    }
    VideoFrame {
        seq: 1 + u64::from(n),
        time: start + n * FRAME,
        preview,
    }
}

fn start(at: Instant, x: i32) -> Travel {
    Travel::start(
        &road(at, 0, x, 96),
        SIZE,
        ((x * 1000 / 400) as u16, 400),
        800,
        at,
        at + Duration::from_secs(600),
    )
    .unwrap()
}

#[test]
fn one_press_crosses_many_old_move_deadlines_and_brakes_before_the_marker() {
    let at = Instant::now();
    let mut run = start(at, 200);
    let mut marks = 0;
    for n in 1..=45 {
        let frame = road(at, n, 200, 96 + n as i32);
        let now = frame.time + Duration::from_millis(20);
        assert!(now < run.until);
        match run.update(&frame, SIZE, now) {
            Renew(None) => {
                assert_eq!(run.until, frame.time + LEASE);
                assert_eq!(
                    run.update(&frame, SIZE, now + Duration::from_millis(20)),
                    Wait
                );
                assert_eq!(run.until, frame.time + LEASE);
                marks += 1;
            }
            Brake("已接近画面地标") => {
                assert!((40..=42).contains(&marks));
                assert!(run.landmark.position().1 < 580);
                return;
            }
            other => panic!("frame {n}: {other:?}"),
        }
    }
    panic!("failed to brake");
}

#[test]
fn drift_uses_a_bounded_turn_then_tracks_shift_without_chatter() {
    let at = Instant::now();
    for (x, key) in [(160, "A"), (240, "D")] {
        let mut run = start(at, x);
        for (n, pos) in [(1, x), (2, x), (3, 201), (4, 199), (5, 202), (6, 198)] {
            let frame = road(at, n, pos, 96 + n as i32);
            let pulse = (n == 1).then_some((key, Duration::from_millis(28)));
            assert_eq!(run.update(&frame, SIZE, frame.time), Renew(pulse));
        }
    }
    let mut fast = start(at, 160);
    fast.turn_ms = 100;
    let f = road(at, 1, 160, 97);
    assert_eq!(fast.update(&f, SIZE, f.time), Renew(None));
}

#[test]
fn full_preview_tracks_fractional_motion_with_perspective_growth() {
    let at = Instant::now();
    let ground = |n: u32| {
        let mut preview = RgbaImage::new(1280, 720);
        let cy = 288. + n as f32 * 2.;
        let scale = 1. + n as f32 * 0.018;
        for y in cy as u32 - 50..cy as u32 + 50 {
            for x in 590..690 {
                let u = (x as f32 - 640.) / scale;
                let v = (y as f32 - cy) / scale;
                let gray = (120.
                    + 55. * (u * 0.32 + v * 0.15).sin()
                    + 38. * (v * 0.47).cos()
                    + 30. * (u * v * 0.02).sin()) as u8;
                preview.put_pixel(x, y, Rgba([gray, gray, gray, 255]));
            }
        }
        VideoFrame {
            seq: 1 + u64::from(n),
            time: at + n * FRAME,
            preview,
        }
    };
    let mut run = Travel::start(&ground(0), SIZE, (500, 400), 800, at, at + MAX_TRAVEL).unwrap();
    // Two physical pixels per frame is less than the tracker sampling stride.
    for n in 1..=40 {
        let frame = ground(n);
        assert_eq!(
            run.update(&frame, SIZE, frame.time),
            Renew(None),
            "frame {n}"
        );
        let actual = (288 + 2 * n) * 1000 / 720;
        assert!(
            run.landmark.position().1.abs_diff(actual as i32) < 15,
            "frame {n}"
        );
    }
}

#[test]
fn static_or_retreating_landmarks_and_occlusions_cannot_sustain_progress() {
    let at = Instant::now();
    let mut run = start(at, 200);
    for n in 1..=9 {
        let f = road(at, n, 200, 96);
        let update = run.update(&f, SIZE, f.time);
        if n < 9 {
            assert_eq!(update, Renew(None));
        } else {
            assert_eq!(update, Brake("地标未持续接近，可能受阻"));
        }
    }
    for (x, y) in [(200, 89), (260, 102)] {
        let f = road(at, 1, x, y);
        assert!(matches!(start(at, 200).update(&f, SIZE, f.time), Brake(_)));
    }
}

#[test]
fn stale_reordered_or_resized_frames_never_extend_key_lifetime() {
    let at = Instant::now();
    let mut run = start(at, 200);
    let mut f = road(at, 1, 200, 98);
    f.seq = 1;
    assert_eq!(run.update(&f, SIZE, f.time), Wait);
    f.seq = 2;
    f.time = at;
    assert_eq!(run.update(&f, SIZE, at + FRAME), Wait);
    assert_eq!(run.until, at + LEASE);
    assert!(matches!(run.update(&f, SIZE, at + LEASE), Brake(_)));
    f.time = at + Duration::from_millis(10);
    assert!(matches!(
        start(at, 200).update(&f, SIZE, at + MAX_AGE + FRAME / 2),
        Brake(_)
    ));
    assert!(matches!(
        start(at, 200).update(&f, (1280, 720), f.time),
        Brake(_)
    ));
    f.preview = RgbaImage::new(800, 480);
    assert!(matches!(start(at, 200).update(&f, SIZE, f.time), Brake(_)));
}

#[test]
fn no_press_for_flat_or_ambiguous_ground_old_frames_or_expiring_order() {
    let at = Instant::now();
    let mut f = road(at, 0, 200, 96);
    let check =
        |f: &VideoFrame, now, limit| Travel::start(f, SIZE, (500, 400), 800, now, limit).is_none();
    assert!(check(&f, at + LEASE, at + MAX_TRAVEL));
    assert!(check(&f, at, at + LEASE));
    f.preview = RgbaImage::new(400, 240);
    assert!(check(&f, at, at + MAX_TRAVEL));
    f.preview = RgbaImage::from_fn(400, 240, |x, y| Rgba([((x + y) % 2 * 200) as u8; 4]));
    assert!(check(&f, at, at + MAX_TRAVEL));
}

#[test]
fn every_lease_is_clipped_to_the_action_and_order_deadlines() {
    let at = Instant::now();
    for budget in [Duration::from_secs(600), Duration::from_millis(850)] {
        let f = road(at, 0, 200, 96);
        let mut run = Travel::start(&f, SIZE, (500, 400), 800, at, at + budget).unwrap();
        let end = at + MAX_TRAVEL.min(budget);
        for n in 1..=75 {
            let frame = road(at, n, 200, 96 + (n / 3) as i32);
            if frame.time >= end {
                assert_eq!(run.until, end);
                assert_eq!(run.update(&frame, SIZE, frame.time), Brake("本段已到时限"));
                break;
            }
            assert_eq!(run.update(&frame, SIZE, frame.time), Renew(None));
            assert!(run.until <= end);
        }
    }
}
