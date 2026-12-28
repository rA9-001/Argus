//! Folders, `argus.ini` and the way hotkeys are written in it.

use core::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, MAX_PATH};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::WindowsProgramming::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::core::PCWSTR;
use windows_sys::w;

use crate::names;
use crate::text::{self, Text, digits, from_ptr, number};

/// What to capture. The numbers are also the ids of the hotkeys and of the menu items.
#[derive(Clone, Copy, PartialEq)]
pub enum Grab {
    Region = 1,
    Screen,
    Window,
    Repeat,
}

impl Grab {
    pub const ALL: [Grab; 4] = [Grab::Region, Grab::Screen, Grab::Window, Grab::Repeat];

    pub fn from_id(id: usize) -> Option<Grab> {
        Grab::ALL.into_iter().find(|&grab| grab as usize == id)
    }
}

pub struct Config {
    /// In the order of `Grab::ALL`.
    hotkeys: [Text; 4],
    save_dir: Text,
    pub copy_on_save: bool,
    pub quick_save: bool,
    pub sound: bool,
    pub magnifier: bool,
    pub run_at_startup: bool,
    /// How dark it gets around the selection, from 0 to 240.
    pub dim: u32,
    pub accent: u32,
    pub first_run: bool,
}

/// Written on the first run, so that all options can be found.
const DEFAULT: &str = "\
; Argus settings.  Restart Argus after editing this file.\r
;\r
; Hotkeys are written as  Ctrl / Alt / Shift / Win  plus one key, e.g.\r
;   PrintScreen | Ctrl+Shift+4 | Alt+F1 | Win+S\r
; Key names: PrintScreen, F1-F24, A-Z, 0-9, Insert, Delete, Home, End,\r
;   PageUp, PageDown, Space, Tab, Esc, Enter, Left, Right, Up, Down.\r
; Leave a value empty to disable that hotkey.\r
\r
[hotkeys]\r
region=PrintScreen\r
window=Ctrl+PrintScreen\r
full=Shift+PrintScreen\r
repeat=Ctrl+Shift+PrintScreen\r
\r
[output]\r
; Folder for quick-saves.  Empty means Pictures\\Screenshots.\r
dir=\r
; Also put the image on the clipboard when saving.\r
copyOnSave=1\r
; Make Ctrl+S skip the file dialog and save straight to the folder above.\r
quickSave=0\r
; Play a short beep on copy and save.\r
sound=0\r
\r
[ui]\r
; Show the pixel magnifier with the colour readout.\r
magnifier=1\r
; How strongly the area outside the selection is dimmed, 0-240.\r
dim=110\r
; Accent colour used for the selection border and highlights.\r
accentR=76\r
accentG=141\r
accentB=255\r
\r
[app]\r
; Start with Windows.  Kept in sync with the HKCU Run entry on every\r
; launch, so moving argus.exe is enough to fix the shortcut.\r
runAtStartup=1\r
";

impl Config {
    pub const fn new() -> Self {
        Config {
            hotkeys: [Text::EMPTY; 4],
            save_dir: Text::EMPTY,
            copy_on_save: true,
            quick_save: false,
            sound: false,
            magnifier: true,
            run_at_startup: true,
            dim: 110,
            accent: 0x4C8DFF,
            first_run: false,
        }
    }

