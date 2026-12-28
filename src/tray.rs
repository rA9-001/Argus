//! The tray icon with its menu, the hotkeys, and what starts with Windows.

use core::mem::zeroed;
use core::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::{CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, VK_SNAPSHOT,
};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::PCWSTR;
use windows_sys::w;

use crate::config::{self, Grab, parse_hotkey};
use crate::diagnose::{front_window, trace};
use crate::text::{Text, copy_to, from_ptr, number};
use crate::{Global, VERSION, keys, names, overlay};

const TRAY: u32 = WM_APP + 1;
/// Captures what `wParam` says, see `Grab`.
const CAPTURE: u32 = WM_APP + 2;
/// Asks another instance to quit instead of capturing.
const QUIT: usize = 0xFFFF;

/// Memory is given back when nothing was captured for a while. The next capture is then about 5 ms
/// slower, which would be a waste when taking several in a row.
const REST_TIMER: usize = 1;
const REST_AFTER: u32 = 30_000;

const FOLDER: usize = 105;
const SETTINGS: usize = 106;
const STARTUP: usize = 107;
const PRINT_SCREEN: usize = 108;
const ADMIN_KEYS: usize = 109;
const ABOUT: usize = 110;
const EXIT: usize = 111;

struct Tray {
    window: HWND,
    icon: HICON,
    /// Broadcast by Explorer when there is a new taskbar.
    taskbar_created: u32,
    /// Broadcast by a second instance of Argus.
    request: u32,
    /// The menu item that a click on the current message stands for.
    on_click: usize,
    /// The user just turned on the helper.
    wants_helper: bool,
}

static STATE: Global<Tray> = Global::new(Tray {
    window: null_mut(),
    icon: null_mut(),
    taskbar_created: 0,
    request: 0,
    on_click: FOLDER,
    wants_helper: false,
});

unsafe fn tray() -> &'static mut Tray {
    &mut *STATE.get()
}

// ----------------------------------------------------------------------------------- Registry

const KEYBOARD: PCWSTR = w!("Control Panel\\Keyboard");
const SNIPPING: PCWSTR = w!("PrintScreenKeyForSnippingEnabled");
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

/// Windows 11 gives PrintScreen to the Snipping Tool before it looks at any registered hotkey.
/// `RegisterHotKey` still succeeds, so the only way to know is to read the setting. It counts as
/// turned on when it is not there.
unsafe fn windows_owns_print_screen() -> bool {
    let (mut value, mut size) = (1u32, 4);
    let to = (&raw mut value).cast();
    let kind = RRF_RT_REG_DWORD;
    RegGetValueW(
        HKEY_CURRENT_USER,
        KEYBOARD,
        SNIPPING,
        kind,
        null_mut(),
        to,
        &mut size,
    ) != 0
        || value != 0
}

unsafe fn give_print_screen_to_windows(on: bool) {
    let value = on as u32;
    let data = (&raw const value).cast();
    RegSetKeyValueW(HKEY_CURRENT_USER, KEYBOARD, SNIPPING, REG_DWORD, data, 4);
}

/// The command that Windows runs at sign-in, or nothing.
unsafe fn startup_command() -> Text {
    Text::from_call(1024, &|to, size| {
        let mut bytes = size * 2;
        let kind = RRF_RT_REG_SZ;
        let to = to.cast();
        match RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            names::APP,
            kind,
            null_mut(),
            to,
            &mut bytes,
        ) {
            0 => (bytes / 2).saturating_sub(1),
            _ => 0,
        }
    })
}

unsafe fn set_startup_command(on: bool) {
    if on {
        let command = text!("\"~\"", config::exe_path());
        let bytes = (command.len() as u32 + 1) * 2;
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN,
            names::APP,
            REG_SZ,
            command.z().cast(),
            bytes,
        );
    } else {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, names::APP);
    }
}

/// Makes the entry agree with the settings: on the first run, and after the exe was moved.
unsafe fn sync_startup() {
    let on = crate::config().run_at_startup;
    let wanted = if on {
        text!("\"~\"", config::exe_path())
    } else {
        Text::EMPTY
    };
    if startup_command()[..] != wanted[..] {
        set_startup_command(on);
    }
}

// ------------------------------------------------------------------------------------ Hotkeys

fn uses_print_screen() -> bool {
    Grab::ALL.iter().any(|&grab| {
        let hotkey = unsafe { crate::config() }.hotkey(grab);
        parse_hotkey(hotkey).is_some_and(|(_, key)| key == VK_SNAPSHOT)
    })
}

