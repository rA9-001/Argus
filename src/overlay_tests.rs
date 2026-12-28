use std::sync::{Mutex, MutexGuard, PoisonError};

use super::*;
use crate::tests::Random;

/// The fonts and the settings belong to one thread.
static TURN: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

const WIDTH: i32 = 700;
const HEIGHT: i32 = 500;

/// An overlay without a window, on a made-up screen with three windows.
unsafe fn overlay() -> Overlay {
    let mut this = Overlay::new();
    this.screen = RECT {
        left: 0,
        top: 0,
        right: WIDTH,
        bottom: HEIGHT,
    };
    this.image = Surface::new(WIDTH, HEIGHT).unwrap();
    this.back = Surface::new(WIDTH, HEIGHT).unwrap();
    let mut random = Random(99);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let (red, green) = ((x * 255 / WIDTH) as u32, (y * 255 / HEIGHT) as u32);
            let index = (y * WIDTH + x) as usize;
            *this.image.pixels.add(index) = red << 16 | green << 8 | random.below(256);
        }
    }
    this.windows = Windows::of(&[
        RECT {
            left: 50,
            top: 60,
            right: 300,
            bottom: 260,
        },
        RECT {
            left: 200,
            top: 150,
            right: 650,
            bottom: 480,
        },
        RECT {
            left: 0,
            top: 0,
            right: WIDTH,
            bottom: HEIGHT,
        },
    ]);
    this.move_cursor(p(350, 250));
    this
}

fn p(x: i32, y: i32) -> POINT {
    POINT { x, y }
}

fn sides(area: Option<RECT>) -> Option<(i32, i32, i32, i32)> {
    area.map(|area| (area.left, area.top, area.right, area.bottom))
}

unsafe fn drag(this: &mut Overlay, from: POINT, to: POINT) {
    this.mouse_move(from);
    this.mouse_down(from);
    this.mouse_move(to);
    this.mouse_up(to);
}

/// Presses a button on the toolbar.
unsafe fn press(this: &mut Overlay, cmd: Cmd) -> Action {
    let toolbar = this.toolbar().unwrap();
    let (_, area) = toolbar.items().find(|(item, _)| item.cmd == cmd).unwrap();
    let middle = p((area.left + area.right) / 2, (area.top + area.bottom) / 2);
    this.mouse_move(middle);
    this.mouse_down(middle);
    this.mouse_up(middle)
}

unsafe fn type_text(this: &mut Overlay, text: &str) {
    text.encode_utf16()
        .for_each(|unit| this.type_character(unit));
}

#[test]
fn a_drag_selects_and_a_click_takes_the_window() {
    let _turn = turn();
    unsafe {
        let mut this = overlay();
        drag(&mut this, p(400, 300), p(100, 120));
        assert_eq!(sides(this.selection), Some((100, 120, 400, 300)));
        assert!(this.is_ready());

        this.key(VK_ESCAPE, false, false);
        assert!(this.selection.is_none());
        this.mouse_move(p(210, 160));
        assert_eq!(sides(this.snap), Some((50, 60, 300, 260)));
        drag(&mut this, p(210, 160), p(211, 161));
        assert_eq!(sides(this.selection), Some((50, 60, 300, 260)));

        // Beyond the edge of the screen.
        this.key(VK_ESCAPE, false, false);
        drag(&mut this, p(600, 400), p(5000, -50));
        assert_eq!(sides(this.selection), Some((600, 0, WIDTH, 400)));
        assert!(this.key(VK_ESCAPE, false, false) == Action::Nothing);
        assert!(this.key(VK_ESCAPE, false, false) == Action::Close);
    }
}

#[test]
fn a_selection_can_be_moved_and_resized() {
    let _turn = turn();
    unsafe {
        let mut this = overlay();
        drag(&mut this, p(200, 100), p(400, 200));
        drag(&mut this, p(300, 150), p(310, 145));
        assert_eq!(sides(this.selection), Some((210, 95, 410, 195)));
        // By a corner, by a side, and across the other side.
        drag(&mut this, p(210, 95), p(200, 90));
        assert_eq!(sides(this.selection), Some((200, 90, 410, 195)));
        drag(&mut this, p(410, 150), p(300, 0));
        assert_eq!(sides(this.selection), Some((200, 90, 300, 195)));
        drag(&mut this, p(200, 150), p(350, 150));
        assert_eq!(sides(this.selection), Some((300, 90, 350, 195)));
        // It does not get smaller at the edge.
        drag(&mut this, p(325, 140), p(-900, 140));
        assert_eq!(sides(this.selection), Some((0, 90, 50, 195)));

        this.key(VK_RIGHT, false, true);
        this.key(VK_DOWN, false, false);
        assert_eq!(sides(this.selection), Some((10, 91, 60, 196)));
        this.key(VK_LEFT, true, true);
        this.key(VK_UP, true, false);
        assert_eq!(sides(this.selection), Some((10, 91, 50, 195)));
        (0..20).for_each(|_| _ = this.key(VK_LEFT, false, true));
        assert_eq!(sides(this.selection), Some((0, 91, 40, 195)));
    }
}

