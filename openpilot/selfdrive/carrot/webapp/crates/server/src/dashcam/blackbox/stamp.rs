//! A small, fixed-advance stroke alphabet. AGNOS has no drawtext, overlay or subtitle filter.
//! Rasterize once at the stream's resolution, then touch only the corner of each YUV420 frame.
use carrot_protocol::dashcam::BlackboxCorner;
use chrono::{DateTime, Datelike, Timelike};

pub(super) fn label(ns: u64) -> String {
    // The recording timeline restricts the dates to 2020..2100.
    let kst = DateTime::from_timestamp((ns / 1_000_000_000) as i64 + 9 * 3600, 0).unwrap();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} KST",
        kst.year(),
        kst.month(),
        kst.day(),
        kst.hour(),
        kst.minute(),
        kst.second()
    )
}

// Pen coordinates within a 14 by 22 cell. (-1, -1) lifts the pen.
const LIFT: (i8, i8) = (-1, -1);
#[rustfmt::skip]
fn strokes(ch: u8) -> &'static [(i8, i8)] {
    match ch {
        b'0' => &[(3,6),(4,4),(6,3),(8,3),(10,4),(11,6),(11,16),(10,18),(8,19),(6,19),(4,18),(3,16),(3,6)],
        b'1' => &[(3,6),(7,3),(7,19),LIFT,(3,19),(11,19)],
        b'2' => &[(3,6),(4,4),(6,3),(8,3),(10,4),(11,6),(11,8),(10,10),(3,18),(3,19),(11,19)],
        b'3' => &[(3,3),(11,3),(6,10),(8,10),(10,11),(11,13),(11,16),(10,18),(8,19),(6,19),(4,18),(3,16)],
        b'4' => &[(9,19),(9,3),(2,14),(12,14)],
        b'5' => &[(11,3),(4,3),(3,10),(6,9),(8,9),(10,10),(11,12),(11,16),(10,18),(8,19),(6,19),(4,18),(3,16)],
        b'6' => &[(10,4),(8,3),(6,3),(4,4),(3,7),(3,16),(4,18),(6,19),(8,19),(10,18),(11,16),(11,13),(10,11),(8,10),(6,10),(3,12)],
        b'7' => &[(3,3),(11,3),(5,19)],
        b'8' => &[(6,11),(4,10),(3,8),(3,6),(4,4),(6,3),(8,3),(10,4),(11,6),(11,8),(10,10),(8,11),(6,11),(4,12),(3,14),(3,16),(4,18),(6,19),(8,19),(10,18),(11,16),(11,14),(10,12),(8,11)],
        b'9' => &[(4,18),(6,19),(8,19),(10,18),(11,15),(11,6),(10,4),(8,3),(6,3),(4,4),(3,6),(3,9),(4,11),(6,12),(8,12),(11,10)],
        b'-' => &[(4,11),(10,11)],
        b':' => &[(7,7),(7,8),LIFT,(7,15),(7,16)],
        b'K' => &[(3,3),(3,19),LIFT,(11,3),(3,13),LIFT,(6,10),(11,19)],
        b'S' => &[(11,6),(10,4),(8,3),(6,3),(4,4),(3,6),(3,8),(5,10),(9,12),(11,14),(11,16),(10,18),(8,19),(6,19),(4,18),(3,16)],
        b'T' => &[(2,3),(12,3),LIFT,(7,3),(7,19)],
        _ => &[],
    }
}

