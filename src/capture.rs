//! The frozen screen, and the windows and monitors on it.

use alloc::vec::Vec;
use core::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::raster::overlap;
use crate::text;

/// An image that both GDI and this program can draw on: 32 bits per pixel, top row first.
pub struct Surface {
    pub dc: HDC,
    bitmap: HBITMAP,
    pub pixels: *mut u32,
    pub width: i32,
    pub height: i32,
}

/// Threads only share one to work on different rows.
unsafe impl Sync for Surface {}

impl Surface {
    pub const NONE: Surface = Surface {
        dc: null_mut(),
        bitmap: null_mut(),
        pixels: null_mut(),
        width: 0,
        height: 0,
    };

    pub unsafe fn new(width: i32, height: i32) -> Option<Surface> {
        let mut info: BITMAPINFO = core::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // Top row first.
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..core::mem::zeroed()
        };
        let mut pixels = null_mut();
        let (none, colors) = (null_mut(), DIB_RGB_COLORS);
        let bitmap = CreateDIBSection(none, &info, colors, &mut pixels, null_mut(), 0);
        if bitmap.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(null_mut());
        SelectObject(dc, bitmap);
        Some(Surface {
            dc,
            bitmap,
            pixels: pixels.cast(),
            width,
            height,
        })
    }

    pub fn pixels(&self) -> &[u32] {
        if self.pixels.is_null() {
            return &[];
        }
        let count = self.width as usize * self.height as usize;
        unsafe { core::slice::from_raw_parts(self.pixels, count) }
    }

    pub fn at(&self, p: POINT) -> u32 {
        let inside = p.x >= 0 && p.y >= 0 && p.x < self.width && p.y < self.height;
        if !inside {
            return 0;
        }
        self.pixels()[p.y as usize * self.width as usize + p.x as usize] & 0xFF_FFFF
    }

    pub fn area(&self) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: self.width,
            bottom: self.height,
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if !self.dc.is_null() {
            unsafe {
                DeleteDC(self.dc);
                DeleteObject(self.bitmap);
            }
        }
    }
}

/// Everything on all monitors.
///
/// Nearly all of the time goes into waiting for the graphics card. Reading the screen with several
/// threads, or one monitor at a time, was not faster.
pub unsafe fn screen(area: &RECT) -> Option<Surface> {
    let surface = Surface::new(area.right - area.left, area.bottom - area.top)?;
    let screen = GetDC(null_mut());
    let (width, height) = (surface.width, surface.height);
    let good = BitBlt(
        surface.dc, 0, 0, width, height, screen, area.left, area.top, SRCCOPY,
    );
    ReleaseDC(null_mut(), screen);
    (good != 0).then_some(surface)
}

/// Where the monitors are, in the coordinates of Windows.
pub unsafe fn screen_area() -> RECT {
    let (left, top) = (
        GetSystemMetrics(SM_XVIRTUALSCREEN),
        GetSystemMetrics(SM_YVIRTUALSCREEN),
    );
    let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
    }
}

/// The monitor at a point, and how much larger than usual things are drawn on it.
pub unsafe fn monitor(screen: &RECT, p: POINT) -> (RECT, f32) {
    let p = POINT {
        x: p.x + screen.left,
        y: p.y + screen.top,
    };
    let monitor = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = core::mem::zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    let found = GetMonitorInfoW(monitor, &mut info) != 0;
    let area = if found { info.rcMonitor } else { *screen };
    let (mut dpi, mut same) = (96, 96);
    GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
    (to_capture(screen, &area).unwrap_or(area), dpi as f32 / 96.0)
}

/// The part of a rectangle that is in the capture, in its pixels.
fn to_capture(screen: &RECT, area: &RECT) -> Option<RECT> {
    let part = overlap(screen, area)?;
    Some(RECT {
        left: part.left - screen.left,
        top: part.top - screen.top,
        right: part.right - screen.left,
        bottom: part.bottom - screen.top,
    })
}