/// A hotkey can have only one owner, so ours are released before the helper claims them. Returns
/// whether there is a helper, and the hotkeys that somebody else has.
unsafe fn register_hotkeys() -> (bool, Text) {
    let window = tray().window;
    Grab::ALL
        .iter()
        .for_each(|&grab| _ = UnregisterHotKey(window, grab as i32));
    let helper = keys::attach(window);
    trace(|| match helper {
        Some(_) => text!("keys  held by the elevated helper"),
        None => text!("keys  held by Argus itself"),
    });

    let mut problems = Text::EMPTY;
    for (grab, name) in Grab::ALL
        .into_iter()
        .zip(["region", "screen", "window", "repeat"])
    {
        let hotkey = crate::config().hotkey(grab);
        if hotkey.is_empty() {
            continue;
        }
        let good = parse_hotkey(hotkey).is_some_and(|(modifiers, key)| {
            let id = grab as i32;
            helper.is_some_and(|helper| keys::set(helper, id, modifiers, key))
                || RegisterHotKey(window, id, modifiers, key as u32) != 0
        });
        if !good {
            problems = text!("~\nCapture ~  (~)", problems, text!(name), hotkey);
        }
    }
    (helper.is_some(), problems)
}

/// Starts another instance that waits for this one to end.
unsafe fn restart() -> bool {
    let mut command = [0; 1100];
    copy_to(&text!("\"~\" --restart", config::exe_path()), &mut command);
    let mut start: STARTUPINFOW = zeroed();
    start.cb = size_of::<STARTUPINFOW>() as u32;
    let mut process: PROCESS_INFORMATION = zeroed();
    let (command, none) = (command.as_mut_ptr(), null());
    let good = CreateProcessW(
        null(),
        command,
        none,
        none,
        0,
        0,
        null(),
        null(),
        &start,
        &mut process,
    );
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
    good != 0
}

// ---------------------------------------------------------------------------------- Tray icon

unsafe fn notify(message: u32, fill: impl FnOnce(&mut NOTIFYICONDATAW)) {
    let mut data: NOTIFYICONDATAW = zeroed();
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = tray().window;
    data.uID = 1;
    fill(&mut data);
    Shell_NotifyIconW(message, &data);
}

unsafe fn add_icon() {
    notify(NIM_ADD, |data| {
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = TRAY;
        data.hIcon = tray().icon;
        let hotkey = crate::config().hotkey(Grab::Region);
        copy_to(
            &text!("~  \u{2022}  ~", from_ptr(names::APP), hotkey),
            &mut data.szTip,
        );
    });
}

/// Shows a message at the tray icon. A click on it opens the folder with the screenshots.
pub unsafe fn toast(title: &[u16], message: &[u16], is_error: bool) {
    if tray().window.is_null() {
        return;
    }
    tray().on_click = FOLDER;
    notify(NIM_MODIFY, |data| {
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = if is_error { NIIF_ERROR } else { NIIF_INFO };
        copy_to(title, &mut data.szInfoTitle);
        copy_to(message, &mut data.szInfo);
    });
}

