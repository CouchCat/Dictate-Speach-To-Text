//! Background waiter: a hidden window wakes only for Right Ctrl and tray clicks.
use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM, ERROR_ALREADY_EXISTS,
    ERROR_SUCCESS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateMutexW, CreateProcessW, GetCurrentProcess, SetProcessWorkingSetSize,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    VK_CONTROL, VK_MENU,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RAWKEYBOARD, RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEKEYBOARD,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NOTIFYICONDATAW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD,
    NIM_DELETE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu, TranslateMessage,
    HICON, HMENU, IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, RI_KEY_BREAK,
    RI_KEY_E0, SW_SHOWNORMAL, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_DESTROY,
    WM_INPUT, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WINDOW_EX_STYLE, WS_OVERLAPPED,
};

const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;
const ID_CLEANUP: usize = 1001;
const ID_WORDS: usize = 1002;
const ID_STARTUP: usize = 1003;
const ID_QUIT: usize = 1004;
const ID_ALT: usize = 1005;

static DOWN_CTRL: AtomicBool = AtomicBool::new(false);
static DOWN_ALT: AtomicBool = AtomicBool::new(false);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// True only when the right-hand key changes from up to down. Left keys have no E0 flag.
fn fresh_press(wanted: u16, vkey: u16, flags: u16, down: &mut bool) -> bool {
    if vkey != wanted || flags & RI_KEY_E0 as u16 == 0 {
        return false;
    }
    if flags & RI_KEY_BREAK as u16 != 0 {
        *down = false;
        return false;
    }
    if *down {
        return false;
    }
    *down = true;
    true
}

/// A lone Alt tap would jump to the menu bar of the app in front; this unassigned key in between stops that.
fn mask_alt() {
    let key = KEYBDINPUT {
        wVk: VIRTUAL_KEY(0xE8),
        ..Default::default()
    };
    let up = KEYBDINPUT {
        dwFlags: KEYEVENTF_KEYUP,
        ..key
    };
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: key },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: up },
        },
    ];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

/// Quoted path for a command line or Notepad argument; UTF-16 with a trailing null.
fn quoted_wide(path: &Path, tail: &str) -> Vec<u16> {
    let mut out = vec![u16::from(b'"')];
    out.extend(path.as_os_str().encode_wide());
    out.push(u16::from(b'"'));
    out.extend(tail.encode_utf16());
    out.push(0);
    out
}

fn module() -> HINSTANCE {
    match unsafe { GetModuleHandleW(None) } {
        Ok(module) => HINSTANCE(module.0),
        Err(_) => HINSTANCE(std::ptr::null_mut()),
    }
}

fn trim() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

fn start_worker(arg: &str) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut line = quoted_wide(&exe, arg);
    let mut startup = STARTUPINFOW::default();
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    let mut process = PROCESS_INFORMATION::default();
    let started = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR::null(),
            &startup,
            &mut process,
        )
    }
    .is_ok();
    if started {
        let _ = unsafe { CloseHandle(process.hProcess) };
        let _ = unsafe { CloseHandle(process.hThread) };
    }
}

unsafe fn on_raw_input(lparam: LPARAM) {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let got = GetRawInputData(
        HRAWINPUT(lparam.0 as *mut c_void),
        RID_INPUT,
        Some((&mut raw as *mut RAWINPUT).cast::<c_void>()),
        &mut size,
        size_of::<RAWINPUTHEADER>() as u32,
    );
    if got == u32::MAX
        || got == 0
        || (got as usize) < size_of::<RAWINPUTHEADER>() + size_of::<RAWKEYBOARD>()
        || raw.header.dwType != RIM_TYPEKEYBOARD.0
    {
        return;
    }
    let key = raw.data.keyboard;
    if key.VKey == VK_CONTROL.0 {
        let mut down = DOWN_CTRL.load(Ordering::Relaxed);
        let pressed = fresh_press(VK_CONTROL.0, key.VKey, key.Flags, &mut down);
        DOWN_CTRL.store(down, Ordering::Relaxed);
        if pressed {
            start_worker(" --talk");
        }
    } else if key.VKey == VK_MENU.0 {
        let mut down = DOWN_ALT.load(Ordering::Relaxed);
        let pressed = fresh_press(VK_MENU.0, key.VKey, key.Flags, &mut down);
        DOWN_ALT.store(down, Ordering::Relaxed);
        if pressed && crate::settings::right_alt() {
            mask_alt();
            start_worker(" --talk-alt");
        }
    }
}