pub fn contains(area: &RECT, p: POINT) -> bool {
    p.x >= area.left && p.x < area.right && p.y >= area.top && p.y < area.bottom
}

fn at_least(area: &RECT, size: i32) -> bool {
    area.right - area.left >= size && area.bottom - area.top >= size
}

/// A window as the user sees it: `GetWindowRect` includes an invisible border.
pub unsafe fn window(screen: &RECT, window: HWND) -> Option<RECT> {
    let mut area: RECT = core::mem::zeroed();
    let to = (&raw mut area).cast();
    let size = size_of::<RECT>() as u32;
    if DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS as u32, to, size) < 0
        && GetWindowRect(window, &mut area) == 0
    {
        return None;
    }
    to_capture(screen, &area).filter(|area| at_least(area, 8))
}

/// The visible windows from front to back, each followed by its larger parts.
pub struct Windows {
    screen: RECT,
    areas: Vec<(RECT, bool)>,
    count: usize,
}

impl Windows {
    pub const NONE: Windows = Windows {
        screen: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        areas: Vec::new(),
        count: 0,
    };

    #[cfg(test)]
    pub fn of(areas: &[RECT]) -> Windows {
        let areas = areas.iter().map(|area| (*area, false)).collect();
        Windows {
            areas,
            ..Windows::NONE
        }
    }

    pub unsafe fn find(screen: &RECT) -> Windows {
        let mut windows = Windows {
            screen: *screen,
            ..Windows::NONE
        };
        EnumWindows(Some(add), (&raw mut windows) as LPARAM);
        windows
    }

    /// The smallest part of the front window at a point.
    pub fn at(&self, p: POINT) -> Option<RECT> {
        let front = self
            .areas
            .iter()
            .position(|(area, part)| !part && contains(area, p))?;
        let size = |area: &RECT| (area.right - area.left) * (area.bottom - area.top);
        let mut best = self.areas[front].0;
        for (area, _) in self.areas[front + 1..].iter().take_while(|(_, part)| *part) {
            if contains(area, p) && size(area) < size(&best) && size(area) > 4000 {
                best = *area;
            }
        }
        Some(best)
    }
}

unsafe extern "system" fn add(handle: HWND, windows: LPARAM) -> i32 {
    let windows = &mut *(windows as *mut Windows);
    if IsWindowVisible(handle) == 0 || IsIconic(handle) != 0 {
        return 1;
    }
    let mut cloaked = 0u32;
    let size = size_of::<u32>() as u32;
    DwmGetWindowAttribute(
        handle,
        DWMWA_CLOAKED as u32,
        (&raw mut cloaked).cast(),
        size,
    );
    let mut process = 0;
    GetWindowThreadProcessId(handle, &mut process);
    let style = GetWindowLongPtrW(handle, GWL_EXSTYLE) as u32;
    if cloaked != 0 || process == GetCurrentProcessId() || style & WS_EX_TRANSPARENT != 0 {
        return 1;
    }
    // The desktop itself.
    let mut class = [0; 64];
    let length = GetClassNameW(handle, class.as_mut_ptr(), 64) as usize;
    if text::is(&class[..length], "Progman") || text::is(&class[..length], "WorkerW") {
        return 1;
    }
    let Some(area) = window(&windows.screen, handle) else {
        return 1;
    };
    windows.areas.push((area, false));
    windows.count += 1;

    // One level of children is enough: more would find every button.
    let most = windows.areas.len() + 64;
    let mut child = GetWindow(handle, GW_CHILD);
    while !child.is_null() && windows.areas.len() < most {
        let mut area = core::mem::zeroed();
        if IsWindowVisible(child) != 0 && GetWindowRect(child, &mut area) != 0 {
            let area = to_capture(&windows.screen, &area).filter(|area| at_least(area, 48));
            windows.areas.extend(area.map(|area| (area, true)));
        }
        child = GetWindow(child, GW_HWNDNEXT);
    }
    (windows.count < 200) as i32
}
