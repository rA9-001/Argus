use std::string::String;
use std::vec::Vec;

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Storage::FileSystem::{CREATE_ALWAYS, CREATE_NEW, OPEN_ALWAYS};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

use crate::config::{Config, Grab, parse_hotkey};
use crate::keys::is_allowed;
use crate::raster::{Canvas, Shape, at, blend, dim};
use crate::text::{Text, copy_to, digits, hex, number, split_last};
use crate::{config, png, text, threads};

fn string(text: &[u16]) -> String {
    String::from_utf16(text).unwrap()
}

/// Always the same numbers, that only look random.
pub struct Random(pub u32);

impl Random {
    pub fn below(&mut self, limit: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % limit
    }
}

// --------------------------------------------------------------------------------------- Text

#[test]
fn templates_take_their_parts() {
    assert_eq!(string(&text!("a~c~", text!("b"), text!("d"))), "abcd");
    assert_eq!(string(&text!("~\u{2026}", number(-12))), "-12\u{2026}");
    assert_eq!(string(&Text::EMPTY), "");
}

#[test]
fn numbers_are_written_out() {
    assert_eq!(string(&number(0)), "0");
    assert_eq!(string(&number(1080)), "1080");
    assert_eq!(string(&digits(7, 10, 2)), "07");
    assert_eq!(string(&hex(0x0A4C8DFF)), "#4C8DFF");
    assert_eq!(string(&hex(0x12)), "#000012");
    assert_eq!(string(&crate::diagnose::ms(12_345)), "12.35");
    assert_eq!(string(&crate::diagnose::ms(40)), "0.04");
}

#[test]
fn characters_are_added_and_removed_whole() {
    let mut text = Text::EMPTY;
    text.pop();
    for unit in "a\u{1F600}".encode_utf16() {
        text.push(unit);
    }
    assert_eq!(string(&text), "a\u{1F600}");
    text.pop();
    assert_eq!(string(&text), "a");
    text.pop();
    assert!(text.is_empty());
    assert_eq!(unsafe { *text.z() }, 0);
}

#[test]
fn texts_are_cut_to_fit() {
    let mut small = [1; 4];
    copy_to(&text!("abcdef"), &mut small);
    assert_eq!(string(&small), "abc\0");
    copy_to(&text!("x"), &mut small);
    assert_eq!(string(&small[..2]), "x\0");
    assert_eq!(string(split_last(&text!("C:\\a\\b.exe"), 92)), "b.exe");
    assert_eq!(string(split_last(&text!("b.exe"), 92)), "b.exe");
    assert!(text::is(&text!("PrtSc"), "prtsc") && !text::is(&text!("PrtS"), "prtsc"));
}

// ----------------------------------------------------------------------------------- Settings

#[test]
fn hotkeys_are_understood() {
    let parse = |hotkey: &str| {
        let hotkey: Vec<u16> = hotkey.encode_utf16().collect();
        parse_hotkey(&hotkey).map(|(modifiers, key)| (modifiers & !MOD_NOREPEAT, key))
    };
    assert_eq!(parse("PrintScreen"), Some((0, VK_SNAPSHOT)));
    assert_eq!(
        parse(" ctrl + SHIFT+ 4 "),
        Some((MOD_CONTROL | MOD_SHIFT, 52))
    );
    assert_eq!(parse("Alt-F1"), Some((MOD_ALT, VK_F1)));
    assert_eq!(parse("Win+s"), Some((MOD_WIN, 83)));
    assert_eq!(parse("F24"), Some((0, VK_F24)));
    assert_eq!(parse("Ctrl+Comma"), Some((MOD_CONTROL, VK_OEM_COMMA)));
    for bad in [
        "",
        "Ctrl",
        "Ctrl+",
        "F0",
        "F25",
        "F999",
        "Nope",
        "Ctrl+Nope",
        "\u{e4}",
    ] {
        assert_eq!(parse(bad), None, "{bad}");
    }
}

