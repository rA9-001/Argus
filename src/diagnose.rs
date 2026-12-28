//! `--trace` and `--bench`: where a missing keypress went, and how long things take.

use core::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Globalization::{CP_UTF8, WideCharToMultiByte};
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, GdiFlush};
use windows_sys::Win32::Storage::FileSystem::{CREATE_ALWAYS, GetTempPathW, OPEN_ALWAYS};
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SNAPSHOT;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::capture::Windows;
use crate::config::write;
use crate::output::{self, Copy};
use crate::overlay::{Overlay, parts_of};
use crate::text::{Text, digits, number, split_last};
use crate::{Global, VERSION, paint};

static TRACING: Global<bool> = Global::new(false);

/// Measures the time since it was started, in microseconds.
pub struct Clock(i64);

impl Clock {
    fn now() -> i64 {
        let (mut now, mut frequency) = (0, 0);
        unsafe {
            QueryPerformanceCounter(&mut now);
            QueryPerformanceFrequency(&mut frequency);
        }
        now * 1000 / (frequency / 1000).max(1)
    }

    pub fn start() -> Self {
        Clock(Clock::now())
    }

    pub fn elapsed(&self) -> i32 {
        (Clock::now() - self.0) as i32
    }
}

/// Microseconds as milliseconds.
pub fn ms(time: i32) -> Text {
    let hundredths = (time as u32 + 5) / 10;
    text!(
        "~.~",
        digits(hundredths / 100, 10, 1),
        digits(hundredths % 100, 10, 2)
    )
}

unsafe fn temp_file(name: &str) -> Text {
    let folder = Text::from_call(1024, &|to, size| GetTempPathW(size, to));
    text!("~~", folder, text!(name))
}

unsafe fn utf8(text: &Text) -> alloc::vec::Vec<u8> {
    let mut bytes = alloc::vec![0; text.len() * 3];
    let (from, length) = (text.z(), text.len() as i32);
    let (to, size) = (bytes.as_mut_ptr(), bytes.len() as i32);
    let length = WideCharToMultiByte(CP_UTF8, 0, from, length, to, size, null(), null_mut());
    bytes.truncate(length as usize);
    bytes
}

/// Writes to the error output of a debug build.
#[cfg(debug_assertions)]
pub unsafe fn complain(message: &Text) {
    use windows_sys::Win32::Storage::FileSystem::WriteFile;
    let (file, bytes, mut written) = (GetStdHandle(STD_ERROR_HANDLE), utf8(message), 0);
    let size = bytes.len() as u32;
    WriteFile(file, bytes.as_ptr(), size, &mut written, null_mut());
}

/// Adds a line to `%TEMP%\argus-trace.txt`, but only with `--trace`.
pub fn trace(line: impl FnOnce() -> Text) {
    unsafe {
        if *TRACING.get() {
            write(
                &temp_file("argus-trace.txt"),
                OPEN_ALWAYS,
                &utf8(&text!("~\r\n", line())),
            );
        }
    }
}

/// The program that has the focus, and the class of its window.
pub fn front_window() -> Text {
    unsafe {
        let window = GetForegroundWindow();
        let class = Text::from_call(64, &|to, size| {
            GetClassNameW(window, to, size as i32) as u32
        });
        let mut id = 0;
        GetWindowThreadProcessId(window, &mut id);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        let path = Text::from_call(1024, &|to, mut size| {
            let good = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, to, &mut size);
            if good != 0 { size } else { 0 }
        });
        CloseHandle(process);
        text!("foreground=~ [~]", split_last(&path, b'\\' as u16), class)
    }
}

/// Three things can swallow a hotkey: keyboard software or a driver before Windows sees it,
/// Windows itself, which does not hand one to a normal process while an elevated window has the
/// focus, and Argus. This sees the raw key, so the log tells which it was.
unsafe extern "system" fn on_key(code: i32, wide: WPARAM, long: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && (wide as u32 == WM_KEYDOWN || wide as u32 == WM_SYSKEYDOWN) {
        let key = &*(long as *const KBDLLHOOKSTRUCT);
        if key.vkCode == VK_SNAPSHOT as u32 {
            let origin = if key.flags & LLKHF_INJECTED != 0 {
                " (synthetic)"
            } else {
                ""
            };
            trace(|| {
                text!(
                    "key   VK_SNAPSHOT reached Windows~   ~",
                    text!(origin),
                    front_window()
                )
            });
        }
    }
    CallNextHookEx(null_mut(), code, wide, long)
}

