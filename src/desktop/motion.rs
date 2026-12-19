//! Smooth default motion and optional portable v1 profiles. This module only
//! computes timed window pixels.
//! v1: https://github.com/sonyfe25cp/input-motion-profile/blob/main/motionprofile/model.py
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{fs::File, io::Read, path::Path, time::Duration};

#[derive(Clone, Debug, Default)]
pub(super) struct Profile {
    bands: Option<[Band; 3]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Point {
    pub time: Duration,
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Band {
    ms: f64,
    along: [f64; 9],
    across: [f64; 9],
}

impl Profile {
    pub fn load(path: &Path) -> Result<Self> {
        let file = File::open(path).context("无法打开鼠标轨迹文件")?;
        ensure!(file.metadata()?.is_file(), "请选择轨迹模型文件");
        Self::read(file)
    }

    fn read(reader: impl Read) -> Result<Self> {
        #[derive(Deserialize)]
        struct Model {
            version: u8,
            bands: [Band; 3],
            #[serde(default)]
            typing: Typing,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Typing {
            dwell_ms: Vec<f64>,
            interval_ms: Vec<f64>,
        }

        let mut bytes = Vec::new();
        reader.take(8193).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 8192, "轨迹文件不能超过 8 KiB");
        let data: Model = serde_json::from_slice(&bytes).context("轨迹文件的 JSON 格式无效")?;
        ensure!(data.version == 1, "仅支持 v1 轨迹模型");
        for band in &data.bands {
            ensure!(
                (30.0..=4000.0).contains(&band.ms)
                    && band
                        .along
                        .iter()
                        .chain(&band.across)
                        .all(|n| n.abs() <= 2.0)
                    && band.along[0] == 0.0
                    && band.along[8] == 1.0
                    && band.across[0] == 0.0
                    && band.across[8] == 0.0,
                "轨迹时长、节点或起止点无效"
            );
        }
        // Validate the portable file as a whole. Only pointer data is retained.
        for values in [data.typing.dwell_ms, data.typing.interval_ms] {
            ensure!(
                values.is_empty()
                    || (values.len() == 3
                        && values[0] > 0.0
                        && values[2] <= 2000.0
                        && values.is_sorted()),
                "轨迹模型中的按键时间分位数无效"
            );
        }
        Ok(Self {
            bands: Some(data.bands),
        })
    }

    /// Points carry deadlines relative to one start time. Preserve excursions
    /// beyond the frame so the caller can reject an unsafe path before moving.
    pub fn move_to(&self, start: (u32, u32), end: (u32, u32)) -> Vec<Point> {
        self.sample(start, end, 120)
    }

    fn sample(&self, start: (u32, u32), end: (u32, u32), hz: u32) -> Vec<Point> {
        if [start.0, start.1, end.0, end.1]
            .iter()
            .any(|&v| v > 10_000_000)
        {
            return Vec::new();
        }
        let first = Point {
            time: Duration::ZERO,
            x: start.0 as i32,
            y: start.1 as i32,
        };
        if start == end {
            return vec![first];
        }
        let (x, y) = (f64::from(start.0), f64::from(start.1));
        let (dx, dy) = (f64::from(end.0) - x, f64::from(end.1) - y);
        let distance = dx.hypot(dy);
        // Preserve v1's distance bands when the player supplied a profile.
        // The default has continuous timing, including short corrections and
        // long sweeps that used to share one fixed duration above 400 px.
        let band = self
            .bands
            .as_ref()
            .map(|bands| &bands[usize::from(distance >= 160.) + usize::from(distance >= 400.)]);
        let ms = band.map_or_else(
            || (90. + 7. * distance.sqrt() + 0.26 * distance).clamp(100., 1500.),
            |b| b.ms,
        );
        let count = ((ms * f64::from(hz) / 1000.).ceil() as usize).max(2);
        let mut points = Vec::with_capacity(count + 1);
        points.push(first);
        for i in 1..count {
            let t = i as f64 / count as f64;
            let (a, b) = if let Some(band) = band {
                (spline(&band.along, t), spline(&band.across, t))
            } else {
                // Minimum-jerk progress: velocity and acceleration are zero
                // at both ends. Keep the lateral offset under 24 pixels even
                // on a full-width sweep and negligible for short corrections.
                let a = t.powi(3) * (10. + t * (6. * t - 15.));
                let bend = 24. / (800. + distance);
                (a, 4. * a * (1. - a) * bend)
            };
            points.push(Point {
                time: Duration::from_secs_f64(ms * t / 1000.),
                x: (x + dx * a - dy * b).round() as i32,
                y: (y + dy * a + dx * b).round() as i32,
            });
        }
        points.push(Point {
            time: Duration::from_secs_f64(ms / 1000.),
            x: end.0 as i32,
            y: end.1 as i32,
        });
        points
    }
}

// Cubic Hermite interpolation with zero endpoint tangents.
fn spline(v: &[f64; 9], t: f64) -> f64 {
    let position = t * 8.;
    let j = position as usize;
    let f = position - j as f64;
    let (a, b) = (v[j], v[j + 1]);
    let m = if j == 0 { 0. } else { (b - v[j - 1]) / 2. };
    let n = if j == 7 { 0. } else { (v[j + 2] - a) / 2. };
    a + f * (m + f * (3. * (b - a) - 2. * m - n + f * (2. * (a - b) + m + n)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> serde_json::Value {
        let band = json!({
            "ms":240,
            "along":[0,0.04,0.15625,0.32,0.5,0.68,0.84,0.96,1],
            "across":[0,0.02,0.05,0.08,0.09,0.08,0.05,0.02,0]
        });
        json!({"version":1,"bands":[band,band,band],"typing":{"dwell_ms":[60,80,110]}})
    }

    #[test]
    fn matches_upstream_go_example_at_100_hz() {
        let profile = Profile::read(sample().to_string().as_bytes()).unwrap();
        let points = profile.sample((10, 20), (110, 20), 100);
        assert_eq!(points.len(), 25);
        for (i, ms, x, y) in [(0, 0, 10, 20), (12, 120, 60, 29), (24, 240, 110, 20)] {
            assert_eq!(
                points[i],
                Point {
                    time: Duration::from_millis(ms),
                    x,
                    y
                }
            );
        }
    }

    #[test]
    fn imported_profiles_keep_distance_bands_and_signed_rotations_at_120_hz() {
        let mut data = sample();
        for (index, ms) in [180, 300, 440].into_iter().enumerate() {
            data["bands"][index]["ms"] = json!(ms);
        }
        let p = Profile::read(data.to_string().as_bytes()).unwrap();
        for (distance, ms, count) in [
            (159, 180, 23),
            (160, 300, 37),
            (399, 300, 37),
            (400, 440, 54),
        ] {
            let points = p.move_to((0, 0), (0, distance));
            assert_eq!(points.len(), count);
            assert!(points.windows(2).all(|pair| pair[0].time < pair[1].time));
            assert!(points.iter().any(|point| point.x < 0));
            assert_eq!(
                points[count - 1],
                Point {
                    time: Duration::from_millis(ms),
                    x: 0,
                    y: distance as i32
                }
            );
        }
        assert_eq!(
            p.move_to((7, 8), (7, 8)),
            [Point {
                time: Duration::ZERO,
                x: 7,
                y: 8
            }]
        );
        assert!(p.move_to((u32::MAX, 0), (1, 1)).is_empty());
        assert_eq!(p.move_to((200, 100), (0, 100))[18].y, 82);
    }

    #[test]
    fn default_timing_scales_continuously_and_the_arc_remains_shallow() {
        let p = Profile::default();
        let duration = |px| p.move_to((0, 0), (px, 0)).last().unwrap().time;
        for boundary in [160, 400] {
            let delta = duration(boundary) - duration(boundary - 1);
            assert!(delta < Duration::from_millis(1));
        }
        assert!(duration(12) < duration(100));
        assert!(duration(400) < duration(900));
        assert!(duration(900) < duration(1600));
        for width in [12, 160, 400, 1200, 3840] {
            let path = p.move_to((0, 0), (width, 0));
            assert!(path.iter().all(|p| (0..=24).contains(&p.y)));
            assert!(
                path.windows(2)
                    .all(|w| w[0].x <= w[1].x && w[0].time < w[1].time)
            );
            assert_eq!(path.last().unwrap().x, width as i32);
            assert_eq!(path.last().unwrap().y, 0);
            let distance = |i: usize| path[i + 1].x - path[i].x;
            assert!(distance(0) < distance(path.len() / 2));
            assert!(distance(path.len() - 2) < distance(path.len() / 2));
        }
    }

    #[test]
    fn rejects_invalid_and_oversized_models() {
        for (pointer, value) in [
            ("/version", json!(2)),
            ("/bands", json!([])),
            ("/bands/1/ms", json!(4001)),
            ("/bands/0/along/8", json!(0)),
            ("/bands/0/across/0", json!(1)),
            ("/bands/2/across/5", json!(-2.01)),
            ("/bands/2/along", json!([0, 1])),
            ("/typing/dwell_ms", json!([100, 50, 80])),
            ("/typing", json!({"interval_ms":[1,2,2001]})),
        ] {
            let mut profile = sample();
            *profile.pointer_mut(pointer).unwrap() = value;
            assert!(
                Profile::read(profile.to_string().as_bytes()).is_err(),
                "{pointer}"
            );
        }
        let mut extra = sample();
        extra["bands"][1]["extra"] = json!(0);
        assert!(Profile::read(extra.to_string().as_bytes()).is_err());
        let mut bytes = sample().to_string().into_bytes();
        assert!(Profile::read([bytes.as_slice(), b"{}"].concat().as_slice()).is_err());
        bytes.resize(8192, b' ');
        assert!(Profile::read(bytes.as_slice()).is_ok());
        bytes.push(b' ');
        assert!(Profile::read(bytes.as_slice()).is_err());
    }
}
