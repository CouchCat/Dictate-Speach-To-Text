//! Putting text into the focused app: readiness check, typing, clipboard.

use std::time::{Duration, Instant};

use windows::core::IUnknown;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationValuePattern, TextPatternRangeEndpoint_Start, TextUnit_Character, UIA_ComboBoxControlTypeId, UIA_CustomControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_GroupControlTypeId,
    UIA_IsReadOnlyAttributeId, UIA_PaneControlTypeId, UIA_TextControlTypeId, UIA_TextPatternId,
    UIA_ValuePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
    VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RETURN, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowLongW, ES_MULTILINE, GWL_STYLE,
};

const MAX_BATCH: usize = 200;
const MODIFIER_WAIT: Duration = Duration::from_millis(1500);

/// Is the cursor in a place that takes text? Asks Windows UI Automation for the focused element.
pub fn can_type() -> bool {
    let Some(class) = foreground_class() else {
        return false;
    };
    if is_terminal_class(&class) {
        return true;
    }
    match unsafe { read_facts() } {
        Some((control_type, is_password, is_enabled, value_ro, text_ro)) => {
            decide(control_type, is_password, is_enabled, value_ro, text_ro)
        }
        None => false,
    }
}

/// Types the text into the focused app as if from a keyboard. Does not touch the clipboard.
pub fn type_text(text: &str) -> bool {
    let terminal = foreground_class()
        .map(|c| is_terminal_class(&c))
        .unwrap_or(false);
    let single_line = if terminal { false } else { focused_single_line() };
    let steps = key_steps(text, terminal, single_line);
    if steps.is_empty() {
        return true;
    }
    if !wait_modifiers_up() {
        return false;
    }

    let shift_scan = unsafe { MapVirtualKeyW(VK_SHIFT.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    let enter_scan = unsafe { MapVirtualKeyW(VK_RETURN.0 as u32, MAPVK_VK_TO_VSC) } as u16;

    let mut batch: Vec<INPUT> = Vec::with_capacity(MAX_BATCH);
    for step in steps {
        let mut group = [INPUT::default(); 4];
        let n = match step {
            Step::Char(unit) => {
                group[0] = key_input(0, unit, KEYEVENTF_UNICODE);
                group[1] = key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
                2
            }
            Step::Newline => {
                group[0] = key_input(VK_SHIFT.0, shift_scan, KEYBD_EVENT_FLAGS(0));
                group[1] = key_input(VK_RETURN.0, enter_scan, KEYBD_EVENT_FLAGS(0));
                group[2] = key_input(VK_RETURN.0, enter_scan, KEYEVENTF_KEYUP);
                group[3] = key_input(VK_SHIFT.0, shift_scan, KEYEVENTF_KEYUP);
                4
            }
        };
        if batch.len() + n > MAX_BATCH {
            if !send_batch(&batch) {
                return false;
            }
            batch.clear();
        }
        batch.extend_from_slice(&group[..n]);
    }
    if !batch.is_empty() && !send_batch(&batch) {
        return false;
    }
    true
}

/// Puts the text on the clipboard.
pub fn copy(text: &str) -> bool {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    unsafe {
        let mut opened = false;
        for attempt in 0..10 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            if attempt < 9 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if !opened {
            return false;
        }
        let ok = write_clipboard(&wide);
        let _ = CloseClipboard();
        ok
    }
}

unsafe fn write_clipboard(wide: &[u16]) -> bool {
    if EmptyClipboard().is_err() {
        return false;
    }
    let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else {
        return false;
    };
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        let _ = GlobalFree(Some(hmem));
        return false;
    }
    std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
    let _ = GlobalUnlock(hmem);
    if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))).is_err() {
        let _ = GlobalFree(Some(hmem));
        return false;
    }
    true
}

fn is_terminal_class(class: &str) -> bool {
    matches!(
        class,
        "CASCADIA_HOSTING_WINDOW_CLASS"
            | "ConsoleWindowClass"
            | "mintty"
            | "org.wezfurlong.wezterm"
            | "Alacritty"
    )
}

fn foreground_class() -> Option<String> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    window_class(hwnd)
}

fn window_class(hwnd: HWND) -> Option<String> {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return None;
    }
    let n = (n as usize).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

fn decide(
    control_type: i32,
    is_password: bool,
    is_enabled: bool,
    value_readonly: Option<bool>,
    text_readonly: Option<bool>,
) -> bool {
    if is_password || !is_enabled {
        return false;
    }
    if control_type == UIA_EditControlTypeId.0 || control_type == UIA_ComboBoxControlTypeId.0 {
        return value_readonly != Some(true);
    }
    if is_content_type(control_type) {
        return value_readonly == Some(false) || text_readonly == Some(false);
    }
    false
}