#[test]
fn shapes_are_drawn_undone_and_redone() {
    let _turn = turn();
    unsafe {
        let mut this = overlay();
        drag(&mut this, p(100, 50), p(600, 300));
        press(&mut this, Cmd::Tool(Tool::Rect));
        assert!(this.tool == Tool::Rect);
        drag(&mut this, p(200, 100), p(300, 200));
        drag(&mut this, p(200, 100), p(201, 100)); // Only a click.
        assert_eq!(this.shapes.len(), 1);
        press(&mut this, Cmd::Undo);
        assert!(this.shapes.is_empty() && this.undone.len() == 1);
        this.key(b'Y' as u16, true, false);
        assert_eq!(this.shapes.len(), 1);

        // Numbers go on where they stopped, also after an undo.
        this.key(b'N' as u16, false, false);
        for x in 0..3 {
            drag(&mut this, p(200 + x * 40, 150), p(200 + x * 40, 150));
        }
        this.key(b'Z' as u16, true, false);
        drag(&mut this, p(400, 150), p(400, 150));
        let numbers: Vec<i32> = this.shapes.iter().map(|shape| shape.number).collect();
        assert_eq!(numbers, [0, 1, 2, 3]);
        assert!(this.undone.is_empty());

        // A new selection starts over.
        this.key(b'V' as u16, false, false);
        drag(&mut this, p(20, 400), p(90, 450));
        assert!(this.shapes.is_empty());
    }
}

#[test]
fn text_can_be_typed() {
    let _turn = turn();
    unsafe {
        let mut this = overlay();
        drag(&mut this, p(100, 50), p(600, 300));
        this.key(b'T' as u16, false, false);
        drag(&mut this, p(200, 100), p(200, 100));
        assert!(this.edited().is_some());
        // Letters are text now, not tools, and colours can still be picked.
        this.key(b'R' as u16, false, false);
        type_text(&mut this, "r1");
        press(&mut this, Cmd::Color(2));
        this.key(VK_RETURN, false, true);
        type_text(&mut this, "x");
        this.key(VK_BACK, false, false);
        type_text(&mut this, "y");
        this.key(VK_RETURN, false, false);
        assert!(this.edited().is_none() && this.tool == Tool::Text);
        assert_eq!(
            std::string::String::from_utf16(&this.shapes[0].text).unwrap(),
            "r1\ny"
        );
        assert_eq!(this.shapes[0].color, COLORS[2]);

        // Nothing is left of an empty one, or of one that was given up.
        drag(&mut this, p(300, 100), p(300, 100));
        this.key(VK_RETURN, false, false);
        drag(&mut this, p(300, 100), p(300, 100));
        type_text(&mut this, "no");
        this.key(VK_ESCAPE, false, false);
        assert_eq!(this.shapes.len(), 1);
    }
}

#[test]
fn keys_and_buttons_finish() {
    let _turn = turn();
    unsafe {
        let mut this = overlay();
        assert!(this.key(b'C' as u16, false, false) == Action::CopyColor);
        assert!(this.key(VK_RETURN, false, false) == Action::Nothing);
        assert!(this.key(VK_LEFT, false, true) == Action::MoveCursor(-10, 0));
        drag(&mut this, p(100, 50), p(600, 300));
        assert!(this.key(b'C' as u16, false, false) == Action::Nothing);
        assert!(this.key(b'C' as u16, true, false) == Action::Copy);
        assert!(this.key(VK_RETURN, false, false) == Action::Copy);
        assert!(this.key(b'S' as u16, true, false) == Action::Save(false));
        assert!(this.key(b'S' as u16, true, true) == Action::Save(true));
        assert!(press(&mut this, Cmd::Copy) == Action::Copy);
        assert!(press(&mut this, Cmd::Save) == Action::Save(false));
        assert!(press(&mut this, Cmd::Close) == Action::Close);
        // With Ctrl, a letter is not a tool.
        this.key(b'R' as u16, true, false);
        assert!(this.tool == Tool::Select);
    }
}

