//! Hotkeys while an administrator window has the focus.
//!
//! Windows does not deliver input to a process of lower integrity than the foreground window.
//! Registered hotkeys, low-level hooks, raw input and `GetAsyncKeyState` are all silent then, so
//! an ordinary Argus cannot find out that its key was pressed.
//!
//! Elevating all of Argus would solve that, and would also run the save dialog and everything it
//! opens as administrator. Instead, a second copy without a window (`argus.exe --keys`) runs
//! elevated and does one thing: it owns the hotkeys and passes each press to the normal instance.
//!
//! A scheduled task without a trigger starts it, so there is one UAC prompt when the feature is
//! turned on and none after that. The task points at a copy in Program Files: anything that could
//! overwrite an auto-elevated exe in a user-writable folder would be handed administrator rights.

use alloc::vec::Vec;
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::{transmute, zeroed};
use core::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Com::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{GUID, PCWSTR};
use windows_sys::w;

use crate::config::{exe_path, folder};
use crate::text::{Text, from_ptr};
use crate::{Global, names};

/// To the tray window: the helper is up.
pub const READY: u32 = WM_APP + 22;
/// To the tray window: the helper has exited.
pub const GONE: u32 = WM_APP + 23;

// To the helper. When these change, so must the name of its window class: the copy in Program
// Files is only replaced when the user turns the feature on again.
const ATTACH: u32 = WM_APP + 20; // The tray window.
const SET: u32 = WM_APP + 21; // An id, and the modifiers with the key above bit 16.

/// How long the helper stays without Argus, in milliseconds: enough for a restart.
const LINGER: u32 = 5000;
const MOST_IDS: usize = 16;

unsafe fn helper_folder() -> Text {
    text!("~\\~", folder(CSIDL_PROGRAM_FILES), from_ptr(names::APP))
}

unsafe fn helper_exe() -> Text {
    text!("~\\argus.exe", helper_folder())
}

/// Reads something about the user of this process into `to`.
unsafe fn token<T>(what: TOKEN_INFORMATION_CLASS, to: &mut T) -> bool {
    let mut token = null_mut();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
        return false;
    }
    let mut length = 0;
    let to = (&raw mut *to).cast();
    let good = GetTokenInformation(token, what, to, size_of::<T>() as u32, &mut length) != 0;
    CloseHandle(token);
    good
}

unsafe fn is_elevated() -> bool {
    let mut elevated = 0u32;
    token(TokenElevation, &mut elevated) && elevated != 0
}

unsafe fn user_sid() -> Option<Text> {
    let mut user = [0u64; 16]; // A `TOKEN_USER` and the SID it points to.
    let mut text = null_mut();
    if !token(TokenUser, &mut user)
        || ConvertSidToStringSidW(user[0] as *mut c_void, &mut text) == 0
    {
        return None;
    }
    let sid = text!("~", from_ptr(text));
    LocalFree(text.cast());
    Some(sid)
}

// ------------------------------------------------------------------------------ Task scheduler

/// Calls a COM object by the position of the method in its table.
macro_rules! call {
    ($object:expr, $index:literal, $($argument:expr => $kind:ty),*) => {{
        let object = $object.0;
        let table = *object.cast::<*const *const c_void>();
        let method: unsafe extern "system" fn(*mut c_void, $($kind),*) -> i32 =
            transmute(*table.add($index));
        method(object, $($argument),*) >= 0
    }};
}

struct Object(*mut c_void);

impl Drop for Object {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { call!(self, 2,) }; // Release
        }
    }
}

/// A text for COM. The length in bytes is in front of it.
struct Bstr(Vec<u16>);

impl Bstr {
    fn new(text: &[u16]) -> Self {
        let bytes = text.len() as u32 * 2;
        let mut all = Vec::with_capacity(text.len() + 5);
        all.extend_from_slice(&[0, 0, bytes as u16, (bytes >> 16) as u16]);
        all.extend_from_slice(text);
        all.push(0);
        Bstr(all)
    }

