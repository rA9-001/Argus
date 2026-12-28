//! The overlay on top of the frozen screen: selecting, annotating, and what comes of it.

use alloc::vec::Vec;
use core::mem::{replace, take, zeroed};
use core::ptr::null_mut;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::PCWSTR;

use crate::capture::{self, Surface, Windows, contains};
use crate::config::Grab;
use crate::diagnose::{Clock, trace};
use crate::output::{self, Copy as Copied};
use crate::paint::{self, COLORS, Label, Toolbar, grow, scaled};
use crate::raster::overlap;
use crate::text::{Text, hex, number};
use crate::tray::{self, toast};
use crate::{Global, config, names};

#[derive(Clone, Copy, PartialEq)]
pub enum Tool {
    Select,
    Pen,
    Line,
    Arrow,
    Rect,
    Ellipse,
    Highlight,
    Text,
    Counter,
    Pixelate,
}

/// What a button on the toolbar does.
#[derive(Clone, Copy, PartialEq)]
pub enum Cmd {
    Tool(Tool),
    Color(usize),
    Width,
    Undo,
    Redo,
    Copy,
    Save,
    Close,
    /// Only a line between buttons.
    Gap,
}

/// An annotation. It stays geometry until it is exported.
pub struct Shape {
    pub tool: Tool,
    pub color: u32,
    pub width: i32,
    /// The way of the pen; start and end of the others, or only a place.
    pub points: Vec<POINT>,
    pub text: Text,
    pub number: i32,
}

/// The sides of the selection that are being moved. All of them move the selection itself.
#[derive(Clone, Copy, PartialEq)]
struct Grip {
    left: bool,
    top: bool,
    right: bool,
    bottom: bool,
}

/// What the pressed mouse button is doing.
enum Drag {
    Nothing,
    Button(Cmd),
    Select(POINT),
    Draw,
    /// Where it started, and the selection back then.
    Move(Grip, POINT, RECT),
}

/// Something that involves more than the state of the overlay.
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Nothing,
    Copy,
    Save(bool),
    CopyColor,
    MoveCursor(i32, i32),
    Close,
}

/// All coordinates are pixels of the captured image, and also of the overlay window.
pub struct Overlay {
    pub window: HWND,
    /// The captured area, in the coordinates of Windows.
    pub screen: RECT,
    pub image: Surface,
    /// A part of a frame is put together here, then shown at once.
    pub strip: Surface,
    windows: Windows,

    pub selection: Option<RECT>,
    /// The window under the cursor, as long as nothing is selected.
    pub snap: Option<RECT>,
    pub cursor: POINT,
    /// The monitor the cursor is on.
    pub monitor: RECT,
    pub scale: f32,
    /// The monitor the toolbar is on.
    pub home: RECT,
    pub home_scale: f32,

    drag: Drag,
    pub hot: Option<Cmd>,
    hot_grip: Option<Grip>,

    pub tool: Tool,
    pub color: u32,
    pub width: i32,
    pub shapes: Vec<Shape>,
    pub undone: Vec<Shape>,
    pub live: Option<Shape>,
    /// The last shape is a text that is being typed.
    editing: bool,
    pub caret: bool,
    pub magnifier: bool,

    shown: View,
    /// Areas to draw again, besides what differs from `shown`.
    stale: Vec<RECT>,
}

/// What is on the screen besides annotations. From two of these, `refresh` tells what to draw.
struct View {
    selection: Option<RECT>,
    snap: Option<RECT>,
    ready: bool,
    guides: Option<[RECT; 2]>,
    toolbar: Option<RECT>,
    magnifier: Option<RECT>,
    labels: Labels,
    cursor: POINT,
    /// What the toolbar shows: item under the cursor, tool, colour, width, undo and redo.
    look: Option<(Option<Cmd>, Tool, u32, i32, bool, bool)>,
}

pub struct Labels {
    pub hint: Label,
    pub badge: Label,
    pub tip: Label,
}

static OVERLAY: Global<Overlay> = Global::new(Overlay::new());
static LAST_SELECTION: Global<Option<RECT>> = Global::new(None);
/// The overlay is being opened, or a dialog is in front of it. It must not close itself then.
static HOLD: Global<bool> = Global::new(false);

/// Windows calls `overlay_window` from inside of other calls. So nobody may hold on to this
/// reference while calling a function that sends messages.
unsafe fn overlay() -> &'static mut Overlay {
    &mut *OVERLAY.get()
}

/// The next frame is there because the mouse has moved.
static MOVED: Global<bool> = Global::new(false);

/// How many rows of the screen are drawn at once.
const STRIP: i32 = 128;

const CARET_TIMER: usize = 1;
/// Closes an overlay that never came to the front.
const LOST_TIMER: usize = 2;

const NO_AREA: RECT = RECT {
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
};

fn same(a: &RECT, b: &RECT) -> bool {
    (a.left, a.top, a.right, a.bottom) == (b.left, b.top, b.right, b.bottom)
}

