//! Everything that is drawn: the dimmed screen, annotations, toolbar, magnifier and badges.

use alloc::vec::Vec;
use core::ptr::null_mut;

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::w;

use crate::Global;
use crate::capture::{self, Surface};
use crate::overlay::{Cmd, Overlay, Shape, Tool};
use crate::raster::Shape::{Box, Ellipse, Line, Polygon};
use crate::raster::{Canvas, Point, at, blend, dim, overlap, sqrt};
use crate::text::{Text, hex, number};
use crate::threads::parallel;

const PANEL: u32 = 0x1A1B20;
const PANEL_EDGE: u32 = 0x444650;
const INK: u32 = 0xE9EAF0;
const INK_MUTED: u32 = 0x9295A0;
const HOVER: u32 = 0x373942;
const DIM: u32 = 0x08090E;
const WHITE: u32 = 0xFFFFFF;

/// Red, amber, green, blue, black and white.
pub const COLORS: [u32; 6] = [0xFF3D3D, 0xFFAD33, 0x3CD278, 0x4C8DFF, 0x18191E, WHITE];

/// A length in pixels, for a monitor with this scale.
pub fn scaled(scale: f32, length: i32) -> i32 {
    ((length as f32 * scale + 0.5) as i32).max(1)
}

fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

pub fn grow(area: &RECT, by: i32) -> RECT {
    RECT {
        left: area.left - by,
        top: area.top - by,
        right: area.right + by,
        bottom: area.bottom + by,
    }
}

/// Moves a rectangle into another one, keeping some distance from its edges.
fn keep_inside(area: RECT, outer: &RECT, margin: i32) -> RECT {
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    let left = area
        .left
        .min(outer.right - margin - width)
        .max(outer.left + margin);
    let top = area
        .top
        .min(outer.bottom - margin - height)
        .max(outer.top + margin);
    rect(left, top, width, height)
}

// ---------------------------------------------------------------------------------------- Text

/// Text of the program itself is sharper with ClearType. Text that ends up in the image is not
/// drawn with it: coloured edges are wrong in a file that is scaled or seen on another display.
#[derive(Clone, Copy, PartialEq)]
struct Font {
    size: i32,
    bold: bool,
    in_image: bool,
}

static FONTS: Global<Vec<(Font, HFONT)>> = Global::new(Vec::new());

impl Font {
    const fn chrome(size: i32) -> Font {
        Font {
            size,
            bold: false,
            in_image: false,
        }
    }

    const fn image(size: i32) -> Font {
        Font {
            size,
            bold: false,
            in_image: true,
        }
    }

    const fn bold(self) -> Font {
        Font { bold: true, ..self }
    }

    unsafe fn select(self, dc: HDC) {
        let fonts = &mut *FONTS.get();
        let font = match fonts.iter().find(|(known, _)| *known == self) {
            Some(&(_, font)) => font,
            None => {
                let weight = if self.bold { FW_SEMIBOLD } else { FW_NORMAL };
                let quality = if self.in_image {
                    ANTIALIASED_QUALITY
                } else {
                    CLEARTYPE_QUALITY
                };
                let (charset, precision) = (DEFAULT_CHARSET as u32, OUT_TT_PRECIS as u32);
                let family = (VARIABLE_PITCH | FF_SWISS) as u32;
                let (size, weight, quality) = (-self.size, weight as i32, quality as u32);
                let name = w!("Segoe UI");
                let font = CreateFontW(
                    size, 0, 0, 0, weight, 0, 0, 0, charset, precision, 0, quality, family, name,
                );
                fonts.push((self, font));
                font
            }
        };
        SelectObject(dc, font);
    }
}

/// Fonts are only kept while the overlay is open.
pub unsafe fn free_fonts() {
    for (_, font) in core::mem::take(&mut *FONTS.get()) {
        DeleteObject(font);
    }
}

unsafe fn measure(dc: HDC, text: &[u16], font: Font) -> (i32, i32) {
    let mut size = rect(0, 0, 0, 0);
    // Windows looks at the first character even if there is none.
    if text.is_empty() {
        return (0, 0);
    }
    font.select(dc);
    let flags = DT_CALCRECT | DT_NOPREFIX | DT_NOCLIP;
    DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut size, flags);
    (size.right, size.bottom)
}

unsafe fn write(dc: HDC, text: &[u16], area: RECT, color: u32, flags: u32, font: Font) {
    if text.is_empty() {
        return;
    }
    font.select(dc);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, color.swap_bytes() >> 8);
    let flags = flags | DT_NOPREFIX | DT_NOCLIP;
    DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut { area }, flags);
    // What follows may write to the same pixels directly.
    GdiFlush();
}

const CENTERED: u32 = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
const LEFT: u32 = DT_LEFT | DT_VCENTER | DT_SINGLELINE;

// --------------------------------------------------------------------------------- Annotations

fn text_size(width: i32) -> i32 {
    11 + width * 4
}