    pub unsafe fn load() -> Self {
        let first_run = create();
        let path = path();
        let text = |section: PCWSTR, key: PCWSTR, default: PCWSTR| {
            Text::from_call(1024, &|to, size| {
                GetPrivateProfileStringW(section, key, default, to, size, path.z())
            })
        };
        let number = |section: PCWSTR, key: PCWSTR, default: i32| {
            GetPrivateProfileIntW(section, key, default, path.z())
        };
        let color = |key, default| number(w!("ui"), key, default).clamp(0, 255) as u32;
        let hotkey = |key, default| text(w!("hotkeys"), key, default);
        Config {
            hotkeys: [
                hotkey(w!("region"), w!("PrintScreen")),
                hotkey(w!("full"), w!("Shift+PrintScreen")),
                hotkey(w!("window"), w!("Ctrl+PrintScreen")),
                hotkey(w!("repeat"), w!("Ctrl+Shift+PrintScreen")),
            ],
            save_dir: text(w!("output"), w!("dir"), w!("")),
            copy_on_save: number(w!("output"), w!("copyOnSave"), 1) != 0,
            quick_save: number(w!("output"), w!("quickSave"), 0) != 0,
            sound: number(w!("output"), w!("sound"), 0) != 0,
            magnifier: number(w!("ui"), w!("magnifier"), 1) != 0,
            run_at_startup: number(w!("app"), w!("runAtStartup"), 1) != 0,
            dim: number(w!("ui"), w!("dim"), 110).clamp(0, 240) as u32,
            accent: color(w!("accentR"), 76) << 16
                | color(w!("accentG"), 141) << 8
                | color(w!("accentB"), 255),
            first_run,
        }
    }

    pub fn hotkey(&self, grab: Grab) -> &Text {
        &self.hotkeys[grab as usize - 1]
    }

    /// Only this one setting, so that nothing the user changed in the file is lost.
    pub unsafe fn set_run_at_startup(&mut self, on: bool) {
        self.run_at_startup = on;
        create();
        let value = if on { w!("1") } else { w!("0") };
        WritePrivateProfileStringW(w!("app"), w!("runAtStartup"), value, path().z());
    }

    /// Where screenshots go. The folder is there afterwards.
    pub unsafe fn save_folder(&self) -> Text {
        let folder = if self.save_dir.is_empty() {
            match folder(CSIDL_MYPICTURES) {
                pictures if pictures.is_empty() => {
                    text!("~\\Screenshots", folder(CSIDL_DESKTOPDIRECTORY))
                }
                pictures => text!("~\\Screenshots", pictures),
            }
        } else {
            text!("~", self.save_dir)
        };
        SHCreateDirectoryExW(null_mut(), folder.z(), null());
        folder
    }

    /// A file that does not exist yet.
    pub unsafe fn save_path(&self) -> Text {
        let start = text!("~\\~", self.save_folder(), file_name());
        let mut path = text!("~.png", start);
        for count in 2..1000 {
            if GetFileAttributesW(path.z()) == INVALID_FILE_ATTRIBUTES {
                break;
            }
            path = text!("~ (~).png", start, number(count));
        }
        path
    }
}

/// What a new screenshot is called, without the extension.
pub unsafe fn file_name() -> Text {
    let mut now = core::mem::zeroed();
    GetLocalTime(&mut now);
    let two = |value: u16| digits(value as u32, 10, 2);
    text!(
        "Screenshot ~-~-~ ~.~.~",
        number(now.wYear as i32),
        two(now.wMonth),
        two(now.wDay),
        two(now.wHour),
        two(now.wMinute),
        two(now.wSecond)
    )
}

pub unsafe fn exe_path() -> Text {
    Text::from_call(1024, &|to, size| GetModuleFileNameW(null_mut(), to, size))
}

/// One of the folders Windows knows, without a backslash at the end.
pub unsafe fn folder(id: u32) -> Text {
    Text::from_call(MAX_PATH as usize, &|to, _| {
        let found = SHGetFolderPathW(null_mut(), id as i32, null_mut(), 0, to) >= 0;
        if found { from_ptr(to).len() as u32 } else { 0 }
    })
}

pub unsafe fn path() -> Text {
    text!(
        "~\\~\\argus.ini",
        folder(CSIDL_APPDATA),
        from_ptr(names::APP)
    )
}

/// Writes the default settings, unless there are some. Returns whether it did.
pub unsafe fn create() -> bool {
    let path = path();
    let folder = &path[..path.len() - "\\argus.ini".len()];
    SHCreateDirectoryExW(null_mut(), text!("~", folder).z(), null());
    write(&path, CREATE_NEW, DEFAULT.as_bytes())
}