fn same_option(a: &Option<RECT>, b: &Option<RECT>) -> bool {
    same(&a.unwrap_or(NO_AREA), &b.unwrap_or(NO_AREA))
}

/// The rectangle between two corners.
fn between(a: POINT, b: POINT) -> RECT {
    RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x),
        bottom: a.y.max(b.y),
    }
}

impl Overlay {
    pub const fn new() -> Self {
        Overlay {
            window: null_mut(),
            screen: NO_AREA,
            image: Surface::NONE,
            strip: Surface::NONE,
            windows: Windows::NONE,
            selection: None,
            snap: None,
            cursor: POINT { x: 0, y: 0 },
            monitor: NO_AREA,
            scale: 1.0,
            home: NO_AREA,
            home_scale: 1.0,
            drag: Drag::Nothing,
            hot: None,
            hot_grip: None,
            tool: Tool::Select,
            color: COLORS[0],
            width: 3,
            shapes: Vec::new(),
            undone: Vec::new(),
            live: None,
            editing: false,
            caret: true,
            magnifier: true,
            shown: View {
                selection: None,
                snap: None,
                ready: false,
                guides: None,
                toolbar: None,
                magnifier: None,
                labels: Labels {
                    hint: None,
                    badge: None,
                    tip: None,
                },
                cursor: POINT { x: 0, y: 0 },
                look: None,
            },
            stale: Vec::new(),
        }
    }

    /// Freezes the screen and finds everything on it.
    pub unsafe fn capture(&mut self) -> bool {
        self.screen = capture::screen_area();
        let Some(image) = capture::screen(&self.screen) else {
            return false;
        };
        let Some(strip) = Surface::new(image.width, STRIP) else {
            return false;
        };
        (self.image, self.strip) = (image, strip);
        self.windows = Windows::find(&self.screen);
        true
    }

    // ------------------------------------------------------------------------- What is visible

    /// The selection is made and can be changed or drawn on.
    pub fn is_ready(&self) -> bool {
        self.selection.is_some() && !matches!(self.drag, Drag::Select(_))
    }

    pub fn shows_magnifier(&self) -> bool {
        let sizing = match self.drag {
            Drag::Move(grip, ..) => grip != Grip::ALL,
            _ => !self.is_ready(),
        };
        self.magnifier && !self.editing && sizing
    }

    pub fn toolbar(&self) -> Option<Toolbar> {
        let selection = self.selection.filter(|_| self.is_ready())?;
        Some(Toolbar::new(&selection, &self.home, self.home_scale))
    }

    /// The text that is being typed.
    pub fn edited(&self) -> Option<&Shape> {
        self.shapes.last().filter(|_| self.editing)
    }

    unsafe fn view(&self) -> View {
        View {
            selection: self.selection,
            snap: self.snap.filter(|_| self.selection.is_none()),
            ready: self.is_ready(),
            guides: self.selection.is_none().then(|| paint::guides(self)),
            toolbar: self.toolbar().map(|toolbar| toolbar.area),
            magnifier: paint::magnifier(self),
            labels: Labels {
                hint: paint::hint(self),
                badge: paint::badge(self),
                tip: paint::tip(self),
            },
            cursor: self.cursor,
            look: Some((
                self.hot,
                self.tool,
                self.color,
                self.width,
                self.shapes.is_empty(),
                self.undone.is_empty(),
            )),
        }
    }

    /// The labels, as of the last `refresh`.
    pub fn labels(&self) -> &Labels {
        &self.shown.labels
    }