#[test]
fn the_written_settings_are_the_built_in_ones() {
    // A debug build has its own folder.
    let path = unsafe { config::path() };
    assert!(string(&path).ends_with("\\ArgusDebug\\argus.ini"));
    std::fs::remove_file(string(&path)).ok();
    let loaded = unsafe { Config::load() };
    assert!(loaded.first_run);
    let again = unsafe { Config::load() };
    assert!(!again.first_run);

    let usual = Config::new();
    let values = |c: &Config| (c.copy_on_save, c.quick_save, c.sound, c.magnifier);
    assert_eq!(values(&loaded), values(&usual));
    assert_eq!((loaded.dim, loaded.accent), (usual.dim, usual.accent));
    assert_eq!(loaded.run_at_startup, usual.run_at_startup);
    for grab in Grab::ALL {
        assert!(parse_hotkey(loaded.hotkey(grab)).is_some());
    }

    // Turning one setting off leaves the others and the comments alone.
    let mut text = std::fs::read_to_string(string(&path)).unwrap();
    text = text.replace("dim=110", "dim=42");
    std::fs::write(string(&path), &text).unwrap();
    unsafe { Config::load().set_run_at_startup(false) };
    let changed = unsafe { Config::load() };
    assert!(!changed.run_at_startup && changed.dim == 42);
    let expected = text.replace("runAtStartup=1", "runAtStartup=0");
    assert_eq!(std::fs::read_to_string(string(&path)).unwrap(), expected);
    std::fs::remove_file(string(&path)).unwrap();
}