pub unsafe fn start_trace() {
    *TRACING.get() = true;
    let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), null_mut(), 0);
    let state = if hook.is_null() {
        "KEY HOOK FAILED"
    } else {
        "key diagnostics on"
    };
    trace(|| text!("---- Argus ~ started, ~ ----", text!(VERSION), text!(state)));
}

/// `--bench`: times every step between the hotkey and the finished image. Neither the screen nor
/// the clipboard is touched.
pub unsafe fn bench() {
    let mut results = text!("\r\nArgus ~ benchmark\r\n\r\n", text!(VERSION));
    let mut measure = |name: &str, count: i32, work: &mut dyn FnMut()| {
        let (mut best, mut sum) = (i32::MAX, 0);
        for _ in 0..count {
            let clock = Clock::start();
            work();
            let time = clock.elapsed();
            best = best.min(time);
            sum += time;
        }
        let right = |time: i32| {
            let time = ms(time);
            text!("~~", &text!("       ")[time.len().min(7)..], time)
        };
        let space = &text!("                              ")[name.len().min(30)..];
        results = text!(
            "~  ~~best ~ ms    avg ~ ms\r\n",
            results,
            text!(name),
            space,
            right(best),
            right(sum / count)
        );
    };

    let mut overlay = Overlay::new();
    measure("capture the desktop", 15, &mut || _ = overlay.capture());
    let screen = overlay.screen;
    measure("find windows", 15, &mut || _ = Windows::find(&screen));

    let (width, height) = (overlay.image.width, overlay.image.height);
    let draw = |overlay: &mut Overlay| {
        let region = overlay.refresh();
        let parts = parts_of(region, &overlay.image.area());
        paint::frame(overlay, region, parts);
        GdiFlush();
        DeleteObject(region);
    };
    let all = [RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    }];
    let middle = POINT {
        x: width / 2,
        y: height / 2,
    };
    overlay.move_cursor(middle);
    draw(&mut overlay);
    measure("draw the first frame", 15, &mut || {
        let region = windows_sys::Win32::Graphics::Gdi::CreateRectRgnIndirect(&all[0]);
        paint::frame(&overlay, region, all.to_vec());
        GdiFlush();
        DeleteObject(region);
    });
    let mut step = 0;
    let mut wander = |overlay: &mut Overlay| {
        step += 1;
        let p = POINT {
            x: middle.x + step * 7 % 400,
            y: middle.y + step * 5 % 300,
        };
        overlay.mouse_move(p);
        draw(overlay);
    };
    measure("draw a mouse move", 60, &mut || wander(&mut overlay));
    overlay.mouse_down(POINT {
        x: middle.x - 200,
        y: middle.y - 200,
    });
    measure("draw a bigger selection", 60, &mut || wander(&mut overlay));

    let area = RECT {
        left: 0,
        top: 0,
        right: width.min(1920),
        bottom: height.min(1080),
    };
    let mut image = None;
    measure("cut out 1920x1080", 15, &mut || {
        image = paint::export(&overlay, &area)
    });
    if let Some(image) = image {
        let mut png = alloc::vec::Vec::new();
        measure("encode it as PNG", 15, &mut || png = output::encode(&image));
        measure("prepare it for the clipboard", 15, &mut || {
            _ = Copy::new(&image, &png)
        });
        results = text!(
            "~\r\n  The PNG has ~ KB.\r\n",
            results,
            number(png.len() as i32 / 1024)
        );
    }
    paint::free_fonts();

    write(
        &temp_file("argus-bench.txt"),
        CREATE_ALWAYS,
        &utf8(&results),
    );
    if AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
        let console = GetStdHandle(STD_OUTPUT_HANDLE);
        WriteConsoleW(
            console,
            results.z(),
            results.len() as u32,
            null_mut(),
            null(),
        );
        FreeConsole();
    }
}