/// Size of the text of an annotation, and where the caret goes.
unsafe fn measure_shape(dc: HDC, shape: &Shape) -> (i32, i32, POINT) {
    let font = Font::image(text_size(shape.width));
    let last = shape
        .text
        .rsplit(|&unit| unit == b'\n' as u16)
        .next()
        .unwrap_or_default();
    let line = measure(dc, &text!(" "), font).1;
    let lines = shape
        .text
        .iter()
        .filter(|&&unit| unit == b'\n' as u16)
        .count() as i32;
    let (width, _) = measure(dc, &shape.text, font);
    let end = if last.is_empty() {
        0
    } else {
        measure(dc, last, font).0
    };
    (
        width,
        line * (lines + 1),
        POINT {
            x: end,
            y: line * lines,
        },
    )
}

/// Everything an annotation covers.
pub unsafe fn bounds(dc: HDC, shape: &Shape) -> RECT {
    let start = shape.points[0];
    let mut area = rect(start.x, start.y, 0, 0);
    for p in &shape.points {
        area.left = area.left.min(p.x);
        area.top = area.top.min(p.y);
        area.right = area.right.max(p.x);
        area.bottom = area.bottom.max(p.y);
    }
    if shape.tool == Tool::Text {
        let (width, height, _) = measure_shape(dc, shape);
        area.right += width;
        area.bottom += height;
    }
    // A curve swings out between points that are far apart.
    let swing = match shape.tool {
        Tool::Pen => (area.right - area.left).max(area.bottom - area.top) / 10,
        _ => 0,
    };
    grow(&area, shape.width * 6 + 24 + swing)
}

/// The point some way from `b` towards `a`, moved sideways.
fn beside(a: Point, b: Point, back: f32, aside: f32) -> Point {
    let (x, y) = (b.x - a.x, b.y - a.y);
    let length = sqrt(x * x + y * y).max(1e-3);
    let (x, y) = (x / length, y / length);
    at(b.x - x * back - y * aside, b.y - y * back + x * aside)
}

/// A line that ends straight.
fn flat_line(a: Point, b: Point, half: f32) -> [Point; 4] {
    [
        beside(b, a, 0.0, half),
        beside(b, a, 0.0, -half),
        beside(a, b, 0.0, half),
        beside(a, b, 0.0, -half),
    ]
}

/// A smooth curve through all points, as short lines.
fn curve(points: &[Point]) -> Vec<Point> {
    const TENSION: f32 = 0.28 / 3.0;
    let mut curve = Vec::with_capacity(points.len() * 4);
    curve.extend(points.first());
    for (index, pair) in points.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        let before = points[index.saturating_sub(1)];
        let after = points[(index + 2).min(points.len() - 1)];
        let c = at(
            a.x + (b.x - before.x) * TENSION,
            a.y + (b.y - before.y) * TENSION,
        );
        let d = at(
            b.x - (after.x - a.x) * TENSION,
            b.y - (after.y - a.y) * TENSION,
        );
        let length = (b.x - a.x).abs() + (b.y - a.y).abs();
        let steps = (length / 4.0).clamp(1.0, 32.0) as i32;
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let s = 1.0 - t;
            let mix = |a: f32, b: f32, c: f32, d: f32| {
                s * s * s * a + 3.0 * s * s * t * b + 3.0 * s * t * t * c + t * t * t * d
            };
            curve.push(at(mix(a.x, c.x, d.x, b.x), mix(a.y, c.y, d.y, b.y)));
        }
    }
    curve
}

/// Replaces an area of the image with coarse blocks of its average colours.
fn pixelate(canvas: &Canvas, image: &Surface, area: RECT, block: i32) {
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    let (columns, rows) = ((width / block).max(1), (height / block).max(1));
    for row in 0..rows {
        let top = area.top + row * height / rows;
        let bottom = area.top + (row + 1) * height / rows;
        for column in 0..columns {
            let left = area.left + column * width / columns;
            let right = area.left + (column + 1) * width / columns;
            let cell = RECT {
                left,
                top,
                right,
                bottom,
            };
            let Some(source) = overlap(&cell, &image.area()) else {
                continue;
            };
            if !canvas
                .clips
                .iter()
                .any(|clip| overlap(clip, &cell).is_some())
            {
                continue;
            }
            let (mut sums, mut count) = ([0u32; 3], 0);
            for y in source.top..source.bottom {
                let start = (y * image.width) as usize;
                let from = &image.pixels()[start..][source.left as usize..source.right as usize];
                for pixel in from {
                    sums[0] += pixel >> 16 & 0xFF;
                    sums[1] += pixel >> 8 & 0xFF;
                    sums[2] += pixel & 0xFF;
                    count += 1;
                }
            }
            let [red, green, blue] = sums.map(|sum| (sum + count / 2) / count);
            canvas.fill(cell, red << 16 | green << 8 | blue, 255);
        }
    }
}

