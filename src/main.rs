//! Argus: a lightweight screenshot tool for Windows.
//!
//! ```text
//! argus.exe                    starts in the tray
//! argus.exe --region           captures now; also --window, --full and --repeat
//! argus.exe --quit             closes the running instance
//! argus.exe --bench            times every step of a capture
//! argus.exe --trace            logs the way from the hotkey to the first frame
//! ```

// There is no standard library and no C runtime, only system DLLs.
#![cfg_attr(not(test), no_std, no_main)]
// The tests do not start the program.
#![cfg_attr(test, allow(dead_code))]
#![windows_subsystem = "windows"]
// Nearly every line here calls into Windows. Marking each of them again would say nothing.
#![allow(unsafe_op_in_unsafe_fn)]

extern crate alloc;

#[macro_use]
mod text;

mod capture;
mod config;
mod diagnose;
mod keys;
mod output;
mod overlay;
mod paint;
mod png;
mod raster;
#[cfg(not(test))]
mod runtime;
#[cfg(test)]
mod tests;
mod threads;
mod tray;

use core::cell::UnsafeCell;
use core::mem::zeroed;
use core::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, RECT};
use windows_sys::Win32::System::Environment::GetCommandLineW;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize, Sleep,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, RegisterClassExW, WINDOW_EX_STYLE, WNDCLASSEXW, WNDPROC, WS_POPUP,
};
use windows_sys::core::PCWSTR;

use config::{Config, Grab};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What other processes know this one by.
#[cfg(not(debug_assertions))]
mod names {
    use windows_sys::{core::PCWSTR, w};

    /// Also the folder with the settings, and the entry that starts it with Windows.
    pub const APP: PCWSTR = w!("Argus");
    pub const MUTEX: PCWSTR = w!("Local\\Argus.SingleInstance.v1");
    pub const REQUEST: PCWSTR = w!("ArgusCaptureRequest.v1");
    pub const TRAY: PCWSTR = w!("ArgusTray");
    pub const OVERLAY: PCWSTR = w!("ArgusOverlay");
    pub const KEYS: PCWSTR = w!("ArgusKeys.v1");
    pub const TASK: PCWSTR = w!("Argus key helper");
}

/// A debug build runs next to an installed Argus and keeps its hands off of it.
#[cfg(debug_assertions)]
mod names {
    use windows_sys::{core::PCWSTR, w};

    pub const APP: PCWSTR = w!("ArgusDebug");
    pub const MUTEX: PCWSTR = w!("Local\\ArgusDebug.SingleInstance.v1");
    pub const REQUEST: PCWSTR = w!("ArgusDebugCaptureRequest.v1");
    pub const TRAY: PCWSTR = w!("ArgusDebugTray");
    pub const OVERLAY: PCWSTR = w!("ArgusDebugOverlay");
    pub const KEYS: PCWSTR = w!("ArgusDebugKeys.v1");
    pub const TASK: PCWSTR = w!("ArgusDebug key helper");
}

/// State of the one thread that has the windows.
struct Global<T>(UnsafeCell<T>);

unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    const fn new(value: T) -> Self {
        Global(UnsafeCell::new(value))
    }

    const fn get(&self) -> *mut T {
        self.0.get()
    }
}

static CONFIG: Global<Config> = Global::new(Config::new());

unsafe fn config() -> &'static mut Config {
    &mut *CONFIG.get()
}

/// Creates a window, hidden, and its class if there is none yet. Without an area, it is never
/// shown.
unsafe fn create_window(
    class: PCWSTR,
    procedure: WNDPROC,
    style: WINDOW_EX_STYLE,
    area: Option<RECT>,
) -> HWND {
    let instance = GetModuleHandleW(null());
    let mut info: WNDCLASSEXW = zeroed();
    info.cbSize = size_of::<WNDCLASSEXW>() as u32;
    info.style = CS_DBLCLKS;
    info.lpfnWndProc = procedure;
    info.hInstance = instance;
    info.lpszClassName = class;
    RegisterClassExW(&info);
    let RECT {
        left,
        top,
        right,
        bottom,
    } = area.unwrap_or(zeroed());
    let (width, height) = (right - left, bottom - top);
    let (none, title) = (null_mut(), names::APP);
    CreateWindowExW(
        style,
        class,
        title,
        WS_POPUP,
        left,
        top,
        width,
        height,
        none,
        none,
        instance,
        null(),
    )
}

/// Tells Windows that nothing here is needed for now. It all comes back by itself.
unsafe fn give_back_memory() {
    SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
}

/// Whether this option is on the command line. None of ours has a space or a quotation mark.
unsafe fn has(option: &str) -> bool {
    let line = text::from_ptr(GetCommandLineW());
    line.split(|&unit| unit == b' ' as u16)
        .any(|word| text::is(word, option))
}

unsafe fn requested() -> Option<Grab> {
    [
        ("--region", Grab::Region),
        ("--full", Grab::Screen),
        ("--window", Grab::Window),
        ("--repeat", Grab::Repeat),
    ]
    .into_iter()
    .find(|(option, _)| has(option))
    .map(|(_, grab)| grab)
}

unsafe fn run() -> u32 {
    // These are other processes than the one in the tray.
    if has("--keys") {
        return keys::serve();
    }
    if has("--install-keys") {
        return keys::install();
    }
    if has("--remove-keys") {
        return keys::remove();
    }
    *config() = Config::load();
    if has("--bench") {
        diagnose::bench();
        return 0;
    }

    let is_restart = has("--restart");
    // The instance that started this one needs a moment to end.
    let mut patience = if is_restart { 60 } else { 0 };
    loop {
        let mutex = CreateMutexW(null(), 1, names::MUTEX);
        if GetLastError() != ERROR_ALREADY_EXISTS {
            break;
        }
        CloseHandle(mutex);
        if patience == 0 {
            let grab = requested().unwrap_or(Grab::Region);
            tray::forward(if has("--quit") { None } else { Some(grab) });
            return 0;
        }
        patience -= 1;
        Sleep(50);
    }
    if has("--quit") {
        return 0;
    }

    if has("--trace") {
        diagnose::start_trace();
    }
    overlay::set_magnifier(config().magnifier);
    tray::run(requested(), is_restart)
}

#[cfg(test)]
fn main() {}