    /// The region that has to be drawn again because of what changed since the last time.
    pub unsafe fn refresh(&mut self) -> HRGN {
        if !same_option(&self.selection, &self.shown.selection)
            && let Some(selection) = self.selection
        {
            let corner = POINT {
                x: selection.right - 1,
                y: selection.bottom - 1,
            };
            (self.home, self.home_scale) = capture::monitor(&self.screen, corner);
        }
        let new = self.view();
        let old = replace(&mut self.shown, new);
        let new = &self.shown;

        let region = CreateRectRgn(0, 0, 0, 0);
        let part = CreateRectRgn(0, 0, 0, 0);
        let add = |area: &RECT| {
            SetRectRgn(part, area.left, area.top, area.right, area.bottom);
            CombineRgn(region, region, part, RGN_OR);
        };
        let add_both = |a: &Option<RECT>, b: &Option<RECT>| {
            a.iter().chain(b).for_each(add);
        };

        take(&mut self.stale).iter().for_each(add);
        let look_changed = old.look != new.look;
        let selection_changed = !same_option(&old.selection, &new.selection);
        if selection_changed || old.ready != new.ready {
            // What became brighter or darker...
            let [a, b] = [&old, new].map(|view| view.selection.unwrap_or(NO_AREA));
            let other = CreateRectRgn(b.left, b.top, b.right, b.bottom);
            SetRectRgn(part, a.left, a.top, a.right, a.bottom);
            CombineRgn(part, part, other, RGN_XOR);
            CombineRgn(region, region, part, RGN_OR);
            DeleteObject(other);
            // ...and the frames with their handles.
            let reach = scaled(self.home_scale.max(self.scale), 14);
            for area in old.selection.iter().chain(&new.selection) {
                let (outer, inner) = (grow(area, reach), grow(area, -reach));
                add(&RECT {
                    bottom: area.top + reach,
                    ..outer
                });
                add(&RECT {
                    top: area.bottom - reach,
                    ..outer
                });
                add(&RECT {
                    right: inner.left,
                    ..outer
                });
                add(&RECT {
                    left: inner.right,
                    ..outer
                });
            }
        }
        if !same_option(&old.snap, &new.snap) {
            let frame = scaled(self.scale, 2);
            let wider = |area: Option<RECT>| area.map(|area| grow(&area, frame));
            add_both(&wider(old.snap), &wider(new.snap));
        }
        let moved = (old.cursor.x, old.cursor.y) != (new.cursor.x, new.cursor.y);
        if moved || old.guides.is_some() != new.guides.is_some() {
            old.guides.iter().chain(&new.guides).flatten().for_each(add);
        }
        let place = |label: &Label| label.as_ref().map(|label| label.1);
        for (old, new, changed) in [
            (old.magnifier, new.magnifier, moved),
            (place(&old.labels.hint), place(&new.labels.hint), false),
            (
                place(&old.labels.badge),
                place(&new.labels.badge),
                selection_changed,
            ),
            (place(&old.labels.tip), place(&new.labels.tip), look_changed),
        ] {
            if changed || !same_option(&old, &new) {
                add_both(&old, &new);
            }
        }
        if look_changed || !same_option(&old.toolbar, &new.toolbar) {
            add_both(&old.toolbar, &new.toolbar);
        }
        DeleteObject(part);
        region
    }

    unsafe fn redraw(&mut self) {
        let region = self.refresh();
        if !self.window.is_null() {
            InvalidateRgn(self.window, region, 0);
        }
        DeleteObject(region);
    }

    unsafe fn redraw_shape(&mut self, index: usize) {
        if let Some(shape) = self.shapes.get(index) {
            self.stale.push(paint::bounds(self.image.dc, shape));
        }
    }

    unsafe fn redraw_edited(&mut self) {
        if self.editing {
            self.redraw_shape(self.shapes.len() - 1);
        }
    }

    // --------------------------------------------------------------------------------- Changes

    pub unsafe fn move_cursor(&mut self, to: POINT) {
        self.cursor = to;
        (self.monitor, self.scale) = capture::monitor(&self.screen, to);
    }

    unsafe fn select(&mut self, area: RECT) {
        // Everything stays inside of the image, and the right way around.
        let [left, right] = [area.left, area.right].map(|x| x.clamp(0, self.image.width));
        let [top, bottom] = [area.top, area.bottom].map(|y| y.clamp(0, self.image.height));
        self.selection = Some(between(
            POINT { x: left, y: top },
            POINT {
                x: right,
                y: bottom,
            },
        ));
    }

    /// How far an area can be moved. It stops at the edges, and does not get smaller there.
    fn keep_in_image(&self, area: &RECT, x: i32, y: i32) -> (i32, i32) {
        let x = x.min(self.image.width - area.right).max(-area.left);
        (x, y.min(self.image.height - area.bottom).max(-area.top))
    }

    fn deselect(&mut self) {
        self.selection = None;
        self.shapes.clear();
        self.undone.clear();
    }

    unsafe fn add_shape(&mut self, shape: Shape) {
        self.shapes.push(shape);
        self.undone.clear();
        self.redraw_shape(self.shapes.len() - 1);
    }

    unsafe fn new_shape(&self, points: &[POINT]) -> Shape {
        Shape {
            tool: self.tool,
            color: self.color,
            width: scaled(self.scale, self.width),
            points: points.to_vec(),
            text: Text::EMPTY,
            number: self
                .shapes
                .iter()
                .map(|shape| shape.number)
                .max()
                .unwrap_or(0)
                + 1,
        }
    }

    pub unsafe fn finish_text(&mut self, keep: bool) {
        self.redraw_edited();
        if self
            .edited()
            .is_some_and(|shape| !keep || shape.text.is_empty())
        {
            self.shapes.pop();
        }
        if replace(&mut self.editing, false) {
            KillTimer(self.window, CARET_TIMER);
        }
    }

    unsafe fn undo(&mut self) {
        if self.editing {
            return self.finish_text(false);
        }
        if !self.shapes.is_empty() {
            self.redraw_shape(self.shapes.len() - 1);
            self.undone.extend(self.shapes.pop());
        }
    }

    unsafe fn redo(&mut self) {
        self.finish_text(true);
        if let Some(shape) = self.undone.pop() {
            self.shapes.push(shape);
            self.redraw_shape(self.shapes.len() - 1);
        }
    }