fn is_content_type(control_type: i32) -> bool {
    control_type == UIA_DocumentControlTypeId.0
        || control_type == UIA_GroupControlTypeId.0
        || control_type == UIA_CustomControlTypeId.0
        || control_type == UIA_PaneControlTypeId.0
        || control_type == UIA_TextControlTypeId.0
}

unsafe fn read_facts() -> Option<(i32, bool, bool, Option<bool>, Option<bool>)> {
    let el = focused()?;
    let is_password = el.CurrentIsPassword().ok()?.as_bool();
    let is_enabled = el.CurrentIsEnabled().ok()?.as_bool();
    let control_type = el.CurrentControlType().ok()?.0;
    let value_ro = value_readonly(&el);
    let text_ro = if is_content_type(control_type) {
        text_readonly(&el)
    } else {
        None
    };
    Some((control_type, is_password, is_enabled, value_ro, text_ro))
}

fn value_readonly(el: &IUIAutomationElement) -> Option<bool> {
    let pat = unsafe {
        el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
    }
    .ok()?;
    let ro = unsafe { pat.CurrentIsReadOnly() }.ok()?;
    Some(ro.as_bool())
}

fn text_readonly(el: &IUIAutomationElement) -> Option<bool> {
    let pat = unsafe {
        el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
    }
    .ok()?;
    let range = unsafe { pat.DocumentRange() }.ok()?;
    let v = unsafe { range.GetAttributeValue(UIA_IsReadOnlyAttributeId) }.ok()?;
    variant_bool(&v)
}

fn variant_bool(v: &VARIANT) -> Option<bool> {
    unsafe {
        let inner = &*v.Anonymous.Anonymous;
        if inner.vt.0 != VT_BOOL.0 {
            return None;
        }
        Some(inner.Anonymous.boolVal.0 != 0)
    }
}

/// True for one-line fields, where Shift+Enter could send a form.
fn focused_single_line() -> bool {
    unsafe {
        let Some(el) = focused() else { return false };
        if el.CurrentControlType().is_ok_and(|t| t == UIA_ComboBoxControlTypeId) {
            return true;
        }
        if let Ok(hwnd) = el.CurrentNativeWindowHandle() {
            if !hwnd.is_invalid() && window_class(hwnd).is_some_and(|c| c == "Edit") {
                return GetWindowLongW(hwnd, GWL_STYLE) & ES_MULTILINE == 0;
            }
        }
        // Browsers say it in so many words.
        el.CurrentAriaProperties().is_ok_and(|p| p.to_string().contains("multiline=false"))
    }
}

/// Is the cursor right behind a word or sentence, so that new words need a space first?
pub fn follows_text() -> bool {
    unsafe { char_before_cursor() }.is_some_and(wants_space_after)
}

fn wants_space_after(c: char) -> bool {
    c.is_alphanumeric() || ".,!?;:)".contains(c)
}

unsafe fn char_before_cursor() -> Option<char> {
    let text: IUIAutomationTextPattern = focused()?.GetCurrentPatternAs(UIA_TextPatternId).ok()?;
    let cursor = text.GetSelection().ok()?.GetElement(0).ok()?;
    if cursor.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1).ok()? == 0 {
        return None;
    }
    cursor.GetText(1).ok()?.to_string().chars().next()
}

unsafe fn focused() -> Option<IUIAutomationElement> {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let auto: IUIAutomation =
        CoCreateInstance(&CUIAutomation, None::<&IUnknown>, CLSCTX_INPROC_SERVER).ok()?;
    auto.GetFocusedElement().ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Char(u16),
    Newline,
}

fn key_steps(text: &str, terminal: bool, single_line: bool) -> Vec<Step> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    let newline = if terminal || single_line {
        Step::Char(b' ' as u16)
    } else {
        Step::Newline
    };
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(newline);
            }
            '\n' => out.push(newline),
            '\t' => {
                for _ in 0..4 {
                    out.push(Step::Char(b' ' as u16));
                }
            }
            c if c.is_control() => {}
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push(Step::Char(*unit));
                }
            }
        }
    }
    out
}

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_batch(events: &[INPUT]) -> bool {
    let sent = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) };
    sent as usize == events.len()
}

fn modifiers_up() -> bool {
    const KEYS: [VIRTUAL_KEY; 11] = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ];
    KEYS.iter().all(|k| {
        let state = unsafe { GetAsyncKeyState(k.0 as i32) };
        (state as u16 & 0x8000) == 0
    })
}

