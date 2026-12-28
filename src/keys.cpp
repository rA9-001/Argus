// ---------------------------------------------------------------------------
//  Key helper: hotkeys while an administrator window has the focus.
//
//  Windows does not deliver input to a process of lower integrity than the
//  foreground window.  Registered hotkeys, low-level hooks, raw input and
//  GetAsyncKeyState are all silent (measured), so while an elevated program is
//  in front, an ordinary Argus cannot find out that its key was pressed.
//
//  Elevating all of Argus would solve that, and would also run the save dialog
//  and everything it opens as administrator.  Instead a second, windowless
//  copy (argus.exe --keys) runs elevated and does one thing: it owns the
//  hotkeys and passes each press to the normal instance.
//
//  A scheduled task without a trigger starts it, so there is one UAC prompt
//  when the feature is turned on and none after that.  The task points at a
//  copy in Program Files: anything that could overwrite an auto-elevated exe
//  in a user-writable folder would be handed administrator rights.
// ---------------------------------------------------------------------------
#include "app.h"
#include <shlobj.h>
#include <sddl.h>
#include <taskschd.h>

namespace {

// Bump the suffix when the messages below change: the copy in Program Files
// is only replaced when the user turns the feature on again.
constexpr const wchar_t* kHelperClass = L"ArgusKeys.v1";
constexpr const wchar_t* kTaskName    = L"Argus key helper";

constexpr UINT  WM_KEYS_ATTACH = WM_APP + 20;   // wParam = the tray window
constexpr UINT  WM_KEYS_SET    = WM_APP + 21;   // wParam = id, lParam = mods | vk << 16
constexpr DWORD kLingerMs      = 5000;          // outlive a restart of Argus
constexpr int   kMaxId         = 16;

template <class T>
struct Com {
    T* p = nullptr;
    ~Com() { if (p) p->Release(); }
    T** operator&()     { return &p; }
    T*  operator->()    const { return p; }
};

struct Bstr {
    BSTR s;
    explicit Bstr(const std::wstring& t) : s(SysAllocString(t.c_str())) {}
    ~Bstr() { SysFreeString(s); }
    Bstr(const Bstr&) = delete;
    Bstr& operator=(const Bstr&) = delete;
    operator BSTR() const { return s; }
};

// The known folder, not %ProgramFiles%: a user can redefine the variable.
std::wstring HelperDir() {
    PWSTR p = nullptr;
    std::wstring out;
    if (SUCCEEDED(SHGetKnownFolderPath(FOLDERID_ProgramFiles, 0, nullptr, &p)) && p)
        out = std::wstring(p) + L"\\Argus";
    if (p) CoTaskMemFree(p);
    return out;
}

std::wstring HelperExe() {
    const std::wstring dir = HelperDir();
    return dir.empty() ? L"" : dir + L"\\argus.exe";
}

template <class T>
bool TokenInfo(TOKEN_INFORMATION_CLASS what, T& out) {
    HANDLE tok = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &tok)) return false;
    DWORD n = 0;
    const bool ok = GetTokenInformation(tok, what, &out, sizeof(out), &n) != 0;
    CloseHandle(tok);
    return ok;
}

bool IsElevated() {
    TOKEN_ELEVATION e{};
    return TokenInfo(TokenElevation, e) && e.TokenIsElevated;
}

std::wstring UserSid() {
    union { TOKEN_USER user; BYTE raw[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE]; } u{};
    LPWSTR s = nullptr;
    if (!TokenInfo(TokenUser, u) || !ConvertSidToStringSidW(u.user.User.Sid, &s)) return L"";
    const std::wstring out = s;
    LocalFree(s);
    return out;
}

bool TaskFolder(Com<ITaskFolder>& folder) {
    Com<ITaskService> svc;
    VARIANT none;
    VariantInit(&none);
    return SUCCEEDED(CoCreateInstance(CLSID_TaskScheduler, nullptr, CLSCTX_INPROC_SERVER,
                                      IID_PPV_ARGS(&svc))) &&
           SUCCEEDED(svc->Connect(none, none, none, none)) &&
           SUCCEEDED(svc->GetFolder(Bstr(L"\\"), &folder));
}