#[test]
fn the_export_has_the_annotations_and_nothing_else() {
    let _turn = turn();
    unsafe {
        let mut this = overlay();
        drag(&mut this, p(100, 50), p(400, 300));
        let area = this.selection.unwrap();
        let plain = paint::export(&this, &area).unwrap();
        assert_eq!((plain.width, plain.height), (300, 250));
        for y in 0..plain.height {
            for x in 0..plain.width {
                assert_eq!(plain.at(p(x, y)), this.image.at(p(x + 100, y + 50)));
            }
        }
        assert!(plain.pixels().iter().all(|pixel| pixel >> 24 == 255));

        this.key(b'R' as u16, false, false);
        this.set_width(5);
        drag(&mut this, p(150, 100), p(350, 250));
        let marked = paint::export(&this, &area).unwrap();
        assert_eq!(marked.at(p(150, 50)), COLORS[0], "on the line");
        assert_eq!(
            marked.at(p(150, 100)),
            plain.at(p(150, 100)),
            "inside of it"
        );
        // Not outside of the image, even when asked for it.
        let outside = RECT {
            left: 650,
            top: 450,
            right: 900,
            bottom: 900,
        };
        let part = paint::export(&this, &outside).unwrap();
        assert_eq!((part.width, part.height), (50, 50));
    }
}

/// The heart of it: after each input, only what `refresh` tells is drawn again. That has to end
/// with the same pixels as drawing everything.
#[test]
fn drawing_only_the_changes_is_enough() {
    let _turn = turn();
    unsafe {
        let mut this = overlay();
        let mut reference = Surface::new(WIDTH, HEIGHT).unwrap();
        let everything = CreateRectRgn(0, 0, WIDTH, HEIGHT);
        let mut random = Random(20_26);
        let mut before = vec![0; (WIDTH * HEIGHT) as usize];
        let mut saved = 0u64;

        DeleteObject(this.refresh());
        paint::frame(&this, everything, vec![this.image.area()]);
        let mut pressed = false;
        const STEPS: u32 = 1500;
        for step in 0..STEPS {
            let near = p(
                this.cursor.x + random.below(41) as i32 - 20,
                this.cursor.y + random.below(41) as i32 - 20,
            );
            let far = p(
                random.below(WIDTH as u32) as i32,
                random.below(HEIGHT as u32) as i32,
            );
            let to = if random.below(4) == 0 { far } else { near };
            let to = p(to.x.clamp(0, WIDTH - 1), to.y.clamp(0, HEIGHT - 1));
            let what = random.below(20);
            match what {
                0..=7 => this.mouse_move(to),
                8..=11 if !pressed => {
                    this.mouse_down(to);
                    pressed = true;
                }
                8..=11 => {
                    this.mouse_up(to);
                    pressed = false;
                }
                12 if this.toolbar().is_some() && !pressed => {
                    let count = this.toolbar().unwrap().items().count() as u32;
                    let index = random.below(count) as usize;
                    let cmd = this.toolbar().unwrap().items().nth(index).unwrap().0.cmd;
                    press(&mut this, cmd);
                }
                13 => type_text(
                    &mut this,
                    ["a", "Wq", "\u{e4}\u{1F600}", "\n"][step as usize % 4],
                ),
                14 => {
                    this.caret = !this.caret;
                    this.redraw_edited();
                }
                15 => this.set_width(random.below(14) as i32),
                16 if random.below(3) == 0 => _ = this.step_back(),
                _ => {
                    const KEYS: &[u8] = b"VPLARETHNB123456MZZY%&'(\x08\x0D";
                    let key = KEYS[random.below(KEYS.len() as u32) as usize] as u16;
                    let ctrl = matches!(key as u8, b'Z' | b'Y') || random.below(8) == 0;
                    this.key(key, ctrl, random.below(3) == 0);
                }
            }

            let region = this.refresh();
            let visible = parts_of(region, &this.image.area());
            // Outside of the region, nothing may change, or it would not reach the window.
            before.copy_from_slice(this.back.pixels());
            for part in &visible {
                saved += ((part.right - part.left) * (part.bottom - part.top)) as u64;
            }
            paint::frame(&this, region, visible.clone());
            GdiFlush();
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let i = (y * WIDTH + x) as usize;
                    if (before[i] ^ this.back.pixels()[i]) & 0xFFFFFF != 0 {
                        let inside = visible.iter().any(|part| contains(part, p(x, y)));
                        assert!(inside, "step {step}: drew outside of its region at {x} {y}");
                    }
                }
            }

            core::mem::swap(&mut this.back, &mut reference);
            paint::frame(&this, everything, vec![this.image.area()]);
            GdiFlush();
            core::mem::swap(&mut this.back, &mut reference);
            let (a, b) = (this.back.pixels(), reference.pixels());
            let wrong = a.iter().zip(b).position(|(a, b)| (a ^ b) & 0xFFFFFF != 0);
            if let Some(at) = wrong {
                let (x, y) = (at as i32 % WIDTH, at as i32 / WIDTH);
                panic!("step {step} (input {what}): {x} {y} should have been drawn again");
            }
            DeleteObject(region);
        }
        DeleteObject(everything);
        let share = saved * 100 / (STEPS as i64 * (WIDTH * HEIGHT) as i64) as u64;
        assert!(share < 50, "drew {share} % of the screen on average");
    }
}