    unsafe fn set_width(&mut self, width: i32) {
        self.width = width.clamp(1, 12);
        if self.editing {
            self.redraw_edited();
            let width = scaled(self.scale, self.width);
            self.shapes
                .last_mut()
                .into_iter()
                .for_each(|shape| shape.width = width);
            self.redraw_edited();
        }
    }

    unsafe fn apply(&mut self, cmd: Cmd) -> Action {
        match cmd {
            Cmd::Tool(tool) => {
                if self.tool != tool {
                    self.finish_text(true);
                    self.tool = tool;
                }
            }
            Cmd::Color(index) => {
                self.color = COLORS[index];
                if self.editing {
                    self.redraw_edited();
                    self.shapes
                        .last_mut()
                        .into_iter()
                        .for_each(|shape| shape.color = COLORS[index]);
                }
            }
            Cmd::Width => self.set_width(match self.width {
                8.. => 1,
                width => width + if width >= 4 { 2 } else { 1 },
            }),
            Cmd::Undo => self.undo(),
            Cmd::Redo => self.redo(),
            Cmd::Copy => return Action::Copy,
            Cmd::Save => return Action::Save(false),
            Cmd::Close => return Action::Close,
            Cmd::Gap => {}
        }
        Action::Nothing
    }

    // ----------------------------------------------------------------------------------- Mouse

    fn button_at(&self, p: POINT) -> Option<Cmd> {
        let toolbar = self
            .toolbar()
            .filter(|toolbar| contains(&toolbar.area, p))?;
        let mut items = toolbar.items();
        items
            .find(|(_, area)| contains(area, p))
            .map(|(item, _)| item.cmd)
    }

    fn is_on_toolbar(&self, p: POINT) -> bool {
        self.toolbar()
            .is_some_and(|toolbar| contains(&toolbar.area, p))
    }

    /// The sides of the selection that would be moved from here.
    fn grip_at(&self, p: POINT) -> Option<Grip> {
        let selection = self.selection.filter(|_| self.is_ready())?;
        let reach = scaled(self.home_scale, 8);
        if !contains(&grow(&selection, reach + 1), p) {
            return None;
        }
        let near = |a: i32, b: i32| (a - b).abs() <= reach;
        let grip = Grip {
            left: near(p.x, selection.left),
            top: near(p.y, selection.top),
            // In a small selection, both sides are near.
            right: near(p.x, selection.right) && !near(p.x, selection.left),
            bottom: near(p.y, selection.bottom) && !near(p.y, selection.top),
        };
        if grip != Grip::NONE {
            return Some(grip);
        }
        contains(&selection, p).then_some(Grip::ALL)
    }

    pub unsafe fn mouse_move(&mut self, p: POINT) {
        self.move_cursor(p);
        match self.drag {
            Drag::Select(start) => self.select(between(start, p)),
            Drag::Draw => {
                let Some(shape) = &mut self.live else { return };
                let last = shape.points[shape.points.len() - 1];
                if shape.tool != Tool::Pen {
                    self.stale.push(paint::bounds(self.image.dc, shape));
                    shape.points[1] = p;
                    self.stale.push(paint::bounds(self.image.dc, shape));
                } else if (last.x - p.x).abs() + (last.y - p.y).abs() >= 2 {
                    shape.points.push(p);
                    // A new point only changes the end of the curve.
                    let end = &shape.points[shape.points.len().saturating_sub(4)..];
                    let area = end.iter().fold(between(p, p), |area, p| RECT {
                        left: area.left.min(p.x),
                        top: area.top.min(p.y),
                        right: area.right.max(p.x),
                        bottom: area.bottom.max(p.y),
                    });
                    // It swings out a little, the more the further the points are apart.
                    let size = (area.right - area.left).max(area.bottom - area.top);
                    self.stale.push(grow(&area, shape.width + 4 + size / 10));
                }
            }
            Drag::Move(grip, start, mut area) => {
                let (mut x, mut y) = (p.x - start.x, p.y - start.y);
                if grip == Grip::ALL {
                    (x, y) = self.keep_in_image(&area, x, y);
                }
                area.left += x * grip.left as i32;
                area.right += x * grip.right as i32;
                area.top += y * grip.top as i32;
                area.bottom += y * grip.bottom as i32;
                self.select(area);
            }
            Drag::Nothing | Drag::Button(_) => {
                self.hot = self.button_at(p).filter(|&cmd| cmd != Cmd::Gap);
                self.hot_grip = self.grip_at(p).filter(|_| !self.is_on_toolbar(p));
                self.snap = self.windows.at(p).filter(|_| self.selection.is_none());
            }
        }
    }