    fn as_ptr(&self) -> PCWSTR {
        self.0[4..].as_ptr()
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Variant {
    kind: usize,
    value: PCWSTR,
    more: usize,
}

const NOTHING: Variant = Variant {
    kind: 0,
    value: null(),
    more: 0,
};
type Out = *mut *mut c_void;

/// The root folder of the task scheduler.
unsafe fn tasks() -> Option<Object> {
    const SCHEDULER: GUID = GUID::from_u128(0x0f87369f_a4e5_4cfc_bd3e_73e6154572dd);
    const SERVICE: GUID = GUID::from_u128(0x2faba4c7_4da9_4013_9697_20cc3fd40f85);
    CoInitializeEx(
        null(),
        COINIT_APARTMENTTHREADED as u32 | COINIT_DISABLE_OLE1DDE as u32,
    );
    let mut service = Object(null_mut());
    let mut folder = Object(null_mut());
    let root = Bstr::new(&[b'\\' as u16]);
    let good = CoCreateInstance(
        &SCHEDULER,
        null_mut(),
        CLSCTX_INPROC_SERVER,
        &SERVICE,
        &mut service.0,
    ) >= 0
        && call!(service, 10, // Connect
            NOTHING => Variant, NOTHING => Variant, NOTHING => Variant, NOTHING => Variant)
        && call!(service, 7, root.as_ptr() => PCWSTR, &mut folder.0 => Out); // GetFolder
    good.then_some(folder)
}

unsafe fn register_task() -> bool {
    let (Some(sid), Some(folder)) = (user_sid(), tasks()) else {
        return false;
    };

    // By default, the scheduler would not start the helper on battery and end it after three days.
    let xml = text!(
        "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\
        <RegistrationInfo><Description>Lets the Argus screenshot keys work while an \
        administrator window is in front.</Description></RegistrationInfo>\
        <Principals><Principal id=\"User\"><UserId>~</UserId>\
        <LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel>\
        </Principal></Principals>\
        <Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\
        <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\
        <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\
        <ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority></Settings>\
        <Actions Context=\"User\"><Exec><Command>~</Command>\
        <Arguments>--keys</Arguments></Exec></Actions></Task>",
        sid,
        helper_exe()
    );
    // The user may read and start the task, but only administrators may change what it runs.
    let rights = Bstr::new(&text!("D:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;~)", sid));
    let rights = Variant {
        kind: 8,
        value: rights.as_ptr(),
        more: 0,
    };
    let mut task = Object(null_mut());
    const CREATE_OR_UPDATE: i32 = 6;
    const INTERACTIVE_TOKEN: i32 = 3;
    call!(folder, 16, // RegisterTask
        Bstr::new(from_ptr(names::TASK)).as_ptr() => PCWSTR,
        Bstr::new(&xml).as_ptr() => PCWSTR,
        CREATE_OR_UPDATE => i32,
        NOTHING => Variant,
        NOTHING => Variant,
        INTERACTIVE_TOKEN => i32,
        rights => Variant,
        &mut task.0 => Out)
}

/// Runs the scheduled task.
pub unsafe fn start() -> bool {
    let Some(folder) = tasks() else { return false };
    let mut task = Object(null_mut());
    let mut running = Object(null_mut());
    let name = Bstr::new(from_ptr(names::TASK));
    call!(folder, 13, name.as_ptr() => PCWSTR, &mut task.0 => Out) // GetTask
        && call!(task, 12, NOTHING => Variant, &mut running.0 => Out) // Run
}

// -------------------------------------------------------------------------------- Turn on, off

/// Closes a running helper and waits until its exe is no longer in use.
unsafe fn stop() {
    let window = FindWindowW(names::KEYS, null());
    if window.is_null() {
        return;
    }
    let process = process_of(window);
    PostMessageW(window, WM_CLOSE, 0, 0);
    if !process.is_null() {
        WaitForSingleObject(process, 3000);
        CloseHandle(process);
    }
}

unsafe fn process_of(window: HWND) -> HANDLE {
    let mut id = 0;
    GetWindowThreadProcessId(window, &mut id);
    OpenProcess(PROCESS_SYNCHRONIZE, 0, id)
}

/// The exit code, after telling the user about a problem.
unsafe fn report(good: bool, problem: PCWSTR) -> u32 {
    if !good {
        MessageBoxW(null_mut(), problem, names::APP, MB_OK | MB_ICONERROR);
    }
    !good as u32
}

/// `--install-keys`, started as administrator.
pub unsafe fn install() -> u32 {
    if !is_elevated() {
        return 1;
    }
    stop();
    CreateDirectoryW(helper_folder().z(), null());
    if CopyFileW(exe_path().z(), helper_exe().z(), 0) == 0 {
        return report(false, w!("Could not copy Argus to Program Files."));
    }
    if !register_task() {
        DeleteFileW(helper_exe().z());
        RemoveDirectoryW(helper_folder().z());
        return report(
            false,
            w!("Could not create the scheduled task for the key helper."),
        );
    }
    report(
        start(),
        w!("The key helper was installed but did not start."),
    )
}

/// `--remove-keys`, started as administrator.
pub unsafe fn remove() -> u32 {
    if !is_elevated() {
        return 1;
    }
    let name = Bstr::new(from_ptr(names::TASK));
    let mut task = Object(null_mut());
    let no_task = tasks().is_some_and(|folder| {
        call!(folder, 15, name.as_ptr() => PCWSTR, 0 => i32) // DeleteTask
            || !call!(folder, 13, name.as_ptr() => PCWSTR, &mut task.0 => Out) // GetTask
    });
    stop();
    let no_file = DeleteFileW(helper_exe().z()) != 0;
    RemoveDirectoryW(helper_folder().z());
    report(
        no_task && no_file,
        w!("The key helper was not removed completely. Please try again."),
    )
}

/// Only an administrator account under UAC has a second, elevated token for the helper to use.
/// If Argus is elevated already, it does not need one.
pub unsafe fn is_possible() -> bool {
    let mut kind = 0;
    token(TokenElevationType, &mut kind) && kind == TokenElevationTypeLimited
}

pub unsafe fn is_installed() -> bool {
    GetFileAttributesW(helper_exe().z()) != INVALID_FILE_ATTRIBUTES
}

// --------------------------------------------------------------------------- The elevated side

struct Client {
    tray: Cell<HWND>,
    id: Cell<u32>,
    process: Cell<HANDLE>,
}

static CLIENT: Global<Client> = Global::new(Client {
    tray: Cell::new(null_mut()),
    id: Cell::new(0),
    process: Cell::new(null_mut()),
});

unsafe fn detach(window: HWND) {
    let client = &*CLIENT.get();
    (1..=MOST_IDS as i32).for_each(|id| _ = UnregisterHotKey(window, id));
    let process = client.process.replace(null_mut());
    if !process.is_null() {
        CloseHandle(process);
    }
    client.tray.set(null_mut());
    client.id.set(0);
}

/// Any program of this user can talk to the helper. Keys that are part of ordinary typing are
/// refused, or it could be used to read what is typed into an administrator window, the very
/// thing Windows is preventing here.
pub fn is_allowed(modifiers: u32, key: u16) -> bool {
    key == VK_SNAPSHOT
        || (VK_F1..=VK_F24).contains(&key)
        || modifiers & (MOD_CONTROL | MOD_ALT | MOD_WIN) != 0
}

unsafe extern "system" fn helper_window(
    window: HWND,
    message: u32,
    wide: WPARAM,
    long: LPARAM,
) -> LRESULT {
    let client = &*CLIENT.get();
    match message {
        ATTACH => {
            detach(window);
            client.tray.set(wide as HWND);
            let mut id = 0;
            GetWindowThreadProcessId(wide as HWND, &mut id);
            client.id.set(id);
            client.process.set(OpenProcess(PROCESS_SYNCHRONIZE, 0, id));
            if client.process.get().is_null() {
                detach(window);
            }
            !client.process.get().is_null() as LRESULT
        }
        SET => {
            let (modifiers, key) = (long as u32 & 0xFFFF, (long >> 16) as u16);
            let good = !client.tray.get().is_null()
                && (1..=MOST_IDS).contains(&wide)
                && is_allowed(modifiers, key)
                && RegisterHotKey(window, wide as i32, modifiers, key as u32) != 0;
            good as LRESULT
        }
        WM_HOTKEY => {
            // The right to come to the front belongs to whoever received the key.
            AllowSetForegroundWindow(client.id.get());
            PostMessageW(client.tray.get(), WM_HOTKEY, wide, long);
            0
        }
        WM_DESTROY => {
            detach(window);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(window, message, wide, long),
    }
}

/// `--keys`, started by the scheduled task.
pub unsafe fn serve() -> u32 {
    if !FindWindowW(names::KEYS, null()).is_null() {
        return 0;
    }
    let window = crate::create_window(names::KEYS, Some(helper_window), WS_EX_TOOLWINDOW, None);
    if window.is_null() {
        return 1;
    }
    ChangeWindowMessageFilterEx(window, ATTACH, MSGFLT_ALLOW, null_mut());
    ChangeWindowMessageFilterEx(window, SET, MSGFLT_ALLOW, null_mut());

    let tray = FindWindowW(names::TRAY, null());
    if !tray.is_null() {
        PostMessageW(tray, READY, 0, 0);
    }
    crate::give_back_memory();
    loop {
        let process = (*CLIENT.get()).process.get();
        let count = !process.is_null() as u32;
        let patience = if count == 1 { INFINITE } else { LINGER };
        let woken = MsgWaitForMultipleObjects(count, &process, 0, patience, QS_ALLINPUT);
        if woken == WAIT_TIMEOUT || woken == WAIT_FAILED {
            DestroyWindow(window); // Nobody needs this any more.
            return 0;
        }
        if count == 1 && woken == WAIT_OBJECT_0 {
            detach(window);
            continue;
        }
        let mut message: MSG = zeroed();
        while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
            if message.message == WM_QUIT {
                return 0;
            }
            DispatchMessageW(&message);
        }
    }
}

// ----------------------------------------------------------------------------- The normal side

/// The helper's process, and the wait for its end.
static HELPER: Global<[HANDLE; 2]> = Global::new([null_mut(); 2]);

unsafe extern "system" fn on_exit(tray: *mut c_void, _: u8) {
    PostMessageW(tray, GONE, 0, 0);
}

unsafe fn ask(helper: HWND, message: u32, wide: WPARAM, long: LPARAM) -> bool {
    let mut answer = 0;
    SendMessageTimeoutW(
        helper,
        message,
        wide,
        long,
        SMTO_ABORTIFHUNG,
        500,
        &mut answer,
    ) != 0
        && answer != 0
}

/// Connects the tray window to a running helper.
pub unsafe fn attach(tray: HWND) -> Option<HWND> {
    let [process, wait] = &mut *HELPER.get();
    if !wait.is_null() {
        UnregisterWaitEx(*wait, INVALID_HANDLE_VALUE);
    }
    if !process.is_null() {
        CloseHandle(*process);
    }
    (*process, *wait) = (null_mut(), null_mut());

    let helper = FindWindowW(names::KEYS, null());
    if helper.is_null() {
        return None;
    }
    // Watched, so the keys can be taken back should it ever go away.
    *process = process_of(helper);
    let watched = !process.is_null()
        && RegisterWaitForSingleObject(
            wait,
            *process,
            Some(on_exit),
            tray,
            INFINITE,
            WT_EXECUTEONLYONCE,
        ) != 0;
    (watched && ask(helper, ATTACH, tray as WPARAM, 0)).then_some(helper)
}

/// Lets the helper listen for a hotkey.
pub unsafe fn set(helper: HWND, id: i32, modifiers: u32, key: u16) -> bool {
    ask(
        helper,
        SET,
        id as WPARAM,
        (modifiers | (key as u32) << 16) as LPARAM,
    )
}

/// Turns the feature on or off. This needs administrator rights, so an elevated copy does it, and
/// `READY` or `GONE` tell how it went. Returns whether it is being turned on.
pub unsafe fn toggle(tray: HWND) -> bool {
    let on = !is_installed();
    let exe = exe_path();
    let mut start = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        hwnd: tray,
        lpVerb: w!("runas"),
        lpFile: exe.z(),
        lpParameters: if on {
            w!("--install-keys")
        } else {
            w!("--remove-keys")
        },
        nShow: SW_SHOWNORMAL,
        ..zeroed()
    };
    ShellExecuteExW(&mut start) != 0 && on
}