bool RegisterTask() {
    const std::wstring sid = UserSid();
    Com<ITaskFolder>   folder;
    if (sid.empty() || !TaskFolder(folder)) return false;

    // The scheduler's defaults would refuse to start the helper on battery and
    // kill it after three days, so those settings are spelled out.
    const std::wstring xml =
        L"<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">"
        L"<RegistrationInfo><Description>Lets the Argus screenshot keys work while an "
        L"administrator window is in front.</Description></RegistrationInfo>"
        L"<Principals><Principal id=\"User\"><UserId>" + sid + L"</UserId>"
        L"<LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel>"
        L"</Principal></Principals>"
        L"<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"
        L"<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"
        L"<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"
        L"<ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority></Settings>"
        L"<Actions Context=\"User\"><Exec><Command>" + HelperExe() + L"</Command>"
        L"<Arguments>--keys</Arguments></Exec></Actions></Task>";

    // The user may read and start the task, but only administrators may
    // change what it runs.
    const Bstr sddl(L"D:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;" + sid + L")");
    VARIANT none, acl;
    VariantInit(&none);
    VariantInit(&acl);
    acl.vt      = VT_BSTR;
    acl.bstrVal = sddl;

    Com<IRegisteredTask> task;
    return SUCCEEDED(folder->RegisterTask(Bstr(kTaskName), Bstr(xml), TASK_CREATE_OR_UPDATE,
                                          none, none, TASK_LOGON_INTERACTIVE_TOKEN, acl, &task));
}

// Close a running helper and wait until its exe is no longer in use.
void StopHelper() {
    HWND w = FindWindowW(kHelperClass, nullptr);
    if (!w) return;
    DWORD pid = 0;
    GetWindowThreadProcessId(w, &pid);
    HANDLE h = OpenProcess(SYNCHRONIZE, FALSE, pid);
    PostMessageW(w, WM_CLOSE, 0, 0);
    if (h) { WaitForSingleObject(h, 3000); CloseHandle(h); }
}

int Report(bool ok, const wchar_t* what) {
    if (!ok) MessageBoxW(nullptr, what, APP_NAME, MB_OK | MB_ICONERROR);
    return ok ? 0 : 1;
}

// ---------------------------------------------------------------------------
//  The elevated side
// ---------------------------------------------------------------------------
HWND   s_client    = nullptr;    // tray window of the normal instance
DWORD  s_clientPid = 0;
HANDLE s_clientProc = nullptr;

void Detach(HWND self) {
    for (int id = 1; id <= kMaxId; ++id) UnregisterHotKey(self, id);
    if (s_clientProc) CloseHandle(s_clientProc);
    s_clientProc = nullptr;
    s_client     = nullptr;
    s_clientPid  = 0;
}

// Any program of this user can talk to the helper.  Keys that make up ordinary
// typing are refused, or it could be used to read what is typed into an
// administrator window - the very thing Windows is preventing here.
bool Allowed(UINT mods, UINT vk) {
    return vk == VK_SNAPSHOT || (vk >= VK_F1 && vk <= VK_F24) ||
           (mods & (MOD_CONTROL | MOD_ALT | MOD_WIN)) != 0;
}

LRESULT CALLBACK HelperProc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    switch (msg) {
    case WM_KEYS_ATTACH:
        Detach(hwnd);
        s_client = reinterpret_cast<HWND>(wp);
        GetWindowThreadProcessId(s_client, &s_clientPid);
        s_clientProc = OpenProcess(SYNCHRONIZE, FALSE, s_clientPid);
        if (!s_clientProc) Detach(hwnd);
        return s_clientProc != nullptr;

    case WM_KEYS_SET: {
        const UINT mods = LOWORD(lp), vk = HIWORD(lp);
        return s_client && wp >= 1 && wp <= (WPARAM)kMaxId && Allowed(mods, vk) &&
               RegisterHotKey(hwnd, (int)wp, mods, vk);
    }

    case WM_HOTKEY:
        // The right to come to the front belongs to whoever received the key.
        AllowSetForegroundWindow(s_clientPid);
        PostMessageW(s_client, WM_HOTKEY, wp, lp);
        return 0;

    case WM_DESTROY:
        Detach(hwnd);
        PostQuitMessage(0);
        return 0;

    default:
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
}

// ---------------------------------------------------------------------------
//  The normal side
// ---------------------------------------------------------------------------
HANDLE s_helperProc = nullptr;
HANDLE s_helperWait = nullptr;

void CALLBACK HelperExited(void* tray, BOOLEAN) {
    PostMessageW(static_cast<HWND>(tray), WM_KEYS_GONE, 0, 0);
}

LRESULT Ask(HWND helper, UINT msg, WPARAM wp, LPARAM lp) {
    DWORD_PTR r = 0;
    return SendMessageTimeoutW(helper, msg, wp, lp, SMTO_ABORTIFHUNG, 500, &r) ? (LRESULT)r : 0;
}

} // namespace