unsafe fn tray_icon() -> HICON {
    LoadIconW(Some(module()), PCWSTR(1 as _))
        .or_else(|_| LoadIconW(None, IDI_APPLICATION))
        .unwrap_or(HICON(std::ptr::null_mut()))
}

fn tray_base(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW::default();
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ID;
    data
}

unsafe fn tray_add(hwnd: HWND) {
    let mut data = tray_base(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = tray_icon();
    let tip = "Dictate: hold Right Ctrl or Right Alt and talk".encode_utf16();
    for (slot, ch) in data.szTip.iter_mut().zip(tip) {
        *slot = ch;
    }
    let _ = Shell_NotifyIconW(NIM_ADD, &data);
}

unsafe fn tray_remove(hwnd: HWND) {
    let data = tray_base(hwnd);
    let _ = Shell_NotifyIconW(NIM_DELETE, &data);
}

fn add_item(menu: HMENU, id: usize, text: PCWSTR, checked: bool) {
    let flags = if checked {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let _ = unsafe { AppendMenuW(menu, flags, id, text) };
}

fn start_with_windows() -> bool {
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            w!("Dictate"),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        ) == ERROR_SUCCESS
    }
}

fn set_start_with_windows(on: bool) {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    if !on {
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, w!("Dictate")) };
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let line = quoted_wide(&exe, "");
    let bytes = unsafe {
        std::slice::from_raw_parts(line.as_ptr().cast::<u8>(), line.len() * size_of::<u16>())
    };
    let _ = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            w!("Dictate"),
            REG_SZ.0,
            Some(bytes.as_ptr().cast::<c_void>()),
            bytes.len() as u32,
        )
    };
}

fn open_words() {
    let path = crate::settings::words_file();
    // create_new never overwrites an existing file.
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path);
    let params = quoted_wide(&path, "");
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            w!("notepad.exe"),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn popup_menu(hwnd: HWND) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let cleanup = crate::settings::cleanup();
    let right_alt = crate::settings::right_alt();
    let startup = start_with_windows();
    add_item(menu, ID_CLEANUP, w!("Clean up dictation"), cleanup);
    add_item(menu, ID_ALT, w!("Right Alt too"), right_alt);
    add_item(menu, ID_WORDS, w!("Words to recognize..."), false);
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, w!("")) };
    add_item(menu, ID_STARTUP, w!("Start with Windows"), startup);
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, w!("")) };
    add_item(menu, ID_QUIT, w!("Quit"), false);

    let mut point = POINT::default();
    let _ = unsafe { GetCursorPos(&mut point) };
    let _ = unsafe { SetForegroundWindow(hwnd) };
    let command = unsafe {
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            point.x,
            point.y,
            None,
            hwnd,
            None,
        )
    }
    .0 as usize;
    let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
    let _ = unsafe { DestroyMenu(menu) };
    trim();
    match command {
        ID_CLEANUP => crate::settings::set_cleanup(!cleanup),
        ID_ALT => crate::settings::set_right_alt(!right_alt),
        ID_WORDS => open_words(),
        ID_STARTUP => set_start_with_windows(!startup),
        ID_QUIT => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_INPUT {
        on_raw_input(lparam);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let taskbar = TASKBAR_CREATED.load(Ordering::Relaxed);
    if taskbar != 0 && msg == taskbar {
        tray_add(hwnd);
        return LRESULT(0);
    }
    if msg == WM_TRAY {
        if wparam.0 as u32 == TRAY_ID {
            let event = lparam.0 as u32 & 0xFFFF;
            if event == WM_LBUTTONUP || event == WM_RBUTTONUP {
                popup_menu(hwnd);
            }
        }
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        tray_remove(hwnd);
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub fn run() {
    let Ok(mutex) = (unsafe { CreateMutexW(None, false, w!("Local\\Dictate by hold")) }) else {
        return;
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let _ = unsafe { CloseHandle(mutex) };
        return;
    }

    TASKBAR_CREATED.store(
        unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        Ordering::Relaxed,
    );

    let instance = module();
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: w!("DictateWaiter"),
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        let _ = unsafe { CloseHandle(mutex) };
        return;
    }
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("DictateWaiter"),
            w!("Dictate"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }) else {
        let _ = unsafe { CloseHandle(mutex) };
        return;
    };

    let device = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x06,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    };
    if unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }.is_err() {
        let _ = unsafe { DestroyWindow(hwnd) };
        let _ = unsafe { CloseHandle(mutex) };
        return;
    }

    unsafe { tray_add(hwnd) };
    trim();

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = unsafe { CloseHandle(mutex) };
}

