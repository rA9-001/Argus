//! Shapes with smooth edges, drawn straight into 32-bit pixels.
//!
//! Every shape is a function that tells how far a point is from its edge. Within half a pixel of
//! the edge, that distance is the coverage of the pixel.

use alloc::vec;
use alloc::vec::Vec;
use core::arch::x86_64::*;
use core::slice::from_raw_parts_mut;

use windows_sys::Win32::Foundation::{POINT, RECT};

#[derive(Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

pub const fn at(x: f32, y: f32) -> Point {
    Point { x, y }
}

pub enum Shape<'a> {
    /// Centre, half of the size, and radius of the corners.
    Box(Point, Point, f32),
    /// Centre and radii.
    Ellipse(Point, Point),
    Line(Point, Point),
    Polygon(&'a [Point]),
}

/// Pixels to draw on, and the parts of them that need it.
pub struct Canvas {
    pub pixels: *mut u32,
    pub width: i32,
    /// The coordinates of the first pixel.
    pub origin: POINT,
    /// Do not overlap each other, and are inside of the image.
    pub clips: Vec<RECT>,
}

pub fn sqrt(value: f32) -> f32 {
    unsafe { _mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss(value))) }
}

fn length(x: f32, y: f32) -> f32 {
    sqrt(x * x + y * y)
}

/// The next integer below.
fn floor(value: f32) -> i32 {
    let whole = value as i32;
    whole - (whole as f32 > value) as i32
}

/// What two rectangles have in common, if anything.
pub fn overlap(a: &RECT, b: &RECT) -> Option<RECT> {
    let both = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (both.left < both.right && both.top < both.bottom).then_some(both)
}

/// `color` over `pixel`, with an opacity from 0 to 255.
pub fn blend(pixel: u32, color: u32, alpha: u32) -> u32 {
    let alpha = alpha + (alpha >> 7);
    let mix = |mask: u32| {
        let (from, to) = ((pixel & mask) as u64, (color & mask) as u64);
        ((from * (256 - alpha) as u64 + to * alpha as u64) >> 8) as u32 & mask
    };
    mix(0xFF00FF) | mix(0x00FF00)
}

/// The same as `blend` for many pixels, four at a time.
fn tint(pixels: &mut [u32], color: u32, alpha: u32) {
    if alpha == 255 {
        return pixels.fill(color);
    }
    let (fours, rest) = pixels.as_chunks_mut::<4>();
    for four in fours {
        unsafe {
            let part = (alpha + (alpha >> 7)) as i16;
            let (zero, keep) = (_mm_setzero_si128(), _mm_set1_epi16(256 - part));
            let color = _mm_unpacklo_epi8(_mm_set1_epi32(color as i32), zero);
            let add = _mm_mullo_epi16(color, _mm_set1_epi16(part));
            let mix = |v| _mm_srli_epi16::<8>(_mm_add_epi16(_mm_mullo_epi16(v, keep), add));
            let old = _mm_loadu_si128(four.as_ptr().cast());
            let (low, high) = (_mm_unpacklo_epi8(old, zero), _mm_unpackhi_epi8(old, zero));
            _mm_storeu_si128(
                four.as_mut_ptr().cast(),
                _mm_and_si128(
                    _mm_packus_epi16(mix(low), mix(high)),
                    _mm_set1_epi32(0xFF_FFFF),
                ),
            );
        }
    }
    for pixel in rest {
        *pixel = blend(*pixel, color, alpha);
    }
}

/// The distance to a line from `a` to `b`.
fn line_distance(p: Point, a: Point, b: Point) -> f32 {
    let (px, py, bx, by) = (p.x - a.x, p.y - a.y, b.x - a.x, b.y - a.y);
    let along = (px * bx + py * by) / (bx * bx + by * by).max(1e-6);
    let along = along.clamp(0.0, 1.0);
    length(px - bx * along, py - by * along)
}

fn bounds_of(points: &[Point], margin: f32) -> RECT {
    let mut low = points.first().copied().unwrap_or(at(0.0, 0.0));
    let mut high = low;
    for point in points {
        low = at(low.x.min(point.x), low.y.min(point.y));
        high = at(high.x.max(point.x), high.y.max(point.y));
    }
    RECT {
        left: floor(low.x - margin),
        top: floor(low.y - margin),
        right: floor(high.x + margin) + 1,
        bottom: floor(high.y + margin) + 1,
    }
}