// ---------------------------------------------------------------------------
int KeyHelperRun(HINSTANCE inst) {
    if (FindWindowW(kHelperClass, nullptr)) return 0;

    WNDCLASSEXW wc{};
    wc.cbSize        = sizeof(wc);
    wc.lpfnWndProc   = HelperProc;
    wc.hInstance     = inst;
    wc.lpszClassName = kHelperClass;
    if (!RegisterClassExW(&wc)) return 1;
    HWND hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, kHelperClass, APP_NAME, WS_POPUP,
                                0, 0, 0, 0, nullptr, nullptr, inst, nullptr);
    if (!hwnd) return 1;

    ChangeWindowMessageFilterEx(hwnd, WM_KEYS_ATTACH, MSGFLT_ALLOW, nullptr);
    ChangeWindowMessageFilterEx(hwnd, WM_KEYS_SET,    MSGFLT_ALLOW, nullptr);

    if (HWND tray = FindWindowW(WNDCLS_TRAY, nullptr))
        PostMessageW(tray, WM_KEYS_READY, 0, 0);

    for (;;) {
        const DWORD n = s_clientProc ? 1u : 0u;
        const DWORD r = MsgWaitForMultipleObjects(n, &s_clientProc, FALSE,
                                                  n ? INFINITE : kLingerMs, QS_ALLINPUT);
        if (r == WAIT_TIMEOUT || r == WAIT_FAILED) {    // nobody needs us
            DestroyWindow(hwnd);
            return 0;
        }
        if (n && r == WAIT_OBJECT_0) { Detach(hwnd); continue; }

        MSG msg;
        while (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) {
            if (msg.message == WM_QUIT) return 0;
            DispatchMessageW(&msg);
        }
    }
}

int KeyHelperInstall() {
    const std::wstring dir = HelperDir();
    if (!IsElevated() || dir.empty()) return 1;

    StopHelper();
    CreateDirectoryW(dir.c_str(), nullptr);
    if (!CopyFileW(ExePath().c_str(), HelperExe().c_str(), FALSE))
        return Report(false, L"Could not copy Argus to Program Files.");
    if (!RegisterTask()) {
        DeleteFileW(HelperExe().c_str());
        RemoveDirectoryW(dir.c_str());
        return Report(false, L"Could not create the scheduled task for the key helper.");
    }
    return Report(KeyHelperStart(), L"The key helper was installed but did not start.");
}

int KeyHelperRemove() {
    if (!IsElevated()) return 1;
    Com<ITaskFolder> folder;
    HRESULT hr = E_FAIL;
    if (TaskFolder(folder)) hr = folder->DeleteTask(Bstr(kTaskName), 0);
    const bool task = SUCCEEDED(hr) || hr == HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND);
    StopHelper();
    const bool file = DeleteFileW(HelperExe().c_str()) != 0;
    RemoveDirectoryW(HelperDir().c_str());
    return Report(task && file, L"The key helper was not removed completely. Please try again.");
}

// ---------------------------------------------------------------------------
// Only an administrator account under UAC has a second, elevated token for the
// helper to use.  If Argus is elevated already, it does not need one.
bool KeyHelperPossible() {
    TOKEN_ELEVATION_TYPE t = TokenElevationTypeDefault;
    return TokenInfo(TokenElevationType, t) && t == TokenElevationTypeLimited;
}

bool KeyHelperInstalled() {
    const std::wstring exe = HelperExe();
    return !exe.empty() && GetFileAttributesW(exe.c_str()) != INVALID_FILE_ATTRIBUTES;
}

bool KeyHelperStart() {
    Com<ITaskFolder>     folder;
    Com<IRegisteredTask> task;
    Com<IRunningTask>    running;
    VARIANT none;
    VariantInit(&none);
    return TaskFolder(folder) &&
           SUCCEEDED(folder->GetTask(Bstr(kTaskName), &task)) &&
           SUCCEEDED(task->Run(none, &running));
}

HWND KeyHelperAttach(HWND tray) {
    if (s_helperWait) UnregisterWaitEx(s_helperWait, INVALID_HANDLE_VALUE);
    if (s_helperProc) CloseHandle(s_helperProc);
    s_helperWait = s_helperProc = nullptr;

    HWND helper = FindWindowW(kHelperClass, nullptr);
    if (!helper) return nullptr;

    // Watch it, so the keys can be taken back should it ever go away.
    DWORD pid = 0;
    GetWindowThreadProcessId(helper, &pid);
    s_helperProc = OpenProcess(SYNCHRONIZE, FALSE, pid);
    if (!s_helperProc ||
        !RegisterWaitForSingleObject(&s_helperWait, s_helperProc, HelperExited, tray,
                                     INFINITE, WT_EXECUTEONLYONCE))
        return nullptr;

    return Ask(helper, WM_KEYS_ATTACH, reinterpret_cast<WPARAM>(tray), 0) ? helper : nullptr;
}

bool KeyHelperSet(HWND helper, int id, UINT mods, UINT vk) {
    return Ask(helper, WM_KEYS_SET, (WPARAM)id, MAKELPARAM(mods, vk)) != 0;
}