unsafe fn show_menu() {
    let window = tray().window;
    let menu = CreatePopupMenu();
    let add = |id: usize, text: &Text, checked: bool| {
        let flags = if checked {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(menu, flags, id, text.z());
    };
    let line = || AppendMenuW(menu, MF_SEPARATOR, 0, null());

    for (grab, name) in [
        (Grab::Region, "Capture region"),
        (Grab::Window, "Capture window"),
        (Grab::Screen, "Capture screen"),
        (Grab::Repeat, "Repeat last region"),
    ] {
        add(
            grab as usize,
            &text!("~\t~", text!(name), crate::config().hotkey(grab)),
            false,
        );
    }
    line();
    add(FOLDER, &text!("Open screenshots folder"), false);
    add(SETTINGS, &text!("Edit settings\u{2026}"), false);
    add(
        STARTUP,
        &text!("Run at startup"),
        !startup_command().is_empty(),
    );
    if uses_print_screen() {
        let ours = !windows_owns_print_screen();
        add(
            PRINT_SCREEN,
            &text!("Give the PrintScreen key to Argus"),
            ours,
        );
    }
    if keys::is_possible() {
        add(
            ADMIN_KEYS,
            &text!("Work in administrator windows"),
            keys::is_installed(),
        );
    }
    line();
    add(ABOUT, &text!("Shortcuts\u{2026}"), false);
    add(EXIT, &text!("Exit Argus"), false);

    let mut cursor = zeroed();
    GetCursorPos(&mut cursor);
    // Without this, the menu would stay open after a click somewhere else.
    SetForegroundWindow(window);
    let flags = TPM_RIGHTBUTTON | TPM_BOTTOMALIGN;
    TrackPopupMenu(menu, flags, cursor.x, cursor.y, 0, window, null());
    PostMessageW(window, WM_NULL, 0, 0);
    DestroyMenu(menu);
}

unsafe fn show_shortcuts() {
    let hotkey = |grab| crate::config().hotkey(grab);
    let text = text!(
        "Argus ~\n\n\
        HOTKEYS\n\
        \x20 ~\tCapture a region\n\
        \x20 ~\tCapture the active window\n\
        \x20 ~\tCapture the current screen\n\
        \x20 ~\tRepeat the last region\n\n\
        WHILE CAPTURING\n\
        \x20 Drag\t\tSelect a region\n\
        \x20 Click\t\tGrab the window under the cursor\n\
        \x20 Ctrl+A\t\tSelect the whole screen\n\
        \x20 Arrows\t\tNudge (Shift = 10px, Ctrl = resize)\n\
        \x20 C\t\tCopy the colour under the cursor\n\
        \x20 M\t\tToggle the magnifier\n\n\
        TOOLS\n\
        \x20 V P L A R E H T N B\tSelect, Pen, Line, Arrow, Rect,\n\
        \x20 \t\tEllipse, Highlight, Text, Number, Blur\n\
        \x20 1 - 6\t\tColour     Wheel\tThickness\n\
        \x20 Ctrl+Z / Ctrl+Y\tUndo / Redo\n\n\
        FINISH\n\
        \x20 Enter\t\tCopy to clipboard\n\
        \x20 Ctrl+S\t\tSave as\u{2026}\n\
        \x20 Ctrl+Shift+S\tSave straight to the screenshots folder\n\
        \x20 Esc\t\tCancel\n\n\
        Settings: ~",
        text!(VERSION),
        hotkey(Grab::Region),
        hotkey(Grab::Window),
        hotkey(Grab::Screen),
        hotkey(Grab::Repeat),
        config::path()
    );
    let title = w!("Argus \u{2014} shortcuts");
    MessageBoxW(null_mut(), text.z(), title, MB_OK | MB_ICONINFORMATION);
}

/// Opens a folder, or a file with a program.
unsafe fn open(what: PCWSTR, file: PCWSTR) {
    CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
    ShellExecuteW(null_mut(), w!("open"), what, file, null(), SW_SHOWNORMAL);
}

unsafe fn on_command(id: usize) {
    let window = tray().window;
    match id {
        FOLDER => open(crate::config().save_folder().z(), null()),
        SETTINGS => {
            config::create();
            open(w!("notepad.exe"), text!("\"~\"", config::path()).z());
        }
        STARTUP => {
            let on = startup_command().is_empty();
            set_startup_command(on);
            crate::config().set_run_at_startup(on);
        }
        PRINT_SCREEN => {
            give_print_screen_to_windows(!windows_owns_print_screen());
            // Windows only decides again who owns the key when a new process claims it.
            // Registering it once more is not enough.
            if restart() {
                DestroyWindow(window);
            } else {
                let message = text!("Setting changed. Restart Argus to apply it.");
                toast(&text!("Argus"), &message, false);
            }
        }
        ADMIN_KEYS => tray().wants_helper = keys::toggle(window),
        ABOUT => show_shortcuts(),
        EXIT => _ = DestroyWindow(window),
        _ => _ = PostMessageW(window, CAPTURE, id, 0),
    }
}

unsafe extern "system" fn tray_window(
    window: HWND,
    message: u32,
    wide: WPARAM,
    long: LPARAM,
) -> LRESULT {
    match message {
        TRAY => match long as u32 & 0xFFFF {
            WM_LBUTTONUP => _ = PostMessageW(window, CAPTURE, Grab::Region as usize, 0),
            WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(),
            NIN_BALLOONUSERCLICK => on_command(core::mem::replace(&mut tray().on_click, FOLDER)),
            _ => {}
        },
        WM_HOTKEY => {
            trace(|| {
                text!(
                    "hkey  WM_HOTKEY id=~ delivered   ~",
                    number(wide as i32),
                    front_window()
                )
            });
            // Not from inside of this message, or the key could get through to the overlay.
            PostMessageW(window, CAPTURE, wide, 0);
        }
        CAPTURE => {
            trace(|| text!("capt  requested   ~", front_window()));
            if overlay::is_open() {
                trace(|| text!("capt  IGNORED - a capture is already on screen"));
            } else if let Some(grab) = Grab::from_id(wide) {
                KillTimer(window, REST_TIMER);
                overlay::show(grab);
            }
        }
        WM_TIMER => {
            KillTimer(window, REST_TIMER);
            crate::give_back_memory();
        }
        WM_COMMAND => on_command(wide & 0xFFFF),
        keys::READY => {
            let (has_helper, _) = register_hotkeys();
            if core::mem::take(&mut tray().wants_helper) && has_helper {
                let message = text!("The hotkeys now work in administrator windows too.");
                toast(&text!("Argus"), &message, false);
            }
        }
        keys::GONE => _ = register_hotkeys(),
        WM_DESTROY => {
            Grab::ALL
                .iter()
                .for_each(|&grab| _ = UnregisterHotKey(window, grab as i32));
            notify(NIM_DELETE, |_| {});
            overlay::shut_down();
            PostQuitMessage(0);
        }
        _ if message == tray().taskbar_created && message != 0 => add_icon(),
        _ if message == tray().request && message != 0 => {
            trace(|| text!("req   from a second instance"));
            if wide == QUIT {
                DestroyWindow(window);
            } else {
                PostMessageW(window, CAPTURE, wide + 1, 0);
            }
        }
        _ => return DefWindowProcW(window, message, wide, long),
    }
    0
}

/// Waits a while, then gives back the memory. Most of it is a copy of the whole screen, that
/// Windows keeps in every process that ever read it.
pub unsafe fn rest_soon() {
    SetTimer(tray().window, REST_TIMER, REST_AFTER, None);
}

/// Asks the instance that is already running to capture, or to quit. Argus 1.x, which counted
/// from zero, understands this too.
pub unsafe fn forward(grab: Option<Grab>) {
    let request = grab.map_or(QUIT, |grab| grab as usize - 1);
    PostMessageW(
        HWND_BROADCAST,
        RegisterWindowMessageW(names::REQUEST),
        request,
        0,
    );
}

/// Runs until the user quits. With `first`, it captures right away.
pub unsafe fn run(first: Option<Grab>, is_restart: bool) -> u32 {
    sync_startup();
    // Not a message-only window: those do not get broadcasts.
    let window = crate::create_window(names::TRAY, Some(tray_window), WS_EX_TOOLWINDOW, None);
    if window.is_null() {
        return 1;
    }
    let (width, height) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
    let icon = LoadImageW(
        GetModuleHandleW(null()),
        1 as PCWSTR,
        IMAGE_ICON,
        width,
        height,
        0,
    );
    *tray() = Tray {
        window,
        icon,
        taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        request: RegisterWindowMessageW(names::REQUEST),
        on_click: FOLDER,
        wants_helper: false,
    };
    add_icon();
    let (has_helper, problems) = register_hotkeys();
    if !has_helper && keys::is_installed() {
        keys::start();
    }

    let app = text!("Argus");
    if !problems.is_empty() {
        let message = text!(
            "Another app already owns:~\n\nRight-click the tray icon \u{2192} Edit settings to \
             pick another.",
            problems
        );
        toast(&text!("Hotkey unavailable"), &message, true);
    } else if uses_print_screen() && windows_owns_print_screen() && !is_restart {
        let message = text!(
            "That key opens the Snipping Tool. Click here to give it to Argus, or use the tray \
             menu."
        );
        toast(&text!("Windows is using PrintScreen"), &message, false);
        tray().on_click = PRINT_SCREEN;
    } else if is_restart {
        // Windows only takes its key back when the user signs in.
        toast(
            &app,
            &if windows_owns_print_screen() {
                text!("PrintScreen released. Windows takes it back after you next sign in.")
            } else {
                text!("PrintScreen now opens Argus.")
            },
            false,
        );
    } else if crate::config().first_run && crate::config().run_at_startup {
        let message = text!(
            "Running in the tray, and set to start with Windows.\n\
             Right-click the icon to turn that off."
        );
        toast(&app, &message, false);
    }
    if let Some(grab) = first {
        PostMessageW(window, CAPTURE, grab as usize, 0);
    }

    rest_soon();
    let mut message = zeroed();
    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    0
}