#[cfg(test)]
mod tests {
    use super::fresh_press;

    const RIGHT_CTRL: u16 = 0x11;
    const RIGHT_ALT: u16 = 0x12;
    const E0: u16 = 0x02;
    const BREAK: u16 = 0x01;

    #[test]
    fn right_ctrl_presses_once_per_hold() {
        let mut down = false;
        assert!(fresh_press(RIGHT_CTRL, RIGHT_CTRL, E0, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_CTRL, E0, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_CTRL, E0 | BREAK, &mut down));
        assert!(fresh_press(RIGHT_CTRL, RIGHT_CTRL, E0, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_CTRL, E0 | BREAK, &mut down));
        assert!(!down);
    }

    #[test]
    fn right_alt_presses_once_per_hold() {
        let mut down = false;
        assert!(fresh_press(RIGHT_ALT, RIGHT_ALT, E0, &mut down));
        assert!(!fresh_press(RIGHT_ALT, RIGHT_ALT, E0, &mut down));
        assert!(!fresh_press(RIGHT_ALT, RIGHT_ALT, E0 | BREAK, &mut down));
        assert!(fresh_press(RIGHT_ALT, RIGHT_ALT, E0, &mut down));
        assert!(!fresh_press(RIGHT_ALT, RIGHT_ALT, E0 | BREAK, &mut down));
        assert!(!down);
    }

    #[test]
    fn left_ctrl_and_other_keys_are_ignored() {
        let mut down = false;
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_CTRL, 0, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_CTRL, BREAK, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, 0x41, E0, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, 0x41, 0, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, 0x41, E0 | BREAK, &mut down));
        assert!(!down);
    }

    #[test]
    fn left_alt_is_ignored() {
        let mut down = false;
        assert!(!fresh_press(RIGHT_ALT, RIGHT_ALT, 0, &mut down));
        assert!(!fresh_press(RIGHT_ALT, RIGHT_ALT, BREAK, &mut down));
        assert!(!down);
    }

    #[test]
    fn right_ctrl_and_right_alt_do_not_count_for_each_other() {
        let mut ctrl = false;
        let mut alt = false;
        assert!(!fresh_press(RIGHT_ALT, RIGHT_CTRL, E0, &mut ctrl));
        assert!(!ctrl);
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_ALT, E0, &mut alt));
        assert!(!alt);
    }

    #[test]
    fn left_ctrl_does_not_end_right_ctrl_hold() {
        let mut down = false;
        assert!(fresh_press(RIGHT_CTRL, RIGHT_CTRL, E0, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_CTRL, 0, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_CTRL, BREAK, &mut down));
        assert!(!fresh_press(RIGHT_CTRL, RIGHT_CTRL, E0, &mut down));
        assert!(down);
    }
}