    pub unsafe fn mouse_down(&mut self, p: POINT) {
        self.move_cursor(p);
        if self.is_on_toolbar(p) {
            self.hot = self.button_at(p).filter(|&cmd| cmd != Cmd::Gap);
            self.drag = Drag::Button(self.hot.unwrap_or(Cmd::Gap));
            return;
        }
        self.finish_text(true);

        if let (Some(selection), Some(grip)) = (self.selection, self.grip_at(p)) {
            let inside = contains(&selection, p);
            if grip != Grip::ALL || self.tool == Tool::Select {
                self.drag = Drag::Move(grip, p, selection);
                return;
            }
            if inside {
                let shape = self.new_shape(&[p]);
                match self.tool {
                    Tool::Text => {
                        self.add_shape(shape);
                        self.editing = true;
                        self.caret = true;
                        if !self.window.is_null() {
                            SetTimer(self.window, CARET_TIMER, 530, None);
                        }
                    }
                    Tool::Counter => self.add_shape(shape),
                    _ => {
                        let shape = Shape {
                            points: [p, p].to_vec(),
                            number: 0,
                            ..shape
                        };
                        self.stale.push(paint::bounds(self.image.dc, &shape));
                        self.live = Some(shape);
                        self.drag = Drag::Draw;
                    }
                }
                return;
            }
        }
        // Outside of the selection, a new one starts.
        self.deselect();
        self.drag = Drag::Select(p);
        self.select(between(p, p));
    }

    /// The mouse button was released, or something else took the mouse.
    unsafe fn mouse_up(&mut self, p: POINT) -> Action {
        match replace(&mut self.drag, Drag::Nothing) {
            Drag::Button(cmd) if self.button_at(p) == Some(cmd) => return self.apply(cmd),
            Drag::Draw => {
                let Some(shape) = self.live.take() else {
                    return Action::Nothing;
                };
                self.stale.push(paint::bounds(self.image.dc, &shape));
                let (a, b) = (shape.points[0], shape.points[shape.points.len() - 1]);
                let is_click = (a.x - b.x).abs() < 3 && (a.y - b.y).abs() < 3;
                if shape.tool == Tool::Pen || !is_click {
                    self.add_shape(shape);
                }
            }
            Drag::Select(_) => {
                let area = self.selection.unwrap_or(NO_AREA);
                if area.right - area.left < 4 || area.bottom - area.top < 4 {
                    // Only a click: take the window under the cursor.
                    self.selection = self.windows.at(p);
                }
                self.snap = None;
            }
            _ => {}
        }
        Action::Nothing
    }

    unsafe fn step_back(&mut self) -> Action {
        if self.live.is_some() {
            let shape = self.live.take();
            self.drag = Drag::Nothing;
            self.stale
                .extend(shape.map(|shape| paint::bounds(self.image.dc, &shape)));
        } else if self.editing {
            self.finish_text(false);
        } else if self.tool != Tool::Select {
            self.tool = Tool::Select;
        } else if self.selection.is_some() {
            self.drag = Drag::Nothing;
            self.deselect();
        } else {
            return Action::Close;
        }
        Action::Nothing
    }

    // -------------------------------------------------------------------------------- Keyboard

