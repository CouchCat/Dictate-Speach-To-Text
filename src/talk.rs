//! One dictation, start to end: mic on, live words in the bar, clean text typed, process gone.
use crate::bar::{self, Badge, DrawArgs, Face, GlowState, Motion, Style, Transition, WordSpan};
use crate::mic::{self, Mic};
use crate::net::{self, Said};
use crate::{put, settings};
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// A shorter press is an accident or a shortcut: no sound leaves the laptop.
const REAL_HOLD: Duration = Duration::from_millis(700);
/// Long enough that Right Ctrl + C never flashes the bar.
const SHOW_AFTER: Duration = Duration::from_millis(180);
const LONGEST: Duration = Duration::from_secs(120);
/// For the clean text after letting go. Then the words go in as they were heard.
const LONGEST_WAIT: Duration = Duration::from_secs(8);
/// Live words come while talking. If there are none this long after letting go, nobody spoke.
const NO_WORDS_WAIT: Duration = Duration::from_millis(2500);
/// Talking at the laptop is always louder than this. Room noise is about 0.1.
const QUIET: f32 = 0.25;

/// Right Alt tapped again within this time stays on, hands free, until the next tap.
const DOUBLE_TAP: Duration = Duration::from_millis(350);
/// Hands free, nobody holds a key, so one started by accident must not listen for long.
const SILENT_TAP: Duration = Duration::from_secs(10);

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const HANDS_FREE_PROMPT: &str = "Tap Right Alt to finish";

/// The key that started this: Right Ctrl or Right Alt.
static KEY: AtomicU16 = AtomicU16::new(0);
static RELEASED: AtomicBool = AtomicBool::new(false);
static ESCAPE: AtomicBool = AtomicBool::new(false);
static OTHER_KEY: AtomicBool = AtomicBool::new(false);
/// A new press of the same key after it was let go, whether that press is still down, and since when.
static TAPPED_AGAIN: AtomicBool = AtomicBool::new(false);
static DOWN_AGAIN: AtomicBool = AtomicBool::new(false);
static DOWN_SINCE: AtomicU32 = AtomicU32::new(0);
/// Only the check mark or a message is left: every key goes its normal way, so a new dictation can start.
static OVER: AtomicBool = AtomicBool::new(false);

thread_local!(static TALK: RefCell<Option<Talk>> = const { RefCell::new(None) });

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Listening,
    /// The key is up, the last words and the clean-up are on their way.
    Tidying(Instant),
    /// Check mark or message, until the given time.
    Leaving(Instant),
    /// Cancelled: fades out without a word, until the given time.
    Vanishing(Instant),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Notice {
    badge: Badge,
    text: &'static str,
    trail: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FaceKind {
    Line,
    Check,
    Pill,
}

#[derive(Clone)]
enum SavedFace {
    Line {
        words: Vec<(String, f32)>,
        prompt: &'static str,
        scroll: f32,
        right_fade: f32,
        meter_bars: [f32; 5],
        meter_intro: f32,
        working: bool,
        tidy_t: f32,
        stop_hover: f32,
        stop_pressed: bool,
    },
    Check {
        t: f32,
    },
    Pill {
        notice: Notice,
    },
}

struct Talk {
    window: HWND,
    canvas: Canvas,
    scale: f32,
    style: Style,
    target: HWND,
    born: Instant,
    phase: Phase,
    /// The loudest moment so far, 0 to 1.
    loudest: f32,
    /// Started with a double tap: hands are free until the next tap.
    hands_free: bool,
    /// Right Alt was only tapped: gone from sight, waiting a moment for a second tap.
    tapped_at: Option<Instant>,
    mic: Option<Mic>,
    mic_ready: Receiver<Result<Handover, &'static str>>,
    mic_on: bool,
    heard: Receiver<Vec<i16>>,
    upload: Option<Sender<Vec<i16>>>,
    said: Receiver<Said>,
    cleanup: bool,
    sending: bool,
    words: String,
    tracked_words: Vec<(String, Instant)>,
    note: Option<Notice>,
    // Outward-rippling 5-bar meter state.
    meter_hist: [f32; 7],
    meter_acc: f32,
    meter_started: Option<Instant>,
    // Additive plate resize spring (Claude sprung(t, 17, 0.82)).
    goal_w: f32,
    goal_h: f32,
    cur_w: f32,
    cur_h: f32,
    impulses: Vec<(f32, f32, Instant)>,
    // 420ms ease-out horizontal scroll.
    scroll_from: f32,
    scroll_to: f32,
    scroll_at: Instant,
    right_fade: f32,
    // Perimeter glow state.
    glow_k: f32,
    glow_t: f32,
    // Whole-HUD entrance and exit state.
    appeared_at: Option<Instant>,
    leave_started: Option<Instant>,
    // Interactive stop button state during Tidying.
    stop_hover: bool,
    stop_hover_t: f32,
    stop_pressed: bool,
    tracking_mouse: bool,
    // Face swap state (Line <-> Check <-> Pill).
    face_kind: FaceKind,
    face_since: Instant,
    tidy_started: Option<Instant>,
    prev_face: Option<SavedFace>,
    last_face: Option<SavedFace>,
    painted: Instant,
}

/// The mic, on its way from the thread that turned it on. None when a test file plays instead.
struct Handover(Option<Mic>);

pub fn run(key: VIRTUAL_KEY) {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if !take_over() {
            return;
        }
        KEY.store(key.0, Relaxed);
        // Lives only as long as this dictation. It is the one way to keep Ctrl+Esc from opening Start.
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), None, 0);
        if GetAsyncKeyState(key.0 as i32) >= 0 {
            // Up again already: nothing for Right Ctrl, maybe the first of two taps for Right Alt.
            if key == VK_RCONTROL {
                return;
            }
            RELEASED.store(true, Relaxed);
        }
        let Some(talk) = Talk::new() else { return };
        let window = talk.window;
        TALK.set(Some(talk));
        // 10 ms period fires on every 15.6 ms Windows tick (~64 fps) instead of aliasing to ~32 fps.
        SetTimer(Some(window), 1, 10, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        if let Ok(hook) = hook {
            let _ = UnhookWindowsHookEx(hook);
        }
        // Mic off while its thread still runs. Left to the normal exit, Windows stops that thread first
        // and then waits for it forever, with the mic still on.
        drop(TALK.take());
        // The network thread may be in the middle of a call. This does not wait for it either.
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
}