unsafe fn draw_shape(canvas: &Canvas, dc: HDC, image: &Surface, shape: &Shape) {
    let (color, width) = (shape.color, shape.width as f32);
    let half = width / 2.0;
    // Lines of odd width are sharp when they run through the middle of the pixels.
    let shift = (shape.width % 2) as f32 / 2.0;
    let point = |p: &POINT| at(p.x as f32 + shift, p.y as f32 + shift);
    let (first, last) = (shape.points[0], shape.points[shape.points.len() - 1]);
    let (a, b) = (point(&first), point(&last));
    let size = at((b.x - a.x).abs() / 2.0, (b.y - a.y).abs() / 2.0);
    let middle = at((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);

    match shape.tool {
        Tool::Select => {}
        Tool::Pen => {
            let points: Vec<Point> = shape.points.iter().map(point).collect();
            canvas.path(&curve(&points), half, color, 255);
        }
        Tool::Line => canvas.draw(&Line(a, b), Some(half), color, 255),
        Tool::Arrow => {
            let (long, wide) = (9.0 + width * 3.0, 4.5 + width * 1.7);
            let length = sqrt(size.x * size.x + size.y * size.y) * 2.0;
            let end = beside(a, b, (long * 0.82).min(length), 0.0);
            canvas.draw(&Line(a, end), Some(half), color, 255);
            let head = [b, beside(a, b, long, wide), beside(a, b, long, -wide)];
            canvas.draw(&Polygon(&head), None, color, 255);
        }
        Tool::Rect => canvas.draw(&Box(middle, size, 0.0), Some(half), color, 255),
        Tool::Ellipse => {
            let size = at(size.x.max(0.5), size.y.max(0.5));
            canvas.draw(&Ellipse(middle, size), Some(half), color, 255);
        }
        Tool::Highlight => {
            let line = flat_line(a, b, half * 5.0 + 3.0);
            canvas.draw(&Polygon(&line), None, color, 96);
        }
        Tool::Pixelate => {
            let area = RECT {
                left: first.x.min(last.x),
                top: first.y.min(last.y),
                right: first.x.max(last.x),
                bottom: first.y.max(last.y),
            };
            pixelate(canvas, image, area, (shape.width * 3).max(5));
        }
        Tool::Counter => {
            let radius = 9.0 + width * 2.6;
            let circle = Ellipse(a, at(radius, radius));
            canvas.draw(&circle, None, color, 255);
            canvas.draw(&circle, Some(0.5), 0, 70);
            let reach = radius as i32;
            let area = rect(first.x - reach, first.y - reach, reach * 2, reach * 2);
            let font = Font::image(((radius * 1.15) as i32).max(8)).bold();
            // White on white would not be seen.
            let ink = if color == WHITE { COLORS[4] } else { WHITE };
            write(dc, &number(shape.number), area, ink, CENTERED, font);
        }
        Tool::Text => {
            let font = Font::image(text_size(shape.width));
            let (width, height, _) = measure_shape(dc, shape);
            let area = rect(first.x, first.y, width + font.size, height + font.size);
            write(dc, &shape.text, area, color, DT_LEFT | DT_TOP, font);
        }
    }
}

/// The selected part of the pristine image with the annotations, and nothing else.
pub unsafe fn export(overlay: &Overlay, area: &RECT) -> Option<Surface> {
    let area = overlap(area, &overlay.image.area())?;
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    let out = Surface::new(width, height)?;
    BitBlt(
        out.dc,
        0,
        0,
        width,
        height,
        overlay.image.dc,
        area.left,
        area.top,
        SRCCOPY,
    );
    GdiFlush();

    // Both draw with the coordinates of the whole image.
    SetViewportOrgEx(out.dc, -area.left, -area.top, null_mut());
    let origin = POINT {
        x: area.left,
        y: area.top,
    };
    let canvas = Canvas {
        pixels: out.pixels,
        width,
        origin,
        clips: [area].to_vec(),
    };
    for shape in &overlay.shapes {
        draw_shape(&canvas, out.dc, &overlay.image, shape);
    }
    // GDI leaves the opacity at zero.
    let rows = 256;
    let full = |part: usize| {
        let top = area.top + part as i32 * rows;
        for y in top..(top + rows).min(area.bottom) {
            canvas
                .row(y, area.left, area.right)
                .iter_mut()
                .for_each(|pixel| *pixel |= 0xFF << 24);
        }
    };
    parallel((height as usize).div_ceil(rows as usize), &full);
    Some(out)
}

// -------------------------------------------------------------------------------------- Layout

pub struct Item {
    pub cmd: Cmd,
    tip: &'static str,
}

const fn item(cmd: Cmd, tip: &'static str) -> Item {
    Item { cmd, tip }
}

/// The toolbar, from left to right.
const ITEMS: [Item; 25] = [
    item(Cmd::Tool(Tool::Select), "Move / resize   V"),
    item(Cmd::Tool(Tool::Pen), "Pen   P"),
    item(Cmd::Tool(Tool::Line), "Line   L"),
    item(Cmd::Tool(Tool::Arrow), "Arrow   A"),
    item(Cmd::Tool(Tool::Rect), "Rectangle   R"),
    item(Cmd::Tool(Tool::Ellipse), "Ellipse   E"),
    item(Cmd::Tool(Tool::Highlight), "Highlighter   H"),
    item(Cmd::Tool(Tool::Text), "Text   T"),
    item(Cmd::Tool(Tool::Counter), "Numbered step   N"),
    item(Cmd::Tool(Tool::Pixelate), "Pixelate   B"),
    item(Cmd::Gap, ""),
    item(Cmd::Color(0), "Red   1"),
    item(Cmd::Color(1), "Amber   2"),
    item(Cmd::Color(2), "Green   3"),
    item(Cmd::Color(3), "Blue   4"),
    item(Cmd::Color(4), "Black   5"),
    item(Cmd::Color(5), "White   6"),
    item(Cmd::Width, "Thickness   Wheel"),
    item(Cmd::Gap, ""),
    item(Cmd::Undo, "Undo   Ctrl+Z"),
    item(Cmd::Redo, "Redo   Ctrl+Y"),
    item(Cmd::Gap, ""),
    item(Cmd::Copy, "Copy to clipboard   Enter"),
    item(Cmd::Save, "Save as\u{2026}   Ctrl+S"),
    item(Cmd::Close, "Cancel   Esc"),
];

/// Where the toolbar and its items are.
pub struct Toolbar {
    pub area: RECT,
    scale: f32,
}

impl Toolbar {
    const PADDING: i32 = 6;
    const BUTTON: i32 = 28;

    pub fn new(selection: &RECT, monitor: &RECT, scale: f32) -> Toolbar {
        let px = |length| scaled(scale, length);
        let width = ITEMS
            .iter()
            .map(|item| Toolbar::step(scale, item))
            .sum::<i32>();
        let width = width + px(Toolbar::PADDING) * 2;
        let height = px(Toolbar::BUTTON) + px(Toolbar::PADDING) * 2;
        let (margin, edge) = (px(10), px(4));
        let mut top = selection.bottom + margin;
        if top + height > monitor.bottom - edge {
            // No room below, so above; and if there is none either, inside.
            top = selection.top - margin - height;
            if top < monitor.top + edge {
                top = selection.bottom - height - margin;
            }
        }
        let area = rect(selection.right - width, top, width, height);
        Toolbar {
            area: keep_inside(area, monitor, edge),
            scale,
        }
    }

    /// From the start of an item to the start of the next.
    fn step(scale: f32, item: &Item) -> i32 {
        match item.cmd {
            Cmd::Gap => scaled(scale, 11),
            Cmd::Color(_) => scaled(scale, 22),
            _ => scaled(scale, Toolbar::BUTTON) + scaled(scale, 2),
        }
    }

    pub fn items(&self) -> impl Iterator<Item = (&'static Item, RECT)> {
        let padding = scaled(self.scale, Toolbar::PADDING);
        let height = scaled(self.scale, Toolbar::BUTTON);
        let (mut left, top) = (self.area.left + padding, self.area.top + padding);
        let scale = self.scale;
        ITEMS.iter().map(move |item| {
            let step = Toolbar::step(scale, item);
            let space = if matches!(item.cmd, Cmd::Gap | Cmd::Color(_)) {
                0
            } else {
                scaled(scale, 2)
            };
            let area = rect(left, top, step - space, height);
            left += step;
            (item, area)
        })
    }
}

/// The name of the item under the cursor, and where it is shown.
pub unsafe fn tip(overlay: &Overlay) -> Option<(Text, RECT)> {
    let toolbar = overlay.toolbar()?;
    let (item, area) = toolbar
        .items()
        .find(|(item, _)| Some(item.cmd) == overlay.hot)?;
    let px = |length| scaled(toolbar.scale, length);
    let text = text!(item.tip);
    let (width, height) = measure(overlay.image.dc, &text, Font::chrome(px(12)));
    let (width, height) = (width + px(9) * 2, height + px(5) * 2);
    let mut top = toolbar.area.top - height - px(6);
    if top < overlay.home.top + px(4) {
        top = toolbar.area.bottom + px(6);
    }
    let left = (area.left + area.right - width) / 2;
    Some((
        text,
        keep_inside(rect(left, top, width, height), &overlay.home, px(4)),
    ))
}

/// The size of the selection, above its upper left corner.
pub unsafe fn badge(overlay: &Overlay) -> Option<(Text, RECT)> {
    let selection = overlay.selection?;
    let px = |length| scaled(overlay.home_scale, length);
    let (width, height) = (
        selection.right - selection.left,
        selection.bottom - selection.top,
    );
    let text = text!("~ \u{D7} ~", number(width), number(height));
    let (width, height) = measure(overlay.image.dc, &text, Font::chrome(px(12)));
    let (width, height) = (width + px(9) * 2, height + px(5) * 2);
    let corner = POINT {
        x: selection.left,
        y: selection.top,
    };
    let (monitor, _) = capture::monitor(&overlay.screen, corner);
    let mut top = selection.top - height - px(7);
    if top < monitor.top + px(4) {
        top = selection.top + px(7);
    }
    Some((
        text,
        keep_inside(rect(selection.left, top, width, height), &monitor, px(4)),
    ))
}

/// What can be done, as long as nothing is selected.
pub unsafe fn hint(overlay: &Overlay) -> Option<(Text, RECT)> {
    if overlay.selection.is_some() {
        return None;
    }
    let px = |length| scaled(overlay.scale, length);
    let text = text!(
        "Drag to select     \u{B7}     Click to grab a window     \
         \u{B7}     C copies the colour     \u{B7}     Esc cancels"
    );
    let (width, height) = measure(overlay.image.dc, &text, Font::chrome(px(12)));
    let (width, height) = (width + px(9) * 2, height + px(5) * 2);
    let left = (overlay.monitor.left + overlay.monitor.right - width) / 2;
    Some((
        text,
        rect(
            left,
            overlay.monitor.bottom - height - px(48),
            width,
            height,
        ),
    ))
}

/// Pixels in a row of the magnifier; odd, so that one is in the middle.
const ZOOMED: i32 = 15;

pub fn magnifier(overlay: &Overlay) -> Option<RECT> {
    if !overlay.shows_magnifier() {
        return None;
    }
    let px = |length| scaled(overlay.scale, length);
    let width = px(8) * ZOOMED + px(7) * 2;
    let height = width + px(17) * 2;
    let (cursor, monitor) = (overlay.cursor, &overlay.monitor);
    let mut left = cursor.x + px(20);
    let mut top = cursor.y + px(20);
    if left + width > monitor.right - px(6) {
        left = cursor.x - px(20) - width;
    }
    if top + height > monitor.bottom - px(6) {
        top = cursor.y - px(20) - height;
    }
    Some(keep_inside(rect(left, top, width, height), monitor, px(6)))
}

/// The two lines that cross at the cursor.
pub fn guides(overlay: &Overlay) -> [RECT; 2] {
    let thick = scaled(overlay.scale, 1);
    let (width, height) = (overlay.image.width, overlay.image.height);
    [
        rect(0, overlay.cursor.y, width, thick),
        rect(overlay.cursor.x, 0, thick, height),
    ]
}

// ------------------------------------------------------------------------------------- Drawing

fn panel(canvas: &Canvas, area: &RECT, radius: i32, alpha: u32, edge_alpha: u32) {
    let half = at(
        (area.right - area.left) as f32 / 2.0,
        (area.bottom - area.top) as f32 / 2.0,
    );
    let middle = at(area.left as f32 + half.x, area.top as f32 + half.y);
    let radius = radius as f32;
    canvas.draw(&Box(middle, half, radius), None, PANEL, alpha);
    // Through the middle of the outermost pixels.
    let inner = Box(middle, at(half.x - 0.5, half.y - 0.5), radius - 0.5);
    canvas.draw(&inner, Some(0.5), PANEL_EDGE, edge_alpha);
}

unsafe fn pill(canvas: &Canvas, dc: HDC, label: (Text, RECT), scale: f32, ink: u32, alpha: u32) {
    let (text, area) = label;
    panel(canvas, &area, scaled(scale, 5), alpha, 200);
    write(
        dc,
        &text,
        area,
        ink,
        CENTERED,
        Font::chrome(scaled(scale, 12)),
    );
}

/// Lines around a rectangle.
fn frame_lines(canvas: &Canvas, area: &RECT, color: u32, thick: i32) {
    let outer = grow(area, thick);
    let (width, height) = (outer.right - outer.left, area.bottom - area.top);
    canvas.fill(rect(outer.left, outer.top, width, thick), color, 255);
    canvas.fill(rect(outer.left, area.bottom, width, thick), color, 255);
    canvas.fill(rect(outer.left, area.top, thick, height), color, 255);
    canvas.fill(rect(area.right, area.top, thick, height), color, 255);
}

/// The image of a command, in a square box.
unsafe fn icon(canvas: &Canvas, dc: HDC, cmd: Cmd, corner: Point, size: f32, ink: u32, alpha: u32) {
    let p = |x: f32, y: f32| at(corner.x + size * x, corner.y + size * y);
    let area = |x: f32, y: f32, w: f32, h: f32| {
        (
            p(x + w / 2.0, y + h / 2.0),
            at(size * w / 2.0, size * h / 2.0),
        )
    };
    let half = (size * 0.115).max(1.3) / 2.0;
    let line = |a, b| canvas.draw(&Line(a, b), Some(half), ink, alpha);
    let polygon = |points: &[Point]| canvas.draw(&Polygon(points), None, ink, alpha);
    let glyph = |glyph: &str, part: f32| {
        // GDI cannot draw text with an opacity.
        let color = blend(PANEL, ink, alpha);
        let area = rect(corner.x as i32, corner.y as i32, size as i32, size as i32);
        let font = Font::image(((size * part) as i32).max(8)).bold();
        write(dc, &text!(glyph), area, color, CENTERED, font);
    };

    match cmd {
        Cmd::Tool(Tool::Select) => polygon(&[
            p(0.30, 0.08),
            p(0.30, 0.86),
            p(0.46, 0.68),
            p(0.58, 0.94),
            p(0.71, 0.87),
            p(0.59, 0.62),
            p(0.80, 0.58),
        ]),
        Cmd::Tool(Tool::Pen) => {
            // A filled body, so that it does not look like the line.
            polygon(&[
                p(0.10, 0.90),
                p(0.22, 0.60),
                p(0.70, 0.10),
                p(0.90, 0.30),
                p(0.40, 0.78),
            ]);
            let cut = Line(p(0.22, 0.60), p(0.40, 0.78));
            canvas.draw(&cut, Some((half * 0.7).max(0.5)), PANEL, alpha / 3);
        }
        Cmd::Tool(Tool::Line) => line(p(0.14, 0.86), p(0.86, 0.14)),
        Cmd::Tool(Tool::Arrow) => {
            line(p(0.14, 0.86), p(0.68, 0.32));
            polygon(&[p(0.90, 0.10), p(0.52, 0.18), p(0.82, 0.48)]);
        }
        Cmd::Tool(Tool::Rect) => {
            let (middle, size) = area(0.13, 0.22, 0.74, 0.56);
            canvas.draw(&Box(middle, size, 0.0), Some(half), ink, alpha);
        }
        Cmd::Tool(Tool::Ellipse) => {
            let (middle, size) = area(0.10, 0.18, 0.80, 0.64);
            canvas.draw(&Ellipse(middle, size), Some(half), ink, alpha);
        }
        Cmd::Tool(Tool::Highlight) => {
            let mark = flat_line(p(0.10, 0.58), p(0.90, 0.22), size * 0.15);
            canvas.draw(&Polygon(&mark), None, ink, alpha / 3);
            line(p(0.10, 0.92), p(0.90, 0.92));
        }
        Cmd::Tool(Tool::Text) => glyph("T", 0.92),
        Cmd::Tool(Tool::Counter) => {
            let (middle, radius) = area(0.08, 0.08, 0.84, 0.84);
            canvas.draw(&Ellipse(middle, radius), Some(half), ink, alpha);
            glyph("1", 0.52);
        }
        Cmd::Tool(Tool::Pixelate) => {
            // Different shades: a checkerboard would look like a diamond at this size.
            for (index, shade) in [100, 34, 74, 40, 90, 28, 78, 44, 100]
                .into_iter()
                .enumerate()
            {
                let (x, y) = ((index % 3) as f32, (index / 3) as f32);
                let (middle, size) = area(0.11 + 0.26 * x, 0.11 + 0.26 * y, 0.2236, 0.2236);
                canvas.draw(&Box(middle, size, 0.0), None, ink, alpha * shade / 100);
            }
        }
        Cmd::Undo | Cmd::Redo => {
            // Half a circle with a head on one end.
            let (middle, radius) = area(0.12, 0.30, 0.76, 0.68);
            let arc = [
                1.0, 0.924, 0.707, 0.383, 0.0, -0.383, -0.707, -0.924, -1.0f32,
            ];
            let arc = arc.map(|x| {
                at(
                    middle.x + radius.x * x,
                    middle.y - radius.y * sqrt(1.0 - x * x),
                )
            });
            canvas.path(&arc, half, ink, alpha);
            let end = if cmd == Cmd::Undo { arc[8] } else { arc[0] };
            let (wide, high) = (size * 0.15, size * 0.24);
            polygon(&[
                at(end.x, end.y + high),
                at(end.x - wide, end.y - high * 0.15),
                at(end.x + wide, end.y - high * 0.15),
            ]);
        }
        Cmd::Copy => {
            let (middle, size) = area(0.08, 0.08, 0.54, 0.54);
            canvas.draw(&Box(middle, size, 0.0), Some(half), ink, alpha);
            let (middle, size) = area(0.38, 0.38, 0.54, 0.54);
            canvas.draw(&Box(middle, size, 0.0), None, ink, alpha);
        }
        Cmd::Save => {
            line(p(0.50, 0.08), p(0.50, 0.52));
            polygon(&[p(0.50, 0.74), p(0.24, 0.42), p(0.76, 0.42)]);
            line(p(0.14, 0.92), p(0.86, 0.92));
        }
        Cmd::Close => {
            line(p(0.20, 0.20), p(0.80, 0.80));
            line(p(0.80, 0.20), p(0.20, 0.80));
        }
        Cmd::Color(_) | Cmd::Width | Cmd::Gap => {}
    }
}

unsafe fn draw_toolbar(canvas: &Canvas, dc: HDC, overlay: &Overlay, toolbar: &Toolbar) {
    let accent = crate::config().accent;
    let px = |length| scaled(toolbar.scale, length);
    panel(canvas, &toolbar.area, px(8), 244, 220);

    for (item, area) in toolbar.items() {
        if !canvas
            .clips
            .iter()
            .any(|clip| overlap(clip, &grow(&area, 2)).is_some())
        {
            continue;
        }
        let (width, height) = (
            (area.right - area.left) as f32,
            (area.bottom - area.top) as f32,
        );
        let half = at(width / 2.0, height / 2.0);
        let middle = at(area.left as f32 + half.x, area.top as f32 + half.y);
        let circle = |radius: f32| Ellipse(middle, at(radius, radius));
        let hot = overlay.hot == Some(item.cmd);
        let active = item.cmd == Cmd::Tool(overlay.tool);
        let dimmed = match item.cmd {
            Cmd::Undo => overlay.shapes.is_empty(),
            Cmd::Redo => overlay.undone.is_empty(),
            _ => false,
        };
        if active {
            canvas.draw(&Box(middle, half, px(6) as f32), None, accent, 58);
        } else if hot && !dimmed && !matches!(item.cmd, Cmd::Color(_)) {
            canvas.draw(&Box(middle, half, px(6) as f32), None, HOVER, 155);
        }

        match item.cmd {
            Cmd::Gap => {
                let height = (height * 0.68) as i32;
                let top = middle.y as i32 - height / 2;
                canvas.fill(rect(middle.x as i32, top, 1, height), PANEL_EDGE, 135);
            }
            Cmd::Color(index) => {
                let color = COLORS[index];
                let radius = width * 0.30;
                let ring = circle(radius + px(3) as f32);
                if overlay.color == color {
                    let stroke = (px(2) as f32 * 0.85).max(1.5) / 2.0;
                    canvas.draw(&ring, Some(stroke), INK, 235);
                } else if hot {
                    canvas.draw(&ring, Some(0.5), INK, 85);
                }
                canvas.draw(&circle(radius), None, color, 255);
                if index >= 4 {
                    canvas.draw(&circle(radius), Some(0.5), INK_MUTED, 130);
                }
            }
            Cmd::Width => {
                let radius = overlay.width as f32 * toolbar.scale * 0.8 + 1.1;
                canvas.draw(&circle(radius.max(1.6)), None, INK, 255);
            }
            cmd => {
                let (ink, alpha) = match () {
                    _ if active => (accent, 255),
                    _ if dimmed => (INK_MUTED, 70),
                    _ if cmd == Cmd::Close => (0xFF7676, 238),
                    _ => (INK, 255),
                };
                let size = width * 0.72;
                let corner = at(middle.x - size / 2.0, middle.y - size / 2.0);
                icon(canvas, dc, cmd, corner, size, ink, alpha);
            }
        }
    }
}

unsafe fn draw_magnifier(canvas: &Canvas, dc: HDC, overlay: &Overlay, area: &RECT) {
    let px = |length| scaled(overlay.scale, length);
    let (cell, size) = (px(8), px(8) * ZOOMED);
    let (left, top) = (area.left + px(7), area.top + px(7));
    panel(canvas, area, px(7), 244, 215);

    let half = ZOOMED / 2;
    let cursor = overlay.cursor;
    for row in 0..ZOOMED {
        for column in 0..ZOOMED {
            let p = POINT {
                x: cursor.x + column - half,
                y: cursor.y + row - half,
            };
            let cell = rect(left + column * cell, top + row * cell, cell, cell);
            canvas.fill(cell, overlay.image.at(p), 255);
        }
    }
    for line in 1..ZOOMED {
        canvas.fill(rect(left + line * cell, top, 1, size), WHITE, 38);
        canvas.fill(rect(left, top + line * cell, size, 1), WHITE, 38);
    }
    // Around the pixel in the middle, on the lines of the grid.
    let ring = |x: i32, y: i32, size: i32| {
        let half = size as f32 / 2.0;
        Box(
            at(x as f32 + half + 0.5, y as f32 + half + 0.5),
            at(half, half),
            0.0,
        )
    };
    let stroke = (px(2) as f32 * 0.9).max(1.5) / 2.0;
    let accent = crate::config().accent;
    canvas.draw(
        &ring(left + half * cell, top + half * cell, cell),
        Some(stroke),
        accent,
        255,
    );
    canvas.draw(
        &ring(left - 1, top - 1, size + 1),
        Some(0.5),
        PANEL_EDGE,
        70,
    );

    let row = px(17);
    let color = overlay.image.at(cursor);
    let place = text!(
        "~, ~",
        number(cursor.x + overlay.screen.left),
        number(cursor.y + overlay.screen.top)
    );
    let font = Font::chrome(px(12));
    write(
        dc,
        &place,
        rect(left, top + size, size, row),
        INK_MUTED,
        LEFT,
        font,
    );
    let chip = px(9);
    let chip_area = rect(left, top + size + row + (row - chip) / 2, chip, chip);
    canvas.fill(chip_area, PANEL_EDGE, 255);
    canvas.fill(grow(&chip_area, -1), color, 255);
    let line = rect(left + chip + px(6), top + size + row, size, row);
    write(dc, &hex(color), line, INK, LEFT, font.bold());
}

/// The frozen screen, dimmed except for the selection, or less at the window under the cursor.
unsafe fn draw_base(overlay: &Overlay, clips: &[RECT]) {
    let strength = crate::config().dim;
    let keep = match (overlay.selection, overlay.snap) {
        (Some(selection), _) => Some((selection, 0)),
        (None, snap) => snap.map(|snap| (snap, strength / 3)),
    };
    let width = overlay.image.width as usize;
    let (image, back) = (&overlay.image, &overlay.back);
    let rows = |clip: &RECT, top: i32, bottom: i32| {
        for y in top..bottom {
            let start = y as usize * width;
            let from = &image.pixels()[start..][..width];
            let to = unsafe { core::slice::from_raw_parts_mut(back.pixels.add(start), width) };
            let (left, right) = (clip.left as usize, clip.right as usize);
            let (mut low, mut high, mut soft) = (right, right, 0);
            if let Some((keep, strength)) = keep
                && (keep.top..keep.bottom).contains(&y)
            {
                low = (keep.left.max(0) as usize).clamp(left, right);
                high = (keep.right.max(0) as usize).clamp(low, right);
                soft = strength;
            }
            dim(&mut to[left..low], &from[left..low], DIM, strength);
            if soft == 0 {
                to[low..high].copy_from_slice(&from[low..high]);
            } else {
                dim(&mut to[low..high], &from[low..high], DIM, soft);
            }
            dim(&mut to[high..right], &from[high..right], DIM, strength);
        }
    };
    for clip in clips {
        // Only worth it for a large part of a screen, as in the first frame.
        const BAND: i32 = 64;
        let bands = (clip.bottom - clip.top + BAND - 1) / BAND;
        if (clip.right - clip.left) * (clip.bottom - clip.top) < 512 * 1024 {
            rows(clip, clip.top, clip.bottom);
        } else {
            parallel(bands as usize, &|band| {
                let top = clip.top + band as i32 * BAND;
                rows(clip, top, (top + BAND).min(clip.bottom));
            });
        }
    }
}

/// Draws the parts of the overlay that are in `region`, which is made up of `clips`.
pub unsafe fn frame(overlay: &Overlay, region: HRGN, clips: Vec<RECT>) {
    let accent = crate::config().accent;
    let dc = overlay.back.dc;
    draw_base(overlay, &clips);
    SelectClipRgn(dc, region);
    let origin = POINT { x: 0, y: 0 };
    let (pixels, width) = (overlay.back.pixels, overlay.back.width);
    let canvas = Canvas {
        pixels,
        width,
        origin,
        clips,
    };
    let canvas = &canvas;

    if let Some(selection) = overlay.selection {
        let inside = canvas
            .clips
            .iter()
            .filter_map(|clip| overlap(clip, &selection))
            .collect();
        let part = Canvas {
            clips: inside,
            ..*canvas
        };
        if !part.clips.is_empty() {
            IntersectClipRect(
                dc,
                selection.left,
                selection.top,
                selection.right,
                selection.bottom,
            );
            for shape in overlay.shapes.iter().chain(&overlay.live) {
                let area = bounds(dc, shape);
                if part.clips.iter().any(|clip| overlap(clip, &area).is_some()) {
                    draw_shape(&part, dc, &overlay.image, shape);
                }
            }
            SelectClipRgn(dc, region);
        }
        let px = |length| scaled(overlay.home_scale, length);
        if let Some(shape) = overlay.edited()
            && overlay.caret
        {
            let (_, _, end) = measure_shape(dc, shape);
            let start = shape.points[0];
            let height = text_size(shape.width);
            let caret = rect(start.x + end.x + 1, start.y + end.y + 2, px(2), height);
            canvas.fill(caret, shape.color, 255);
        }

        frame_lines(canvas, &selection, accent, px(1));
        let (left, top, right, bottom) = (
            selection.left,
            selection.top,
            selection.right,
            selection.bottom,
        );
        if overlay.is_ready() && (right - left).min(bottom - top) >= px(20) {
            let radius = px(5).max(3) as f32;
            let stroke = (px(2) as f32 * 0.8).max(1.4) / 2.0;
            let (middle_x, middle_y) = ((left + right) / 2, (top + bottom) / 2);
            for (x, y) in [
                (left, top),
                (middle_x, top),
                (right, top),
                (right, middle_y),
                (right, bottom),
                (middle_x, bottom),
                (left, bottom),
                (left, middle_y),
            ] {
                let handle = Ellipse(at(x as f32, y as f32), at(radius, radius));
                canvas.draw(&handle, None, WHITE, 255);
                canvas.draw(&handle, Some(stroke), accent, 255);
            }
        }
        if let Some(badge) = badge(overlay) {
            pill(canvas, dc, badge, overlay.home_scale, INK, 236);
        }
    } else {
        guides(overlay)
            .into_iter()
            .for_each(|line| canvas.fill(line, accent, 120));
        if let Some(snap) = overlay.snap {
            frame_lines(canvas, &snap, accent, scaled(overlay.scale, 2));
        }
        if let Some(hint) = hint(overlay) {
            pill(canvas, dc, hint, overlay.scale, INK_MUTED, 210);
        }
    }

    if let Some(toolbar) = overlay.toolbar() {
        draw_toolbar(canvas, dc, overlay, &toolbar);
        if let Some(tip) = tip(overlay) {
            pill(canvas, dc, tip, toolbar.scale, INK, 240);
        }
    }
    if let Some(area) = magnifier(overlay) {
        draw_magnifier(canvas, dc, overlay, &area);
    }
    SelectClipRgn(dc, null_mut());
}