#[test]
fn files_are_written_and_continued() {
    let path = std::env::temp_dir().join("argus-test-write.txt");
    std::fs::remove_file(&path).ok();
    let text = text!(
        "~",
        path.to_str().unwrap().encode_utf16().collect::<Vec<u16>>()
    );
    let write = |how, data: &str| unsafe { config::write(&text, how, data.as_bytes()) };
    assert!(write(CREATE_NEW, "one") && !write(CREATE_NEW, "two"));
    assert!(write(OPEN_ALWAYS, " more"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one more");
    assert!(write(CREATE_ALWAYS, "two"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn the_helper_refuses_ordinary_typing() {
    assert!(is_allowed(0, VK_SNAPSHOT) && is_allowed(MOD_SHIFT, VK_F5));
    assert!(is_allowed(MOD_CONTROL, 65) && is_allowed(MOD_WIN | MOD_SHIFT, 83));
    assert!(!is_allowed(0, 65) && !is_allowed(MOD_SHIFT, 65));
    assert!(!is_allowed(0, VK_RETURN) && !is_allowed(MOD_NOREPEAT, 48));
}

// ------------------------------------------------------------------------------------ Threads

#[test]
fn every_part_is_done_once() {
    for parts in [0, 1, 2, 7, 500] {
        let slots = threads::Slots::new(parts);
        threads::parallel(parts, &|part| slots.set(part, part * 3));
        let results: Vec<usize> = slots.into_iter().collect();
        assert_eq!(results, (0..parts).map(|part| part * 3).collect::<Vec<_>>());
    }
}

// ---------------------------------------------------------------------------------------- PNG

fn crc(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ byte as u32, |crc, _| {
            crc >> 1 ^ if crc & 1 != 0 { 0xEDB8_8320 } else { 0 }
        })
    })
}

/// Reads a PNG file the way the specification says. Returns width, height and pixels.
fn decode(file: &[u8]) -> (usize, usize, Vec<u32>) {
    let number = |bytes: &[u8]| u32::from_be_bytes(bytes[..4].try_into().unwrap());
    let mut rest = file.strip_prefix(b"\x89PNG\r\n\x1A\n").unwrap();
    let (mut head, mut packed, mut names) = (Vec::new(), Vec::new(), Vec::new());
    while !rest.is_empty() {
        let length = number(rest) as usize;
        let (name, data) = (&rest[4..8], &rest[8..8 + length]);
        assert_eq!(number(&rest[8 + length..]), crc(&rest[4..8 + length]));
        match name {
            b"IHDR" => head = data.to_vec(),
            b"IDAT" => packed.extend_from_slice(data),
            _ => {}
        }
        names.push(name.to_vec());
        rest = &rest[12 + length..];
    }
    assert!(names[0] == b"IHDR" && names.last().unwrap() == b"IEND");
    assert_eq!(head[8..], [8, 2, 0, 0, 0]);
    let (width, height) = (number(&head) as usize, number(&head[4..]) as usize);

    // This also compares the checksum.
    let data = miniz_oxide::inflate::decompress_to_vec_zlib(&packed).unwrap();
    assert_eq!(data.len(), (width * 3 + 1) * height);
    let mut pixels = Vec::with_capacity(width * height);
    let mut above = vec![0; width * 3 + 3];
    for row in data.chunks_exact(width * 3 + 1) {
        let mut current = vec![0u8; width * 3 + 3];
        for (i, value) in (3..).zip(&row[1..]) {
            let [a, b, c] = [current[i - 3], above[i], above[i - 3]].map(i32::from);
            let near = |x: i32| (a + b - c - x).abs();
            let guess = match row[0] {
                0 => 0,
                1 => a,
                2 => b,
                3 => (a + b) / 2,
                4 if near(a) <= near(b) && near(a) <= near(c) => a,
                4 if near(b) <= near(c) => b,
                4 => c,
                filter => panic!("filter {filter}"),
            };
            current[i] = value.wrapping_add(guess as u8);
        }
        let rgb = current[3..].as_chunks::<3>().0.iter();
        pixels.extend(rgb.map(|&[r, g, b]| u32::from_be_bytes([0, r, g, b])));
        above = current;
    }
    (width, height, pixels)
}

fn check_png(name: &str, pixels: &[u32], width: usize) -> usize {
    let file = png::encode(pixels, width);
    let decoded = decode(&file);
    assert_eq!((decoded.0, decoded.1), (width, pixels.len() / width));
    let same = pixels.iter().map(|pixel| pixel & 0xFF_FFFF).eq(decoded.2);
    assert!(same, "{name}: other pixels came out");
    file.len()
}

#[test]
fn png_files_have_the_same_pixels() {
    let mut random = Random(1);
    for (width, height) in [
        (1, 1),
        (1, 300),
        (300, 1),
        (2, 2),
        (17, 5),
        (640, 480),
        (2000, 700),
    ] {
        let count = width * height;
        let name = |what: &str| format!("{what} {width}x{height}");
        let noise: Vec<u32> = (0..count).map(|_| random.below(u32::MAX)).collect();
        let size = check_png(&name("noise"), &noise, width);
        assert!(
            size < count * 3 * 101 / 100 + height * 2 + 1000,
            "noise must not grow much"
        );
        check_png(&name("black"), &vec![0; count], width);
        check_png(&name("white"), &vec![u32::MAX; count], width);
        let slope = |i: usize| (i % width * 255 / width * 0x10001 + i / width % 256 * 256) as u32;
        check_png(
            &name("slope"),
            &(0..count).map(slope).collect::<Vec<_>>(),
            width,
        );
        // Text-like: few colours, many repetitions at all distances.
        let mut line = Vec::new();
        while line.len() < count {
            let color = [0xFFFFFF, 0x202020, 0x4C8DFF, 0x808080][random.below(4) as usize];
            let run = [1, 2, 3, 40, 700][random.below(5) as usize];
            line.extend((0..run).map(|_| color));
        }
        line.truncate(count);
        check_png(&name("runs"), &line, width);
    }
}

#[test]
fn png_files_are_small() {
    assert!(check_png("black", &vec![0; 1920 * 1080], 1920) < 16 * 1024);
}

// ----------------------------------------------------------------------------------- Drawing

fn draw_on(pixels: &mut [u32], width: i32, clips: &[RECT], work: impl FnOnce(&Canvas)) {
    work(&Canvas {
        pixels: pixels.as_mut_ptr(),
        width,
        origin: POINT { x: 0, y: 0 },
        clips: clips.to_vec(),
    });
}

const ALL: RECT = RECT {
    left: 0,
    top: 0,
    right: 100,
    bottom: 100,
};

/// How many pixels are white, counting parts of them.
fn area_of(shape: &Shape, stroke: Option<f32>) -> f32 {
    let mut pixels = vec![0; 100 * 100];
    draw_on(&mut pixels, 100, &[ALL], |canvas| {
        canvas.draw(shape, stroke, 0xFFFFFF, 255)
    });
    pixels
        .iter()
        .map(|pixel| (pixel & 0xFF) as f32 / 255.0)
        .sum()
}

#[test]
fn shapes_have_the_right_area() {
    let close = |a: f32, b: f32| assert!((a - b).abs() < b * 0.02 + 1.0, "{a} instead of {b}");
    let pi = core::f32::consts::PI;
    let (middle, size) = (at(50.0, 50.0), at(40.0, 20.0));
    close(area_of(&Shape::Box(middle, size, 0.0), None), 80.0 * 40.0);
    close(
        area_of(&Shape::Box(middle, size, 10.0), None),
        3200.0 - (4.0 - pi) * 100.0,
    );
    close(area_of(&Shape::Ellipse(middle, size), None), pi * 800.0);
    close(
        area_of(&Shape::Ellipse(middle, at(30.0, 30.0)), Some(2.0)),
        2.0 * pi * 30.0 * 4.0,
    );
    close(
        area_of(&Shape::Ellipse(middle, size), Some(2.0)),
        193.8 * 4.0,
    );
    let line = Shape::Line(at(20.0, 50.0), at(80.0, 50.0));
    close(area_of(&line, Some(3.0)), 60.0 * 6.0 + pi * 9.0);
    let triangle = [at(10.0, 10.0), at(90.0, 10.0), at(10.0, 90.0)];
    close(area_of(&Shape::Polygon(&triangle), None), 3200.0);
    // A dot, and nothing at all.
    close(area_of(&Shape::Line(middle, middle), Some(5.0)), pi * 25.0);
    close(area_of(&Shape::Ellipse(at(500.0, 0.0), size), None), 0.0);
}

#[test]
fn drawing_in_parts_is_the_same_as_at_once() {
    let mut random = Random(7);
    let points = [
        at(5.0, 5.5),
        at(60.2, 90.0),
        at(95.0, 12.0),
        at(50.0, 50.0),
        at(3.0, 70.0),
    ];
    let draw = |canvas: &Canvas| {
        canvas.fill(
            RECT {
                left: 10,
                top: 10,
                right: 60,
                bottom: 40,
            },
            0x336699,
            200,
        );
        canvas.draw(
            &Shape::Ellipse(at(50.0, 50.0), at(45.0, 25.0)),
            Some(3.0),
            0xFF0000,
            255,
        );
        canvas.draw(
            &Shape::Box(at(50.0, 50.0), at(30.0, 44.0), 9.0),
            None,
            0x00FF00,
            90,
        );
        canvas.draw(&Shape::Polygon(&points), None, 0x0000FF, 128);
        canvas.path(&points, 4.0, 0xFFFFFF, 160);
    };
    let mut whole = vec![0x102030; 100 * 100];
    draw_on(&mut whole, 100, &[ALL], draw);
    for _ in 0..50 {
        // Cut into four, somewhere.
        let (x, y) = (random.below(99) as i32 + 1, random.below(99) as i32 + 1);
        let clips = [
            RECT {
                right: x,
                bottom: y,
                ..ALL
            },
            RECT {
                left: x,
                bottom: y,
                ..ALL
            },
            RECT {
                right: x,
                top: y,
                ..ALL
            },
            RECT {
                left: x,
                top: y,
                ..ALL
            },
        ];
        let mut parts = vec![0x102030; 100 * 100];
        draw_on(&mut parts, 100, &clips, draw);
        assert!(whole == parts, "cut at {x} {y}");
    }
}

#[test]
fn colours_are_mixed_exactly() {
    assert_eq!(blend(0x123456, 0xABCDEF, 0), 0x123456);
    assert_eq!(blend(0x123456, 0xABCDEF, 255), 0xABCDEF);
    let from: Vec<u32> = (0..256)
        .map(|i| i | (255 - i) << 8 | (i ^ 0x55) << 16)
        .collect();
    for alpha in 0..=255 {
        let mut pixels = from.clone();
        let area = RECT {
            left: 0,
            top: 0,
            right: 255,
            bottom: 1,
        };
        draw_on(&mut pixels, 256, &[area], |canvas| {
            canvas.fill(area, 0xABCDEF, alpha)
        });
        for (pixel, &from) in pixels[..255].iter().zip(&from) {
            assert_eq!(*pixel, blend(from, 0xABCDEF, alpha), "{from} at {alpha}");
        }
        assert_eq!(pixels[255], from[255]);
    }
    let mut to = vec![0; from.len()];
    for alpha in 0..=240 {
        // Not a multiple of four, so that the rest is covered too.
        dim(&mut to[..255], &from[..255], 0x08090E, alpha);
        for (to, from) in to[..255].iter().zip(&from) {
            let mix = |shift: u32| {
                let (from, color) = (from >> shift & 255, 0x08090E >> shift & 255);
                (from * (255 - alpha) + color * alpha + 127) / 255
            };
            let expected = mix(16) << 16 | mix(8) << 8 | mix(0);
            assert_eq!(to & 0xFFFFFF, expected, "{from} at {alpha}");
        }
    }
}