impl Shape<'_> {
    fn bounds(&self, margin: f32) -> RECT {
        match self {
            Shape::Box(centre, half, _) | Shape::Ellipse(centre, half) => {
                let low = at(centre.x - half.x, centre.y - half.y);
                bounds_of(&[low, at(centre.x + half.x, centre.y + half.y)], margin)
            }
            Shape::Line(a, b) => bounds_of(&[*a, *b], margin),
            Shape::Polygon(points) => bounds_of(points, margin),
        }
    }

    /// How far a point is from the edge; negative inside. When `safe`, it is never too much.
    fn distance(&self, p: Point, safe: bool) -> f32 {
        match *self {
            Shape::Box(centre, half, radius) => {
                let x = (p.x - centre.x).abs() - half.x + radius;
                let y = (p.y - centre.y).abs() - half.y + radius;
                x.max(y).min(0.0) + length(x.max(0.0), y.max(0.0)) - radius
            }
            Shape::Ellipse(centre, half) => {
                let (x, y) = ((p.x - centre.x) / half.x, (p.y - centre.y) / half.y);
                let far = length(x, y);
                if safe || far < 0.5 {
                    return (far - 1.0) * half.x.min(half.y);
                }
                far * (far - 1.0) / length(x / half.x, y / half.y)
            }
            Shape::Line(a, b) => line_distance(p, a, b),
            Shape::Polygon(points) => {
                let mut nearest = f32::MAX;
                let mut inside = false;
                let mut last = points[points.len() - 1];
                for &point in points {
                    nearest = nearest.min(line_distance(p, last, point));
                    if (point.y > p.y) != (last.y > p.y) {
                        let slope = (last.x - point.x) / (last.y - point.y);
                        inside ^= p.x < point.x + slope * (p.y - point.y);
                    }
                    last = point;
                }
                if inside { -nearest } else { nearest }
            }
        }
    }
}

impl Canvas {
    /// The pixels of a row between two x coordinates.
    #[allow(clippy::mut_from_ref)] // Nobody keeps one while asking for the next.
    pub fn row(&self, y: i32, left: i32, right: i32) -> &mut [u32] {
        let start = (y - self.origin.y) as isize * self.width as isize;
        unsafe {
            let first = self.pixels.offset(start + (left - self.origin.x) as isize);
            from_raw_parts_mut(first, (right - left) as usize)
        }
    }

    /// Whether anything of an area is visible.
    pub fn sees(&self, area: &RECT) -> bool {
        self.clips.iter().any(|clip| overlap(clip, area).is_some())
    }

    /// Calls `draw` for the parts of an area that are visible.
    fn visible(&self, area: &RECT, mut draw: impl FnMut(RECT)) {
        self.clips
            .iter()
            .filter_map(|clip| overlap(clip, area))
            .for_each(&mut draw);
    }

    /// Fills a rectangle, without smoothing.
    pub fn fill(&self, area: RECT, color: u32, alpha: u32) {
        self.visible(&area, |part| {
            for y in part.top..part.bottom {
                tint(self.row(y, part.left, part.right), color, alpha);
            }
        });
    }

    /// Draws the inside of a shape. With a `stroke`, which is half of its width, only the outline.
    pub fn draw(&self, shape: &Shape, stroke: Option<f32>, color: u32, alpha: u32) {
        let distance = |x: f32, y: f32, safe| match stroke {
            Some(stroke) => shape.distance(at(x, y), safe).abs() - stroke,
            None => shape.distance(at(x, y), safe),
        };
        self.visible(&shape.bounds(stroke.unwrap_or(0.0) + 1.0), |part| {
            self.draw_blocks(&part, 16, &distance, stroke.is_none(), color, alpha);
        });
    }