/// Writes a file, or the end of one.
pub unsafe fn write(path: &Text, how: FILE_CREATION_DISPOSITION, data: &[u8]) -> bool {
    let access = if how == OPEN_ALWAYS {
        FILE_APPEND_DATA
    } else {
        FILE_GENERIC_WRITE
    };
    let share = FILE_SHARE_READ;
    let file = CreateFileW(path.z(), access, share, null(), how, 0, null_mut());
    if file == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut written = 0;
    let good = WriteFile(
        file,
        data.as_ptr(),
        data.len() as u32,
        &mut written,
        null_mut(),
    ) != 0;
    CloseHandle(file);
    good && written as usize == data.len()
}

const KEYS: [(&str, u16); 27] = [
    ("printscreen", VK_SNAPSHOT),
    ("prtsc", VK_SNAPSHOT),
    ("prntscrn", VK_SNAPSHOT),
    ("prtscr", VK_SNAPSHOT),
    ("insert", VK_INSERT),
    ("ins", VK_INSERT),
    ("delete", VK_DELETE),
    ("del", VK_DELETE),
    ("home", VK_HOME),
    ("end", VK_END),
    ("pageup", VK_PRIOR),
    ("pgup", VK_PRIOR),
    ("pagedown", VK_NEXT),
    ("pgdn", VK_NEXT),
    ("space", VK_SPACE),
    ("tab", VK_TAB),
    ("escape", VK_ESCAPE),
    ("esc", VK_ESCAPE),
    ("enter", VK_RETURN),
    ("return", VK_RETURN),
    ("backspace", VK_BACK),
    ("pause", VK_PAUSE),
    ("scrolllock", VK_SCROLL),
    ("left", VK_LEFT),
    ("right", VK_RIGHT),
    ("up", VK_UP),
    ("down", VK_DOWN),
];
const MORE_KEYS: [(&str, u16); 4] = [
    ("comma", VK_OEM_COMMA),
    ("period", VK_OEM_PERIOD),
    ("grave", VK_OEM_3),
    ("tilde", VK_OEM_3),
];

/// Modifiers and key of a hotkey like "Ctrl+Shift+PrintScreen", "Alt+A" or "F9".
pub fn parse_hotkey(hotkey: &[u16]) -> Option<(HOT_KEY_MODIFIERS, u16)> {
    let mut modifiers = MOD_NOREPEAT;
    let mut key = None;
    for part in hotkey.split(|&unit| unit == b'+' as u16 || unit == b'-' as u16) {
        let blank = |unit: &u16| *unit == b' ' as u16 || *unit == b'\t' as u16;
        let Some(start) = part.iter().position(|unit| !blank(unit)) else {
            continue;
        };
        let end = part.iter().rposition(|unit| !blank(unit)).unwrap_or(start);
        let part = &part[start..=end];

        let modifier = match () {
            _ if text::is(part, "ctrl") || text::is(part, "control") => MOD_CONTROL,
            _ if text::is(part, "alt") => MOD_ALT,
            _ if text::is(part, "shift") => MOD_SHIFT,
            _ if text::is(part, "win") || text::is(part, "super") => MOD_WIN,
            _ => 0,
        };
        modifiers |= modifier;
        if modifier == 0 {
            key = Some(parse_key(part)?);
        }
    }
    Some((modifiers, key?))
}

fn parse_key(name: &[u16]) -> Option<u16> {
    let named = KEYS
        .iter()
        .chain(&MORE_KEYS)
        .find(|key| text::is(name, key.0));
    if let Some(&(_, key)) = named {
        return Some(key);
    }
    let digit = |unit: u16| (48..58).contains(&unit).then(|| unit - 48);
    match *name {
        [letter] if matches!(letter | 32, 97..=122) => Some(letter & !32),
        [number] => digit(number).map(|_| number),
        [70 | 102, ref rest @ ..] if rest.len() < 3 => {
            let number = rest
                .iter()
                .try_fold(0, |all, &unit| Some(all * 10 + digit(unit)?))?;
            (1..=24).contains(&number).then(|| VK_F1 + number - 1)
        }
        _ => None,
    }
}