fn glyph(ch: u8, width: usize, height: usize) -> Vec<u8> {
    let mut mask = vec![0; width * height];
    let scale = width as f32 / 14.0;
    for line in strokes(ch).windows(2) {
        if line.contains(&LIFT) {
            continue;
        }
        let point = |(x, y)| {
            (
                x as f32 * scale,
                y as f32 * scale + (height as f32 - 22.0 * scale) / 2.,
            )
        };
        let (x, y) = point(line[0]);
        let (end_x, end_y) = point(line[1]);
        let (dx, dy) = (end_x - x, end_y - y);
        for (i, alpha) in mask.iter_mut().enumerate() {
            let u = (i % width) as f32 + 0.5 - x;
            let v = (i / width) as f32 + 0.5 - y;
            let t = ((u * dx + v * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
            let distance = ((u - t * dx).powi(2) + (v - t * dy).powi(2)).sqrt();
            *alpha = (*alpha).max(((1.1 * scale + 0.5 - distance) * 255.) as u8);
        }
    }
    mask
}

pub(super) struct Stamp {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    stride: usize,
    pixels: usize,
    cell: usize,
    glyphs: [Vec<u8>; 128],
}

impl Stamp {
    pub(super) fn new(w: usize, h: usize, corner: BlackboxCorner) -> Self {
        let cell = ((w.min(h * 2) + 40) / 80).max(8) & !1;
        let width = cell * 25; // 23 characters and a cell of padding on either side
        let height = cell * 2;
        let x = match corner {
            BlackboxCorner::TopLeft => cell,
            _ => w - width - cell,
        };
        let y = match corner {
            BlackboxCorner::BottomRight => h - height - cell,
            _ => cell,
        };
        let glyphs = std::array::from_fn(|i| {
            if strokes(i as u8).is_empty() {
                Vec::new()
            } else {
                glyph(i as u8, cell, height)
            }
        });
        Self {
            x,
            y,
            width,
            height,
            stride: w,
            pixels: w * h,
            cell,
            glyphs,
        }
    }

    pub(super) fn burn(&self, frame: &mut [u8], text: &str) {
        let (luma, chroma) = frame.split_at_mut(self.pixels);
        for row in 0..self.height {
            let start = (self.y + row) * self.stride + self.x;
            let line = &mut luma[start..start + self.width];
            for value in &mut *line {
                *value = ((u16::from(*value) * 3 + 16 * 5) / 8) as u8;
            }
            for (ch, cell) in text.bytes().zip(line.chunks_exact_mut(self.cell).skip(1)) {
                let Some(mask) = self.glyphs.get(ch as usize).filter(|m| !m.is_empty()) else {
                    continue;
                };
                for (value, &alpha) in cell.iter_mut().zip(&mask[row * self.cell..]) {
                    let a = u16::from(alpha);
                    *value = ((u16::from(*value) * (255 - a) + 235 * a) / 255) as u8;
                }
            }
        }
        for plane in chroma.chunks_exact_mut(self.pixels / 4) {
            for row in 0..self.height / 2 {
                let start = (self.y / 2 + row) * (self.stride / 2) + self.x / 2;
                let line = &mut plane[start..start + self.width / 2];
                for value in &mut *line {
                    *value = ((u16::from(*value) * 3 + 128 * 5) / 8) as u8;
                }
                // A chroma sample covers four pixels. Keep white glyphs neutral on saturated footage.
                for (ch, cell) in text
                    .bytes()
                    .zip(line.chunks_exact_mut(self.cell / 2).skip(1))
                {
                    let Some(mask) = self.glyphs.get(ch as usize).filter(|m| !m.is_empty()) else {
                        continue;
                    };
                    for (col, value) in cell.iter_mut().enumerate() {
                        let j = 2 * (row * self.cell + col);
                        let a = mask[j]
                            .max(mask[j + 1])
                            .max(mask[j + self.cell])
                            .max(mask[j + self.cell + 1]) as u16;
                        *value = ((u16::from(*value) * (255 - a) + 128 * a) / 255) as u8;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kst_rollover_and_fractional_second() {
        let midnight = 1_798_729_200_000_000_000;
        assert_eq!(label(midnight - 1), "2026-12-31 23:59:59 KST");
        assert_eq!(label(midnight), "2027-01-01 00:00:00 KST");
    }

    #[test]
    fn only_the_selected_corner_changes_and_digits_tick() {
        use BlackboxCorner::*;
        for (corner, x, y) in [
            (BottomRight, 432, 344),
            (TopRight, 432, 16),
            (TopLeft, 16, 16),
        ] {
            let stamp = Stamp::new(640, 360, corner);
            let mut first = vec![180; 640 * 360 * 3 / 2];
            let mut next = first.clone();
            stamp.burn(&mut first, "2026-12-30 08:15:23 KST");
            stamp.burn(&mut next, "2026-12-30 08:15:24 KST");
            assert_ne!(first, next);
            assert_ne!(first[y * 640 + x], 180);
            assert_eq!(first[180 * 640 + 320], 180);
            assert!(first.contains(&235));
        }
    }
}
