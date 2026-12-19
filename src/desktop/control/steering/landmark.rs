//! Track a small, distinctive patch of ground. All searches are bounded
//! around the last match. Never reacquire a lost point elsewhere on screen.
use image::RgbaImage;

const SIDE: usize = 13;
const RADIUS: i32 = (SIDE / 2) as i32;
const AREA: i32 = (SIDE * SIDE) as i32;

pub(super) struct Landmark {
    size: (u32, u32),
    stride: i32,
    x: i32,
    y: i32,
    patch: Patch,
}

// Zero-mean normalized cross-correlation tolerates lighting changes. Integer
// moments fit in i32 for a 13x13 patch. Flat patches carry no direction.
struct Patch {
    pixels: [u8; SIDE * SIDE],
    sum: i32,
    energy: f32,
}

impl Patch {
    fn read(region: &[u8], width: usize) -> Option<Self> {
        let mut pixels = [0; SIDE * SIDE];
        let (mut sum, mut squares) = (0, 0);
        for (dest, row) in pixels.chunks_exact_mut(SIDE).zip(region.chunks(width)) {
            dest.copy_from_slice(&row[..SIDE]);
            for &v in &row[..SIDE] {
                let v = i32::from(v);
                sum += v;
                squares += v * v;
            }
        }
        let energy = AREA * squares - sum * sum;
        (energy >= (6 * AREA).pow(2)).then_some(Self {
            pixels,
            sum,
            energy: energy as f32,
        })
    }

    fn score(&self, region: &[u8], width: usize) -> f32 {
        let (mut sum, mut squares, mut product) = (0, 0, 0);
        for (patch, row) in self.pixels.chunks_exact(SIDE).zip(region.chunks(width)) {
            for (&a, &b) in patch.iter().zip(&row[..SIDE]) {
                let v = i32::from(b);
                sum += v;
                squares += v * v;
                product += i32::from(a) * v;
            }
        }
        let energy = AREA * squares - sum * sum;
        if energy < (6 * AREA).pow(2) {
            return 0.;
        }
        (AREA * product - self.sum * sum) as f32 / (self.energy * energy as f32).sqrt()
    }
}

impl Landmark {
    pub fn new(image: &RgbaImage, x: u16, y: u16) -> Option<Self> {
        let size = image.dimensions();
        if size.0 < 200 || size.1 < 150 || size.0 > 1280 || size.1 > 800 {
            return None;
        }
        // Work at roughly 450 pixels across, averaging before decimation.
        let stride = ((size.0 as i32 + 225) / 450).max(1);
        let x = (i32::from(x) * size.0 as i32 / 1000) / stride;
        let y = (i32::from(y) * size.1 as i32 / 1000) / stride;
        let pixels = region(image, stride, x - RADIUS, y - RADIUS, SIDE, SIDE)?;
        Some(Self {
            size,
            stride,
            x,
            y,
            patch: Patch::read(&pixels, SIDE)?,
        })
    }

    pub fn position(&self) -> (i32, i32) {
        let scale = |v: i32, side: u32| (v * self.stride + self.stride / 2) * 1000 / side as i32;
        (scale(self.x, self.size.0), scale(self.y, self.size.1))
    }

    pub fn track(&mut self, image: &RgbaImage, turning: bool) -> Option<(i32, i32)> {
        if self.size != image.dimensions() {
            return None;
        }
        // Turning shifts the world horizontally. On a straight section the
        // narrower search also reduces false matches against repeating ground.
        let dx = self.size.0 as i32 / self.stride / if turning { 8 } else { 32 };
        let dy = self.size.1 as i32 / self.stride / 14;
        let width = SIDE + 2 * dx as usize;
        let pixels = region(
            image,
            self.stride,
            self.x - dx - RADIUS,
            self.y - dy - RADIUS,
            width,
            SIDE + 2 * dy as usize,
        )?;
        let mut best = (0., 0, 0);
        let mut scores = Vec::with_capacity(((2 * dx + 1) * (2 * dy + 1)) as usize);
        let offset = |x: i32, y: i32| (y + dy) as usize * width + (x + dx) as usize;
        for y in -dy..=dy {
            for x in -dx..=dx {
                let score = self.patch.score(&pixels[offset(x, y)..], width);
                if score > best.0 {
                    best = (score, x, y);
                }
                scores.push((score, x, y));
            }
        }
        let (peak, x, y) = best;
        // Reject ambiguity, including a match clipped by the search boundary.
        if peak < 0.76
            || x.abs() == dx
            || y.abs() == dy
            || scores
                .iter()
                .any(|&(s, a, b)| s > peak - 0.05 && ((x - a).abs() > 3 || (y - b).abs() > 3))
        {
            return None;
        }
        // Keep the reference through fractional shifts instead of rounding
        // away part of the velocity every frame. Refresh as scale changes.
        if peak < 0.9 {
            self.patch = Patch::read(&pixels[offset(x, y)..], width)?;
        }
        self.x += x;
        self.y += y;
        Some(self.position())
    }
}

fn region(image: &RgbaImage, stride: i32, x: i32, y: i32, w: usize, h: usize) -> Option<Vec<u8>> {
    if x < 0
        || y < 0
        || (x + w as i32) * stride > image.width() as i32
        || (y + h as i32) * stride > image.height() as i32
    {
        return None;
    }
    let mut pixels = Vec::with_capacity(w * h);
    let stride = stride as usize;
    let pitch = image.width() as usize * 4;
    let data = image.as_raw();
    for row in y as usize..y as usize + h {
        for col in x as usize..x as usize + w {
            let start = (row * pitch + col * 4) * stride;
            let mut sum = 0;
            for i in 0..stride {
                let offset = start + i * pitch;
                for rgb in data[offset..offset + stride * 4].chunks_exact(4) {
                    sum += usize::from(rgb[0]) + 2 * usize::from(rgb[1]) + usize::from(rgb[2]);
                }
            }
            pixels.push((sum / (stride * stride * 4)) as u8);
        }
    }
    Some(pixels)
}