    /// From its middle, a whole block can be told to be empty or full. One that is neither is
    /// looked at again in smaller blocks, and only the smallest ones pixel by pixel.
    fn draw_blocks(
        &self,
        part: &RECT,
        size: i32,
        distance: &impl Fn(f32, f32, bool) -> f32,
        is_solid: bool,
        color: u32,
        alpha: u32,
    ) {
        let half = size as f32 / 2.0;
        let reach = half * 1.415 + 0.5;
        for top in (part.top..part.bottom).step_by(size as usize) {
            for left in (part.left..part.right).step_by(size as usize) {
                let middle = distance(left as f32 + half, top as f32 + half, true);
                if middle > reach {
                    continue;
                }
                let block = RECT {
                    left,
                    top,
                    right: (left + size).min(part.right),
                    bottom: (top + size).min(part.bottom),
                };
                if is_solid && middle < -reach {
                    for y in top..block.bottom {
                        tint(self.row(y, left, block.right), color, alpha);
                    }
                } else if size > 4 {
                    self.draw_blocks(&block, size / 4, distance, is_solid, color, alpha);
                } else {
                    for y in top..block.bottom {
                        for (x, pixel) in (left..).zip(self.row(y, left, block.right)) {
                            let edge = distance(x as f32 + 0.5, y as f32 + 0.5, false);
                            let alpha = (0.5 - edge).clamp(0.0, 1.0) * alpha as f32 + 0.5;
                            *pixel = blend(*pixel, color, alpha as u32);
                        }
                    }
                }
            }
        }
    }

    /// Draws a line through many points, as one shape. `stroke` is half of its width.
    pub fn path(&self, points: &[Point], stroke: f32, color: u32, alpha: u32) {
        self.visible(&bounds_of(points, stroke + 1.0), |part| {
            let width = (part.right - part.left) as usize;
            let mut mask = vec![0u8; width * (part.bottom - part.top) as usize];
            for pair in points.windows(2) {
                let Some(near) = overlap(&bounds_of(pair, stroke + 1.0), &part) else {
                    continue;
                };
                for y in near.top..near.bottom {
                    let start = (y - part.top) as usize * width + (near.left - part.left) as usize;
                    let row = &mut mask[start..][..(near.right - near.left) as usize];
                    for (x, covered) in (near.left..).zip(row) {
                        let middle = at(x as f32 + 0.5, y as f32 + 0.5);
                        let edge = line_distance(middle, pair[0], pair[1]) - stroke;
                        *covered = (*covered).max(((0.5 - edge).clamp(0.0, 1.0) * 255.0) as u8);
                    }
                }
            }
            for (y, mask) in (part.top..).zip(mask.chunks_exact(width)) {
                for (pixel, &covered) in self.row(y, part.left, part.right).iter_mut().zip(mask) {
                    if covered != 0 {
                        *pixel = blend(*pixel, color, covered as u32 * alpha / 255);
                    }
                }
            }
        });
    }
}

/// Copies pixels while mixing them with a colour, four at a time.
pub fn dim(to: &mut [u32], from: &[u32], color: u32, alpha: u32) {
    let (to4, to_rest) = to.as_chunks_mut::<4>();
    let (from4, from_rest) = from.as_chunks::<4>();
    let mix = |four: __m128i| unsafe {
        let zero = _mm_setzero_si128();
        let keep = _mm_set1_epi16(255 - alpha as i16);
        // The part of the colour, and a half, so that the division rounds.
        let color = _mm_unpacklo_epi8(_mm_set1_epi32(color as i32), zero);
        let add = _mm_mullo_epi16(color, _mm_set1_epi16(alpha as i16));
        let add = _mm_add_epi16(add, _mm_set1_epi16(128));
        let half = |v| {
            let sum = _mm_add_epi16(_mm_mullo_epi16(v, keep), add);
            _mm_mulhi_epu16(sum, _mm_set1_epi16(257)) // The same as dividing by 255.
        };
        _mm_packus_epi16(
            half(_mm_unpacklo_epi8(four, zero)),
            half(_mm_unpackhi_epi8(four, zero)),
        )
    };
    for (to, from) in to4.iter_mut().zip(from4) {
        unsafe {
            _mm_storeu_si128(
                to.as_mut_ptr().cast(),
                mix(_mm_loadu_si128(from.as_ptr().cast())),
            )
        };
    }
    for (to, &from) in to_rest.iter_mut().zip(from_rest) {
        *to = unsafe { _mm_cvtsi128_si32(mix(_mm_cvtsi32_si128(from as i32))) } as u32;
    }
}