    /// AltGr is not `ctrl`: it is how some characters are typed.
    unsafe fn key(&mut self, key: u16, ctrl: bool, shift: bool) -> Action {
        const C: u16 = b'C' as u16;
        const M: u16 = b'M' as u16;
        if self.editing && !ctrl {
            self.redraw_edited();
            match key {
                VK_ESCAPE => self.finish_text(false),
                VK_RETURN if !shift => self.finish_text(true),
                VK_RETURN => self.type_character(b'\n' as u16),
                VK_BACK => self
                    .shapes
                    .last_mut()
                    .into_iter()
                    .for_each(|shape| shape.text.pop()),
                _ => {}
            }
            return Action::Nothing;
        }
        let step = if shift { 10 } else { 1 };
        match key {
            VK_ESCAPE => return self.step_back(),
            VK_RETURN => {
                return if self.is_ready() {
                    Action::Copy
                } else {
                    Action::Nothing
                };
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => {
                let x = step * ((key == VK_RIGHT) as i32 - (key == VK_LEFT) as i32);
                let y = step * ((key == VK_DOWN) as i32 - (key == VK_UP) as i32);
                let Some(mut area) = self.selection.filter(|_| self.is_ready()) else {
                    return Action::MoveCursor(x, y);
                };
                if ctrl {
                    area.right = (area.right + x).max(area.left + 1);
                    area.bottom = (area.bottom + y).max(area.top + 1);
                } else {
                    let (x, y) = self.keep_in_image(&area, x, y);
                    (area.left, area.right) = (area.left + x, area.right + x);
                    (area.top, area.bottom) = (area.top + y, area.bottom + y);
                }
                self.select(area);
            }
            C if ctrl => return Action::Copy,
            _ if ctrl => match key as u8 {
                b'S' => return Action::Save(shift),
                b'Z' if shift => self.redo(),
                b'Z' => self.undo(),
                b'Y' => self.redo(),
                b'A' if matches!(self.drag, Drag::Nothing) => self.selection = Some(self.monitor),
                _ => {}
            },
            C if self.selection.is_none() => return Action::CopyColor,
            M => self.magnifier = !self.magnifier,
            49..=54 => return self.apply(Cmd::Color(key as usize - 49)),
            _ => {
                const TOOLS: [(u8, Tool); 10] = [
                    (b'V', Tool::Select),
                    (b'P', Tool::Pen),
                    (b'L', Tool::Line),
                    (b'A', Tool::Arrow),
                    (b'R', Tool::Rect),
                    (b'E', Tool::Ellipse),
                    (b'H', Tool::Highlight),
                    (b'T', Tool::Text),
                    (b'N', Tool::Counter),
                    (b'B', Tool::Pixelate),
                ];
                if let Some(&(_, tool)) = TOOLS.iter().find(|tool| tool.0 as u16 == key) {
                    return self.apply(Cmd::Tool(tool));
                }
            }
        }
        Action::Nothing
    }

    unsafe fn type_character(&mut self, character: u16) {
        if self.editing {
            self.shapes
                .last_mut()
                .into_iter()
                .for_each(|shape| shape.text.push(character));
            self.redraw_edited();
        }
    }

    unsafe fn cursor_shape(&self) -> PCWSTR {
        let inside = self
            .selection
            .is_some_and(|selection| contains(&selection, self.cursor));
        match self.hot_grip {
            _ if self.hot.is_some() => IDC_HAND,
            Some(Grip::ALL) if self.tool != Tool::Select && inside => IDC_CROSS,
            Some(Grip::ALL) => IDC_SIZEALL,
            Some(
                Grip {
                    left: true,
                    top: true,
                    ..
                }
                | Grip {
                    right: true,
                    bottom: true,
                    ..
                },
            ) => IDC_SIZENWSE,
            Some(
                Grip {
                    left: true,
                    bottom: true,
                    ..
                }
                | Grip {
                    right: true,
                    top: true,
                    ..
                },
            ) => IDC_SIZENESW,
            Some(Grip {
                left: false,
                right: false,
                ..
            }) => IDC_SIZENS,
            Some(_) => IDC_SIZEWE,
            None => IDC_CROSS,
        }
    }
}

impl Grip {
    const NONE: Grip = Grip {
        left: false,
        top: false,
        right: false,
        bottom: false,
    };
    const ALL: Grip = Grip {
        left: true,
        top: true,
        right: true,
        bottom: true,
    };
}

// ------------------------------------------------------------------------------------- Results

unsafe fn beep() {
    if config().sound {
        MessageBeep(MB_OK);
    }
}

unsafe fn close() {
    if overlay().selection.is_some() {
        *LAST_SELECTION.get() = overlay().selection;
    }
    let window = overlay().window;
    if !window.is_null() {
        DestroyWindow(window);
    }
}

/// The selected part of the image, if there is one.
unsafe fn export() -> Option<Surface> {
    overlay().finish_text(true);
    let selection = overlay().selection?;
    paint::export(overlay(), &selection)
}

unsafe fn copy() {
    let Some(image) = export() else { return };
    let png = output::encode(&image);
    if Copied::new(&image, &png).put_on_clipboard(overlay().window) {
        beep();
        close();
    }
}

unsafe fn save(quick: bool) {
    overlay().finish_text(true);
    if overlay().selection.is_none() {
        return;
    }
    let window = overlay().window;
    let path = if quick || config().quick_save {
        config().save_path()
    } else {
        // Nothing should be in the way of the dialog.
        *HOLD.get() = true;
        ShowWindow(window, SW_HIDE);
        let path = output::ask_path(window, config());
        let Some(path) = path else {
            ShowWindow(window, SW_SHOW);
            bring_to_front(window);
            *HOLD.get() = false;
            return;
        };
        *HOLD.get() = false;
        path
    };
    let is_saved = export().is_some_and(|image| {
        let png = output::encode(&image);
        let is_saved = output::save(&path, &png);
        if is_saved && config().copy_on_save {
            Copied::new(&image, &png).put_on_clipboard(window);
        }
        is_saved
    });
    if is_saved {
        beep();
        toast(&text!("Saved"), &path, false);
    } else {
        toast(&text!("Could not save"), &path, true);
    }
    close();
}

unsafe fn act(action: Action) {
    match action {
        Action::Nothing => {}
        Action::Copy => copy(),
        Action::Save(quick) => save(quick),
        Action::CopyColor => {
            let color = hex(overlay().image.at(overlay().cursor));
            if output::copy_text(overlay().window, &color) {
                toast(&text!("Colour copied"), &color, false);
            }
            close();
        }
        Action::MoveCursor(x, y) => {
            let (cursor, screen) = (overlay().cursor, overlay().screen);
            SetCursorPos(cursor.x + screen.left + x, cursor.y + screen.top + y);
        }
        Action::Close => close(),
    }
}

// -------------------------------------------------------------------------------------- Window

/// The rectangles a region is made of, as far as they are inside of an area.
pub unsafe fn parts_of(region: HRGN, area: &RECT) -> Vec<RECT> {
    // The header is exactly as large as two rectangles.
    const HEADER: usize = size_of::<RGNDATAHEADER>() / size_of::<RECT>();
    let size = GetRegionData(region, 0, null_mut());
    let mut parts = alloc::vec![NO_AREA; size as usize / size_of::<RECT>() + 1];
    let to: *mut RGNDATA = parts.as_mut_ptr().cast();
    let count = if GetRegionData(region, size, to) != 0 {
        (*to).rdh.nCount as usize
    } else {
        0
    };
    parts.truncate(HEADER + count);
    parts.drain(..HEADER.min(parts.len()));
    parts.retain_mut(|part| {
        let visible = overlap(part, area);
        *part = visible.unwrap_or(NO_AREA);
        visible.is_some()
    });
    parts
}

unsafe fn paint_window(window: HWND) {
    // `rcPaint` is the smallest rectangle around everything, and with the lines through the
    // cursor that is the whole screen. So the exact region is asked for before.
    let region = CreateRectRgn(0, 0, 0, 0);
    GetUpdateRgn(window, region, 0);
    let mut info = zeroed();
    let dc = BeginPaint(window, &mut info);
    let overlay = overlay();
    let parts = parts_of(region, &overlay.image.area());
    if !parts.is_empty() {
        paint::frame(overlay, &parts, &mut |_, parts| {
            // Windows only lets through what is in the region, which is much faster than copying
            // each part on its own.
            let left = parts.iter().map(|part| part.left).min().unwrap_or(0);
            let right = parts.iter().map(|part| part.right).max().unwrap_or(0);
            let (top, bottom) = (parts[0].top, parts[parts.len() - 1].bottom);
            let (width, height) = (right - left, bottom - top);
            let from = overlay.strip.dc;
            BitBlt(dc, left, top, width, height, from, left, top, SRCCOPY);
        });
    }
    EndPaint(window, &info);
    DeleteObject(region);

    // A mouse can move a thousand times per second, and no display shows that many frames. While
    // this waits for the next one, Windows combines the moves. The pen needs all of them.
    let is_pen = overlay
        .live
        .as_ref()
        .is_some_and(|shape| shape.tool == Tool::Pen);
    if replace(&mut *MOVED.get(), false) && !is_pen {
        DwmFlush();
    }
}

unsafe extern "system" fn overlay_window(
    window: HWND,
    message: u32,
    wide: WPARAM,
    long: LPARAM,
) -> LRESULT {
    let point = || POINT {
        x: long as i16 as i32,
        y: (long >> 16) as i16 as i32,
    };
    let pressed = |key: u16| unsafe { GetKeyState(key as i32) } < 0;
    match message {
        WM_ERASEBKGND => return 1,
        WM_PAINT => paint_window(window),
        WM_SETCURSOR if long as u32 & 0xFFFF == HTCLIENT => {
            SetCursor(LoadCursorW(null_mut(), overlay().cursor_shape()));
            return 1;
        }
        WM_MOUSEMOVE => {
            overlay().mouse_move(point());
            overlay().redraw();
            *MOVED.get() = true;
        }
        WM_LBUTTONDBLCLK
            if overlay().tool == Tool::Select
                && overlay()
                    .selection
                    .is_some_and(|selection| contains(&selection, point()))
                && !overlay().is_on_toolbar(point()) =>
        {
            copy();
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            overlay().mouse_down(point());
            overlay().redraw();
            SetCapture(window);
        }
        WM_LBUTTONUP => {
            let action = overlay().mouse_up(point());
            overlay().redraw();
            ReleaseCapture();
            act(action);
        }
        WM_CAPTURECHANGED => {
            let this = overlay();
            if matches!(this.drag, Drag::Button(_)) {
                this.drag = Drag::Nothing;
            }
            this.mouse_up(this.cursor);
            this.redraw();
        }
        WM_RBUTTONDOWN => {
            let action = overlay().step_back();
            overlay().redraw();
            act(action);
        }
        WM_MOUSEWHEEL => {
            let step = if (wide >> 16) as i16 > 0 { 1 } else { -1 };
            let width = overlay().width + step;
            overlay().set_width(width);
            overlay().redraw();
        }
        WM_CHAR => {
            let character = wide as u16;
            if character >= 32 && character != 127 {
                overlay().type_character(character);
                overlay().redraw();
            }
        }
        WM_KEYDOWN => {
            let ctrl = pressed(VK_CONTROL) && !pressed(VK_MENU);
            let action = overlay().key(wide as u16, ctrl, pressed(VK_SHIFT));
            overlay().redraw();
            act(action);
        }
        WM_TIMER if wide == CARET_TIMER => {
            let overlay = overlay();
            overlay.caret = !overlay.caret;
            overlay.redraw_edited();
            overlay.redraw();
        }
        // Not while the save dialog is open: it belongs to this window and would go down with it.
        WM_TIMER if wide == LOST_TIMER && !*HOLD.get() => {
            KillTimer(window, LOST_TIMER);
            // It never came to the front, so `WM_ACTIVATEAPP` will never close it. One last
            // try, then it gets out of the way.
            if !bring_to_front(window) {
                close();
            }
        }
        WM_ACTIVATEAPP if wide == 0 => {
            if *HOLD.get() {
                // Windows can bounce the activation while the overlay is still opening. That is
                // not the user clicking somewhere else.
                trace(|| text!("close  IGNORED - activation bounced"));
            } else {
                trace(|| text!("close  overlay lost activation to another window"));
                close();
            }
        }
        WM_DESTROY => {
            KillTimer(window, CARET_TIMER);
            KillTimer(window, LOST_TIMER);
            // These stay for the next time.
            let old = overlay();
            let (tool, color, width, magnifier) = (old.tool, old.color, old.width, old.magnifier);
            *old = Overlay {
                tool,
                color,
                width,
                magnifier,
                ..Overlay::new()
            };
            paint::free_fonts();
            tray::rest_soon();
        }
        _ => return DefWindowProcW(window, message, wide, long),
    }
    0
}

/// The process that owns a pressed hotkey may normally come to the front. This also helps in the
/// remaining cases, but not always: a higher-integrity or exclusive full-screen window wins.
unsafe fn bring_to_front(window: HWND) -> bool {
    // Usually, showing the window was enough. Then nothing may be touched: detaching from the
    // other thread hands activation back, and with some programs it stays there.
    let front = GetForegroundWindow();
    if front == window {
        return true;
    }
    let (own, mut other) = (GetCurrentThreadId(), 0);
    if !front.is_null() {
        other = GetWindowThreadProcessId(front, null_mut());
    }
    let attached = other != 0 && other != own && AttachThreadInput(own, other, 1) != 0;
    for _ in 0..2 {
        ShowWindow(window, SW_SHOW);
        BringWindowToTop(window);
        SetForegroundWindow(window);
        SetActiveWindow(window);
        SetFocus(window);
        if GetForegroundWindow() == window {
            break;
        }
        // What the taskbar uses. It still works when nothing else does.
        SwitchToThisWindow(window, 1);
    }
    if attached {
        AttachThreadInput(own, other, 0);
    }
    GetForegroundWindow() == window
}

/// Whether there is an overlay that can be used, after getting rid of one that cannot.
///
/// Without the focus and without one of its dialogs in front, the keyboard does not reach it any
/// more. It must not swallow every hotkey from then on.
pub unsafe fn is_open() -> bool {
    let window = overlay().window;
    if !window.is_null() && !*HOLD.get() && GetForegroundWindow() != window {
        trace(|| text!("capt  the old overlay was stranded, closing it"));
        close();
    }
    !overlay().window.is_null()
}

pub unsafe fn set_magnifier(on: bool) {
    overlay().magnifier = on;
}

/// Closes the overlay when the program ends.
pub unsafe fn shut_down() {
    close();
}

/// Captures the screen and opens the overlay on it.
pub unsafe fn show(grab: Grab) {
    let front = GetForegroundWindow();
    let clock = Clock::start();
    if !overlay().capture() {
        toast(&text!("Argus"), &text!("Screen capture failed."), true);
        return;
    }
    let captured = clock.elapsed();

    let this = overlay();
    let mut cursor = zeroed();
    GetCursorPos(&mut cursor);
    let x = (cursor.x - this.screen.left).clamp(0, this.image.width - 1);
    let y = (cursor.y - this.screen.top).clamp(0, this.image.height - 1);
    this.move_cursor(POINT { x, y });
    match grab {
        Grab::Region => {}
        Grab::Screen => this.selection = Some(this.monitor),
        Grab::Window => this.selection = capture::window(&this.screen, front),
        Grab::Repeat => {
            if let Some(last) = *LAST_SELECTION.get() {
                this.select(last);
            }
        }
    }

    let (style, area) = (
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOPARENTNOTIFY,
        this.screen,
    );
    let window = crate::create_window(names::OVERLAY, Some(overlay_window), style, Some(area));
    if window.is_null() {
        *overlay() = Overlay::new();
        return;
    }
    overlay().window = window;
    let created = clock.elapsed();
    DeleteObject(overlay().refresh()); // The first frame draws everything anyway.

    *HOLD.get() = true;
    ShowWindow(window, SW_SHOW);
    let shown = clock.elapsed();
    let in_front = bring_to_front(window);
    if !in_front {
        SetTimer(window, LOST_TIMER, 1200, None);
    }
    let activated = clock.elapsed();
    UpdateWindow(window); // Draws the first frame right now.
    *HOLD.get() = false;

    trace(|| {
        let [captured, created, shown, activated, painted] =
            [captured, created, shown, activated, clock.elapsed()].map(crate::diagnose::ms);
        text!(
            "show  captured ~  window ~  shown ~  in front ~  VISIBLE after ~ ms  (~x~)~",
            captured,
            created,
            shown,
            activated,
            painted,
            number(area.right - area.left),
            number(area.bottom - area.top),
            if in_front {
                Text::EMPTY
            } else {
                text!("  *** NOT IN FRONT ***")
            }
        )
    });
}

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;