fn wait_modifiers_up() -> bool {
    let start = Instant::now();
    loop {
        if modifiers_up() {
            return true;
        }
        if start.elapsed() >= MODIFIER_WAIT {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(c: char) -> Step {
        Step::Char(c as u16)
    }

    #[test]
    fn newline_is_shift_enter_step() {
        assert_eq!(
            key_steps("ab\ncd", false, false),
            vec![ch('a'), ch('b'), Step::Newline, ch('c'), ch('d')]
        );
    }

    #[test]
    fn crlf_and_cr_are_one_newline() {
        assert_eq!(
            key_steps("a\r\nb\rc", false, false),
            vec![ch('a'), Step::Newline, ch('b'), Step::Newline, ch('c')]
        );
    }

    #[test]
    fn tab_becomes_four_spaces() {
        assert_eq!(
            key_steps("a\tb", false, false),
            vec![ch('a'), ch(' '), ch(' '), ch(' '), ch(' '), ch('b')]
        );
    }

    #[test]
    fn emoji_is_surrogate_pair() {
        let steps = key_steps("😀", false, false);
        assert_eq!(steps, vec![Step::Char(0xD83D), Step::Char(0xDE00)]);
    }

    #[test]
    fn terminal_newline_is_space() {
        assert_eq!(
            key_steps("a\nb", true, false),
            vec![ch('a'), ch(' '), ch('b')]
        );
    }

    #[test]
    fn single_line_newline_is_space() {
        assert_eq!(
            key_steps("a\r\nb", false, true),
            vec![ch('a'), ch(' '), ch('b')]
        );
    }

    #[test]
    fn other_control_chars_dropped() {
        assert_eq!(
            key_steps("a\u{0}\u{7}\u{1b}b\u{7f}", false, false),
            vec![ch('a'), ch('b')]
        );
    }

    #[test]
    fn empty_gives_no_steps() {
        assert!(key_steps("", false, false).is_empty());
    }

    #[test]
    fn decide_edit_and_combo() {
        assert!(decide(UIA_EditControlTypeId.0, false, true, None, None));
        assert!(decide(UIA_EditControlTypeId.0, false, true, Some(false), None));
        assert!(!decide(UIA_EditControlTypeId.0, false, true, Some(true), None));
        assert!(decide(UIA_ComboBoxControlTypeId.0, false, true, None, None));
        assert!(!decide(UIA_ComboBoxControlTypeId.0, false, true, Some(true), None));
    }

    #[test]
    fn decide_content_types_need_writable_pattern() {
        let types = [
            UIA_DocumentControlTypeId.0,
            UIA_GroupControlTypeId.0,
            UIA_CustomControlTypeId.0,
            UIA_PaneControlTypeId.0,
            UIA_TextControlTypeId.0,
        ];
        for t in types {
            assert!(decide(t, false, true, Some(false), None));
            assert!(decide(t, false, true, None, Some(false)));
            assert!(!decide(t, false, true, Some(true), Some(true)));
            assert!(!decide(t, false, true, None, None));
            assert!(!decide(t, false, true, Some(true), None));
        }
    }

    #[test]
    fn decide_password_disabled_and_unknown() {
        assert!(!decide(UIA_EditControlTypeId.0, true, true, Some(false), None));
        assert!(!decide(UIA_EditControlTypeId.0, false, false, Some(false), None));
        assert!(!decide(50000, false, true, Some(false), Some(false)));
    }

    #[test]
    fn terminal_classes() {
        for c in [
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "ConsoleWindowClass",
            "mintty",
            "org.wezfurlong.wezterm",
            "Alacritty",
        ] {
            assert!(is_terminal_class(c));
        }
        assert!(!is_terminal_class("Chrome_WidgetWin_1"));
        assert!(!is_terminal_class("Edit"));
    }

    #[test]
    fn space_only_behind_words() {
        assert!("a9я.,!?;:)".chars().all(wants_space_after));
        assert!(!" \n\t(\"'-/@#".chars().any(wants_space_after));
    }

    /// Prints what Windows says about the focused box for 14 s. Run by hand.
    #[test]
    #[ignore]
    fn watch_focus() {
        let start = Instant::now();
        let mut last = String::new();
        while start.elapsed() < Duration::from_secs(14) {
            let now = format!("type={} one-line={} space={}", can_type(), focused_single_line(), follows_text());
            if now != last {
                println!("{:5} {now}", start.elapsed().as_millis());
                last = now;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }
}