/// The last dictation may still show its check mark: send it off. If it is still tidying, let it finish.
unsafe fn take_over() -> bool {
    match FindWindowW(w!("DictateBar"), None) {
        // A frozen one must not block all that come after it.
        Ok(old) if IsHungAppWindow(old).as_bool() => true,
        Ok(old) if GetWindowLongPtrW(old, GWLP_USERDATA) == 1 => {
            PostMessageW(Some(old), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok()
        }
        Ok(_) => false,
        Err(_) => true,
    }
}

/// The unassigned key the waiting part presses to keep a lone Alt from opening menus.
const ALT_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
/// On some layouts Right Alt is AltGr and brings a made-up Left Ctrl with this scan code.
const ALT_GR_CTRL: u32 = 0x21D;

unsafe extern "system" fn on_key(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && !OVER.load(Relaxed) {
        let event = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let key = VIRTUAL_KEY(event.vkCode as u16);
        let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        if key == VK_ESCAPE {
            ESCAPE.store(true, Relaxed);
            return LRESULT(1);
        }
        if key.0 == KEY.load(Relaxed) {
            if RELEASED.load(Relaxed) {
                // Further taps are for us alone, or the app in front would open its menu bar.
                if !up && !DOWN_AGAIN.load(Relaxed) {
                    TAPPED_AGAIN.store(true, Relaxed);
                    DOWN_SINCE.store(event.time, Relaxed);
                }
                // A tap and then a long hold: letting go ends it, as with any hold.
                if up && event.time.wrapping_sub(DOWN_SINCE.load(Relaxed)) >= REAL_HOLD.as_millis() as u32 {
                    TAPPED_AGAIN.store(true, Relaxed);
                }
                DOWN_AGAIN.store(!up, Relaxed);
                return LRESULT(1);
            }
            RELEASED.store(up, Relaxed);
        } else if !up && key != VK_PACKET && key != ALT_MASK && event.scanCode != ALT_GR_CTRL {
            OTHER_KEY.store(true, Relaxed);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn on_message(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let over = TALK.with(|t| t.try_borrow_mut().is_ok_and(|mut t| t.as_mut().is_some_and(|t| t.tick())));
            if over {
                PostQuitMessage(0);
            }
        }
        WM_NCHITTEST => {
            let sx = (lp.0 & 0xFFFF) as i16 as i32;
            let sy = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(window, &mut pt);
            let inside = TALK.with(|t| {
                t.try_borrow().is_ok_and(|t| {
                    t.as_ref().is_some_and(|t| {
                        matches!(t.phase, Phase::Tidying(_))
                            && bar::pill_hit(pt.x as f32, pt.y as f32, t.cur_w, t.cur_h, t.scale)
                    })
                })
            });
            return LRESULT(if inside { HTCLIENT as isize } else { HTTRANSPARENT as isize });
        }
        WM_MOUSEMOVE => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let need_track = TALK.with(|t| {
                t.try_borrow_mut().ok().and_then(|mut t| {
                    let t = t.as_mut()?;
                    t.stop_hover = matches!(t.phase, Phase::Tidying(_))
                        && bar::stop_button_hit(x as f32, y as f32, t.cur_w, t.cur_h, t.scale);
                    if !t.tracking_mouse {
                        t.tracking_mouse = true;
                        Some(())
                    } else {
                        None
                    }
                })
            });
            if need_track.is_some() {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        WM_MOUSELEAVE_MSG => {
            TALK.with(|t| {
                if let Ok(mut t) = t.try_borrow_mut() {
                    if let Some(t) = t.as_mut() {
                        t.stop_hover = false;
                        t.stop_pressed = false;
                        t.tracking_mouse = false;
                    }
                }
            });
        }
        WM_SETCURSOR => {
            let over_stop = TALK.with(|t| {
                t.try_borrow().is_ok_and(|t| {
                    t.as_ref()
                        .is_some_and(|t| matches!(t.phase, Phase::Tidying(_)) && t.stop_hover)
                })
            });
            let id = if over_stop { IDC_HAND } else { IDC_ARROW };
            if let Ok(cur) = LoadCursorW(None, id) {
                SetCursor(Some(cur));
                return LRESULT(1);
            }
        }
        // Only clickable while tidying, where the button means the same as Esc.
        WM_LBUTTONDOWN => {
            let clicked = TALK.with(|t| {
                t.try_borrow_mut().is_ok_and(|mut t| {
                    if let Some(t) = t.as_mut() {
                        if matches!(t.phase, Phase::Tidying(_)) {
                            t.stop_pressed = true;
                            return true;
                        }
                    }
                    false
                })
            });
            if clicked {
                ESCAPE.store(true, Relaxed);
            }
        }
        WM_CLOSE => PostQuitMessage(0),
        _ => return DefWindowProcW(window, msg, wp, lp),
    }
    LRESULT(0)
}

impl Talk {
    unsafe fn new() -> Option<Talk> {
        let born = Instant::now();
        let (sound, heard) = channel();
        #[cfg(debug_assertions)]
        let testing = play_test_file(sound.clone());
        #[cfg(not(debug_assertions))]
        let testing = false;
        // Turning the mic on can take over half a second. Waiting for it here would miss the key going up
        // and hold up every key on the laptop.
        let (ready, mic_ready) = channel();
        std::thread::spawn(move || {
            let mic = if testing { Ok(None) } else { Mic::start(sound).map(Some) };
            let _ = ready.send(mic.map(Handover));
        });
        let (upload, audio) = channel();
        let (out, said) = channel();
        let cleanup = settings::cleanup();
        let mut init_note = None;
        match settings::key() {
            None => init_note = Some(warn("No Gemini key saved")),
            Some(key) => {
                std::thread::spawn(move || net::run(key, settings::words(), cleanup, audio, out));
            }
        }

        let target = GetForegroundWindow();
        let mut area = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let monitor = MonitorFromWindow(target, MONITOR_DEFAULTTOPRIMARY);
        let _ = GetMonitorInfoW(monitor, &mut area);
        let (mut dpi, mut dpi_y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let scale = dpi as f32 / 96.0;
        let style = Style::detect();

        let cw = ((bar::CANVAS_W_DIP * scale).ceil() as i32).max(1);
        let ch = ((bar::CANVAS_H_DIP * scale).ceil() as i32).max(1);
        let work = area.rcWork;
        let x = (work.left + work.right - cw) / 2;
        // Resting pill bottom sits exactly BOTTOM_PAD_DIP (24 DIP) above the taskbar inside the canvas.
        let y = work.bottom - ch;
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: GetModuleHandleW(None).ok()?.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            lpszClassName: w!("DictateBar"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        let window = CreateWindowExW(
            ex_style,
            w!("DictateBar"),
            w!("Dictate"),
            WS_POPUP,
            x,
            y,
            cw,
            ch,
            None,
            None,
            Some(class.hInstance),
            None,
        )
        .ok()?;
        let mut talk = Talk {
            window,
            canvas: Canvas::new(cw, ch)?,
            scale,
            style,
            target,
            born,
            phase: Phase::Listening,
            loudest: 0.0,
            hands_free: false,
            tapped_at: None,
            mic: None,
            mic_ready,
            mic_on: false,
            heard,
            upload: Some(upload),
            said,
            cleanup,
            sending: false,
            words: String::new(),
            tracked_words: Vec::new(),
            note: None,
            meter_hist: [0.0; 7],
            meter_acc: 0.0,
            meter_started: None,
            goal_w: 44.0,
            goal_h: 44.0,
            cur_w: 44.0,
            cur_h: 44.0,
            impulses: Vec::new(),
            scroll_from: 0.0,
            scroll_to: 0.0,
            scroll_at: born,
            right_fade: 8.0,
            glow_k: 0.0,
            glow_t: 0.0,
            appeared_at: None,
            leave_started: None,
            stop_hover: false,
            stop_hover_t: 0.0,
            stop_pressed: false,
            tracking_mouse: false,
            face_kind: FaceKind::Line,
            face_since: born,
            tidy_started: None,
            prev_face: None,
            last_face: None,
            painted: born,
        };
        if let Some(why) = init_note {
            talk.leave(Some(why));
        }
        Some(talk)
    }

    fn leave_dur(&self) -> Duration {
        Duration::from_millis(if self.style.reduced_motion { 100 } else { 220 })
    }

    /// One step. True when it is all over.
    fn tick(&mut self) -> bool {
        let now = Instant::now();
        match self.phase {
            Phase::Listening => {
                match self.mic_ready.try_recv() {
                    Ok(Ok(Handover(mic))) => (self.mic, self.mic_on) = (mic, true),
                    Ok(Err(why)) => {
                        self.leave(Some(warn(why)));
                        return false;
                    }
                    Err(_) => {}
                }
                // Windows skips the hook when the laptop is busy, so look at the key itself too.
                if unsafe { GetAsyncKeyState(KEY.load(Relaxed) as i32) } >= 0 {
                    RELEASED.store(true, Relaxed);
                }
                let held = now - self.born;
                if ESCAPE.load(Relaxed) || (OTHER_KEY.load(Relaxed) && !self.hands_free) {
                    if self.appeared_at.is_none() {
                        self.end(Phase::Vanishing(now));
                        return true;
                    }
                    self.vanish(now);
                    return false;
                }
                if let Some(tapped) = self.tapped_at {
                    if TAPPED_AGAIN.swap(false, Relaxed) {
                        self.hands_free = true;
                        self.tapped_at = None;
                    } else {
                        self.paint(now);
                        return now - tapped > DOUBLE_TAP;
                    }
                }
                if held >= REAL_HOLD {
                    if !self.sending {
                        self.sending = true;
                        // Browsers need a moment after the first question before they answer it right.
                        std::thread::spawn(put::can_type);
                    }
                    self.send_sound();
                }
                if self.hands_free && self.words.is_empty() && held >= SILENT_TAP {
                    self.leave(Some(warn("No words heard")));
                    return false;
                }
                let finished = if self.hands_free { &TAPPED_AGAIN } else { &RELEASED };
                if finished.load(Relaxed) || held >= LONGEST {
                    if held >= REAL_HOLD {
                        self.let_go(now);
                    } else if KEY.load(Relaxed) == VK_RMENU.0 && !self.hands_free {
                        self.tapped_at = Some(now);
                    } else {
                        if self.appeared_at.is_none() {
                            self.end(Phase::Vanishing(now));
                            return true;
                        }
                        self.vanish(now);
                    }
                }
            }
            Phase::Tidying(since) => {
                let limit = if self.words.is_empty() { NO_WORDS_WAIT } else { LONGEST_WAIT };
                if ESCAPE.load(Relaxed) || now - since > limit {
                    let as_said = self.words.clone();
                    self.insert(&as_said);
                }
            }
            Phase::Leaving(until) | Phase::Vanishing(until) => {
                if now >= until {
                    return true;
                }
            }
        }
        if matches!(self.phase, Phase::Listening | Phase::Tidying(_)) {
            while let Ok(said) = self.said.try_recv() {
                match said {
                    Said::Partial(text) => {
                        self.on_partial_words(text, now);
                    }
                    Said::Final(text) => self.insert(&text),
                    Said::Failed(why) => self.leave(Some(warn(why))),
                }
            }
        }
        self.paint(now);
        false
    }

    fn on_partial_words(&mut self, text: String, now: Instant) {
        let cur_scroll = self.current_scroll(now);
        sync_words(&mut self.tracked_words, &text, now);
        self.words = text;
        let target_scroll = (bar::text_width(&self.words, self.scale) - bar::TEXT_ROOM_DIP + 18.0).max(0.0);
        if (target_scroll - self.scroll_to).abs() > 0.5 {
            self.scroll_from = cur_scroll;
            self.scroll_to = target_scroll;
            self.scroll_at = now;
        }
    }

    fn current_scroll(&self, now: Instant) -> f32 {
        if self.style.reduced_motion {
            return self.scroll_to;
        }
        let u = ((now - self.scroll_at).as_secs_f32() / 0.42).clamp(0.0, 1.0);
        self.scroll_from + (self.scroll_to - self.scroll_from) * ease_out_cubic(u)
    }

    fn send_sound(&mut self) {
        if let Some(upload) = &self.upload {
            for chunk in self.heard.try_iter() {
                self.loudest = self.loudest.max(mic::level_from_samples(&chunk));
                let _ = upload.send(chunk);
            }
        }
    }

    fn let_go(&mut self, now: Instant) {
        self.mic = None; // hands over the last bit of sound
        self.send_sound();
        self.upload = None; // tells the network side that this was all
        self.phase = Phase::Tidying(now);
        unsafe {
            let style = GetWindowLongPtrW(self.window, GWL_EXSTYLE) & !(WS_EX_TRANSPARENT.0 as isize);
            SetWindowLongPtrW(self.window, GWL_EXSTYLE, style);
        }
    }

    fn insert(&mut self, text: &str) {
        let text = text.trim();
        // Out of silence the model sometimes "hears" a word from the list it was given.
        let made_up = self.loudest < QUIET && only_listed(text, &settings::words());
        if text.is_empty() || made_up {
            return self.leave(Some(warn("No words heard")));
        }
        // Somebody who clicked into another window does not want the words typed there.
        let same_place = unsafe { GetForegroundWindow() } == self.target;
        let space = if same_place && put::follows_text() { " " } else { "" };
        if same_place && put::can_type() && put::type_text(&format!("{space}{text}")) {
            self.leave(None);
        } else if put::copy(text) {
            self.leave(Some(Notice {
                badge: Badge::Ok,
                text: "Copied",
                trail: "Ctrl+V to paste",
            }));
        } else {
            self.leave(Some(warn("Could not type or copy the words")));
        }
    }

    /// A check mark, or a message long enough to read, followed by the 220 ms exit fade.
    fn leave(&mut self, note: Option<Notice>) {
        self.note = note;
        let hold_ms = if note.is_some() { 2500 } else { 900 };
        let leave = self.leave_dur();
        let until = Instant::now() + Duration::from_millis(hold_ms) + leave;
        self.leave_started = None;
        self.end(Phase::Leaving(until));
    }

    fn vanish(&mut self, now: Instant) {
        self.leave_started = Some(now);
        self.end(Phase::Vanishing(now + self.leave_dur()));
    }

    /// Mic off. From here on a new dictation may close this one.
    fn end(&mut self, phase: Phase) {
        self.mic = None;
        self.upload = None;
        self.phase = phase;
        self.stop_hover = false;
        self.stop_pressed = false;
        OVER.store(true, Relaxed);
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 1);
            let style = GetWindowLongPtrW(self.window, GWL_EXSTYLE) | (WS_EX_TRANSPARENT.0 as isize);
            SetWindowLongPtrW(self.window, GWL_EXSTYLE, style);
        }
    }

    fn paint(&mut self, now: Instant) {
        let dt = (now - self.painted).as_secs_f32().clamp(0.0, 0.05);
        self.painted = now;
        let reduced = self.style.reduced_motion;

        let seen = match self.phase {
            Phase::Vanishing(_) => false,
            Phase::Leaving(_) => self.tapped_at.is_none(),
            // Not before the mic is on, or the first word would be lost.
            _ => self.mic_on && self.tapped_at.is_none() && now - self.born >= SHOW_AFTER,
        };
        if seen && self.appeared_at.is_none() {
            self.appeared_at = Some(now);
            self.meter_started = Some(now);
        }
        if !seen && self.appeared_at.is_none() {
            return;
        }

        // Size target for the additive plate spring.
        let prompt = if self.hands_free && self.words.is_empty() && self.phase == Phase::Listening {
            HANDS_FREE_PROMPT
        } else {
            ""
        };
        let (target_w, target_h) = match (self.phase, self.note) {
            (Phase::Leaving(_), Some(n)) => (bar::pill_width(n.badge, n.text, n.trail, self.scale), bar::PILL_H_DIP),
            (Phase::Leaving(_), None) => (36.0, bar::PILL_H_DIP),
            _ if self.words.is_empty() && prompt.is_empty() => (44.0, bar::LINE_H_DIP),
            _ => (bar::MAX_W_DIP, bar::LINE_H_DIP),
        };
        if self.last_face.is_none() {
            // Snap to initial target on very first painted frame so entrance scales cleanly.
            self.goal_w = target_w;
            self.goal_h = target_h;
            self.cur_w = target_w;
            self.cur_h = target_h;
            self.impulses.clear();
        } else if (target_w - self.goal_w).abs() > 0.1 || (target_h - self.goal_h).abs() > 0.1 {
            if !reduced {
                self.impulses.push((target_w - self.goal_w, target_h - self.goal_h, now));
            }
            self.goal_w = target_w;
            self.goal_h = target_h;
        }
        self.impulses.retain(|&(_, _, at)| (now - at).as_secs_f32() < 0.50);
        let mut w = self.goal_w;
        let mut h = self.goal_h;
        if !reduced {
            for &(dw, dh, at) in &self.impulses {
                let rem = 1.0 - sprung((now - at).as_secs_f32(), 17.0, 0.82);
                w -= dw * rem;
                h -= dh * rem;
            }
        }
        self.cur_w = w;
        self.cur_h = h;

        // Outward-rippling 5-bar audio meter stepped at 60 Hz.
        let raw_level = self.mic.as_ref().map_or(0.0, Mic::level);
        let e = perceptual_level(raw_level);
        self.meter_acc += dt;
        const STEP: f32 = 1.0 / 60.0;
        while self.meter_acc >= STEP {
            self.meter_acc -= STEP;
            let target = (e * 1.25).min(1.0);
            let prev = self.meter_hist[6];
            let rate = if target > prev { 0.32 } else { 0.11 };
            let next = prev + (target - prev) * rate;
            self.meter_hist.rotate_left(1);
            self.meter_hist[6] = next;
        }
        let elapsed_s = (now - self.born).as_secs_f32();
        let mut meter_bars = [0.0f32; 5];
        for (i, bar) in meter_bars.iter_mut().enumerate() {
            let lag = (i as isize - 2).unsigned_abs() * 3;
            let delayed = self.meter_hist[6 - lag];
            let shimmer = if reduced {
                1.0
            } else {
                0.78 + 0.22 * (elapsed_s * 9.0 + i as f32 * 1.9).sin()
            };
            *bar = delayed * shimmer;
        }
        let meter_intro = if reduced {
            1.0
        } else {
            let age = self.meter_started.map_or(0.0, |s| (now - s).as_secs_f32());
            ease_out_cubic(age / 0.35)
        };

        // Determine active face & working/tidy state.
        let working = match self.phase {
            Phase::Tidying(since) => self.cleanup && !self.words.is_empty() && now - since > Duration::from_millis(120),
            _ => false,
        };
        if working {
            if self.tidy_started.is_none() {
                self.tidy_started = Some(now);
            }
        } else if !matches!(self.phase, Phase::Tidying(_)) {
            self.tidy_started = None;
        }
        let tidy_t = self.tidy_started.map_or(0.0, |s| (now - s).as_secs_f32());

        let target_fade = if working { 28.0 } else { 8.0 };
        self.right_fade += (target_fade - self.right_fade) * (1.0 - (-12.0 * dt).exp());

        let hover_target = if working && self.stop_hover { 1.0 } else { 0.0 };
        let hover_step = dt / 0.06;
        if hover_target > self.stop_hover_t {
            self.stop_hover_t = (self.stop_hover_t + hover_step).min(hover_target);
        } else {
            self.stop_hover_t = (self.stop_hover_t - hover_step).max(hover_target);
        }

        // Glow fades in/out over 450 ms when working.
        let glow_target = if working { 1.0 } else { 0.0 };
        let glow_step = if reduced { 1.0 } else { dt / 0.45 };
        if glow_target > self.glow_k {
            self.glow_k = (self.glow_k + glow_step).min(glow_target);
        } else {
            self.glow_k = (self.glow_k - glow_step).max(glow_target);
        }
        if self.glow_k > 0.001 && !reduced {
            self.glow_t += dt;
        }

        let desired_kind = match self.phase {
            Phase::Leaving(_) if self.note.is_some() => FaceKind::Pill,
            Phase::Leaving(_) => FaceKind::Check,
            _ => FaceKind::Line,
        };
        if desired_kind != self.face_kind {
            self.prev_face = self.last_face.take();
            self.face_kind = desired_kind;
            self.face_since = now;
        }
        let face_age = (now - self.face_since).as_secs_f32();
        let tr_done_s = if reduced { 0.10 } else { 0.30 };
        if face_age >= tr_done_s {
            self.prev_face = None;
        }

        let scroll = self.current_scroll(now);
        let word_spans: Vec<WordSpan> = self
            .tracked_words
            .iter()
            .map(|(text, at)| WordSpan {
                text: text.as_str(),
                age: (now - *at).as_secs_f32(),
            })
            .collect();

        let cur_saved = match desired_kind {
            FaceKind::Line => SavedFace::Line {
                words: self.tracked_words.iter().map(|(s, at)| (s.clone(), (now - *at).as_secs_f32())).collect(),
                prompt,
                scroll,
                right_fade: self.right_fade,
                meter_bars,
                meter_intro,
                working,
                tidy_t,
                stop_hover: self.stop_hover_t,
                stop_pressed: self.stop_pressed,
            },
            FaceKind::Check => SavedFace::Check { t: face_age },
            FaceKind::Pill => SavedFace::Pill {
                notice: self.note.unwrap_or(warn("")),
            },
        };

        let cur_face = match desired_kind {
            FaceKind::Line => Face::Line {
                words: &word_spans,
                prompt,
                scroll,
                right_fade: self.right_fade,
                meter_bars,
                meter_intro,
                working,
                tidy_t,
                stop_hover: self.stop_hover_t,
                stop_pressed: self.stop_pressed,
            },
            FaceKind::Check => Face::Check { t: face_age },
            FaceKind::Pill => {
                let n = self.note.unwrap_or(warn(""));
                Face::Pill {
                    badge: n.badge,
                    text: n.text,
                    trail: n.trail,
                }
            }
        };

        let old_spans: Vec<WordSpan>;
        let transition = if let Some(ref saved) = self.prev_face {
            let old_face = match saved {
                SavedFace::Line {
                    words,
                    prompt,
                    scroll,
                    right_fade,
                    meter_bars,
                    meter_intro,
                    working,
                    tidy_t,
                    stop_hover,
                    stop_pressed,
                } => {
                    old_spans = words.iter().map(|(s, age)| WordSpan { text: s.as_str(), age: *age }).collect();
                    Face::Line {
                        words: &old_spans,
                        prompt,
                        scroll: *scroll,
                        right_fade: *right_fade,
                        meter_bars: *meter_bars,
                        meter_intro: *meter_intro,
                        working: *working,
                        tidy_t: *tidy_t,
                        stop_hover: *stop_hover,
                        stop_pressed: *stop_pressed,
                    }
                }
                SavedFace::Check { t } => Face::Check { t: *t },
                SavedFace::Pill { notice } => Face::Pill {
                    badge: notice.badge,
                    text: notice.text,
                    trail: notice.trail,
                },
            };
            Some(Transition { old: old_face, t: face_age })
        } else {
            None
        };

        // Whole-HUD entrance spring & exit shrink+blur+fade.
        let leave_dur = self.leave_dur();
        let leave_t = match self.phase {
            Phase::Vanishing(_) => self.leave_started.map(|s| (now - s).as_secs_f32()),
            Phase::Leaving(until) => {
                let rem = until.saturating_duration_since(now);
                if rem < leave_dur {
                    Some((leave_dur - rem).as_secs_f32())
                } else {
                    None
                }
            }
            _ => None,
        };
        let motion = if let Some(lt) = leave_t {
            let u = (lt / leave_dur.as_secs_f32()).clamp(0.0, 1.0);
            if reduced {
                Motion {
                    scale: 1.0,
                    translate_y: 0.0,
                    opacity: 1.0 - u,
                    blur_dip: 0.0,
                }
            } else {
                Motion {
                    scale: 1.0 - 0.08 * u,
                    translate_y: 0.0,
                    opacity: 1.0 - u,
                    blur_dip: 3.0 * u,
                }
            }
        } else if let Some(at) = self.appeared_at {
            let et = (now - at).as_secs_f32();
            if et < 0.60 {
                if reduced {
                    Motion {
                        scale: 1.0,
                        translate_y: 0.0,
                        opacity: (et / 0.10).clamp(0.0, 1.0),
                        blur_dip: 0.0,
                    }
                } else {
                    Motion {
                        scale: 0.90 + 0.10 * sprung(et, 20.0, 0.70),
                        translate_y: 10.0 * (1.0 - sprung(et, 20.0, 0.80)),
                        opacity: ease_out_cubic(et / 0.16),
                        blur_dip: 0.0,
                    }
                }
            } else {
                Motion::default()
            }
        } else {
            Motion {
                scale: 1.0,
                translate_y: 0.0,
                opacity: 0.0,
                blur_dip: 0.0,
            }
        };

        let frame = bar::draw(&DrawArgs {
            face: cur_face,
            transition,
            width: self.cur_w,
            height: self.cur_h,
            glow: GlowState {
                k: if reduced && working { 1.0 } else { self.glow_k },
                t: self.glow_t,
            },
            motion,
            style: self.style,
            scale: self.scale,
        });
        self.canvas.show(self.window, &frame);
        self.last_face = Some(cur_saved);
    }
}

fn warn(text: &'static str) -> Notice {
    Notice {
        badge: Badge::Warn,
        text,
        trail: "",
    }
}

/// Claude's exact damped harmonic oscillator spring.
fn sprung(t: f32, omega: f32, zeta: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let a = zeta * omega;
    let b = omega * (1.0 - zeta * zeta).max(1e-6).sqrt();
    1.0 - (-a * t).exp() * ((b * t).cos() + (a / b) * (b * t).sin())
}

fn ease_out_cubic(x: f32) -> f32 {
    let inv = 1.0 - x.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Maps `Mic::level()` (0..=1 across -50..-15 dB) through Claude's perceptual curve.
fn perceptual_level(raw: f32) -> f32 {
    if !(raw > 0.0) {
        return 0.0;
    }
    let db = raw.clamp(0.0, 1.0) * 35.0 - 50.0;
    let norm60 = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let t = 10f32.powf(3.0 * (norm60 - 1.0) + 0.75);
    (((t - 0.015).max(0.0) / 0.985).sqrt() * 2.2).clamp(0.0, 1.0)
}

/// Preserves arrival timestamps for unchanged leading/existing words and stamps new ones with `now`.
fn sync_words(tracked: &mut Vec<(String, Instant)>, text: &str, now: Instant) {
    let mut count = 0usize;
    for (i, word) in text.split_whitespace().enumerate() {
        if let Some((existing, _)) = tracked.get_mut(i) {
            if existing != word {
                existing.clear();
                existing.push_str(word);
                tracked[i].1 = now;
            }
        } else {
            tracked.push((word.to_string(), now));
        }
        count += 1;
    }
    tracked.truncate(count);
}

/// Debug builds can hear a 16 kHz mono wav from DICTATE_WAV instead of the mic, to test without a voice.
#[cfg(debug_assertions)]
fn play_test_file(sound: Sender<Vec<i16>>) -> bool {
    let Some(wav) = std::env::var_os("DICTATE_WAV").and_then(|path| std::fs::read(path).ok()) else { return false };
    let samples: Vec<i16> = wav[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    std::thread::spawn(move || {
        for chunk in samples.chunks(800) {
            let _ = sound.send(chunk.to_vec());
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    true
}

/// Nothing in the text but words from the user's own list.
fn only_listed(text: &str, list: &[String]) -> bool {
    let pieces = |s: &str| -> Vec<String> {
        s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
    };
    let listed: Vec<String> = list.iter().flat_map(|word| pieces(word)).collect();
    pieces(text).iter().all(|word| listed.contains(word))
}

/// The picture memory Windows reads the bar from.
struct Canvas {
    dc: HDC,
    pixels: *mut u32,
    w: i32,
    h: i32,
}

impl Canvas {
    unsafe fn new(w: i32, h: i32) -> Option<Canvas> {
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        let dc = CreateCompatibleDC(None);
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
        SelectObject(dc, bitmap.into());
        // Freed by Windows when this short-lived process ends.
        Some(Canvas { dc, pixels: pixels.cast(), w, h })
    }

    fn show(&mut self, window: HWND, frame: &bar::Frame) {
        if frame.px.len() != (self.w * self.h) as usize {
            return;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(frame.px.as_ptr(), self.pixels, frame.px.len());
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let size = SIZE { cx: self.w, cy: self.h };
            let _ = UpdateLayeredWindow(
                window,
                None,
                None,
                Some(&size),
                Some(self.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if !IsWindowVisible(window).as_bool() {
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{only_listed, perceptual_level, sprung, sync_words};
    use std::time::{Duration, Instant};

    #[test]
    fn listed_words_alone_are_suspicious() {
        let list = ["Alex".to_string(), "Acme Corp".to_string()];
        assert!(only_listed("alex.", &list));
        assert!(only_listed("Acme Corp, Alex", &list));
        assert!(!only_listed("Call Alex", &list));
        assert!(!only_listed("Yes", &[]));
    }

    #[test]
    fn spring_starts_at_zero_and_settles_at_one() {
        assert_eq!(sprung(0.0, 17.0, 0.82), 0.0);
        assert_eq!(sprung(-0.1, 20.0, 0.70), 0.0);
        let mid = sprung(0.12, 20.0, 0.70);
        assert!(mid > 0.5 && mid < 1.15, "mid={mid}");
        let end = sprung(1.0, 17.0, 0.82);
        assert!((end - 1.0).abs() < 0.01, "end={end}");
    }

    #[test]
    fn sync_words_preserves_existing_timestamps() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(120);
        let mut tracked = Vec::new();
        sync_words(&mut tracked, "Send the", t0);
        assert_eq!(tracked.len(), 2);
        assert_eq!(tracked[0].1, t0);
        assert_eq!(tracked[1].1, t0);

        sync_words(&mut tracked, "Send the report", t1);
        assert_eq!(tracked.len(), 3);
        assert_eq!(tracked[0].1, t0);
        assert_eq!(tracked[1].1, t0);
        assert_eq!(tracked[2].0, "report");
        assert_eq!(tracked[2].1, t1);

        sync_words(&mut tracked, "Send a report", t1 + Duration::from_millis(50));
        assert_eq!(tracked[0].1, t0);
        assert_eq!(tracked[1].0, "a");
        assert_eq!(tracked[1].1, t1 + Duration::from_millis(50));
    }

    #[test]
    fn perceptual_level_is_monotonic_and_clamped() {
        assert_eq!(perceptual_level(0.0), 0.0);
        assert_eq!(perceptual_level(f32::NAN), 0.0);
        let a = perceptual_level(0.3);
        let b = perceptual_level(0.7);
        let c = perceptual_level(1.0);
        assert!(a >= 0.0 && a <= b && b <= c && c <= 1.0);
        assert!(c > 0.99);
    }
}
