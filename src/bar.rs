//! Software renderer for the floating dictation bar, styled after Claude Quick Write.
//! Returns premultiplied BGRA pixels; no window is created.

use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::PI;
use std::ffi::c_void;
use std::mem::size_of;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, ERROR_SUCCESS, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    GetTextExtentPoint32W, GetTextMetricsW, GdiFlush, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, FF_DONTCARE, HBITMAP, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, TEXTMETRICW, TRANSPARENT, TextOutW,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

pub const CANVAS_W_DIP: f32 = 496.0;
pub const CANVAS_H_DIP: f32 = 140.0;
pub const BOTTOM_PAD_DIP: f32 = 24.0;
pub const LINE_H_DIP: f32 = 44.0;
pub const PILL_H_DIP: f32 = 36.0;
pub const MAX_W_DIP: f32 = 400.0;
/// Room for words in the full-width 400 DIP bar: 400 - 18 left - 8 gap - 28 round - 8 right.
pub const TEXT_ROOM_DIP: f32 = 338.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    Dark,
    Light,
}

impl Theme {
    pub fn detect() -> Theme {
        let mut val: u32 = 0;
        let mut size = size_of::<u32>() as u32;
        let ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut val as *mut u32).cast()),
                Some(&mut size),
            )
        };
        if ok == ERROR_SUCCESS && val != 0 {
            Theme::Light
        } else {
            Theme::Dark
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub theme: Theme,
    pub high_contrast: bool,
    pub reduced_motion: bool,
}

impl Style {
    pub fn detect() -> Style {
        let mut hc = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let high_contrast = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                hc.cbSize,
                Some((&mut hc as *mut HIGHCONTRASTW).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
                && (hc.dwFlags.0 & HCF_HIGHCONTRASTON.0) != 0
        };
        let mut animations_on = BOOL(1);
        let reduced_motion = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&mut animations_on as *mut BOOL).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
                && !animations_on.as_bool()
        };
        Style {
            theme: Theme::detect(),
            high_contrast,
            reduced_motion,
        }
    }

    #[cfg(any(test, debug_assertions))]
    pub fn dark() -> Style {
        Style {
            theme: Theme::Dark,
            high_contrast: false,
            reduced_motion: false,
        }
    }

    #[cfg(any(test, debug_assertions))]
    pub fn light() -> Style {
        Style {
            theme: Theme::Light,
            high_contrast: false,
            reduced_motion: false,
        }
    }

    pub(crate) fn palette(self) -> Palette {
        match (self.theme, self.high_contrast) {
            (Theme::Dark, false) => Palette {
                surface: (48.0 / 255.0, 48.0 / 255.0, 48.0 / 255.0),
                ring: (1.0, 1.0, 1.0),
                ring_a: 0.10,
                text_primary: (1.0, 1.0, 1.0),
                text_primary_a: 0.93,
                text_secondary: (1.0, 1.0, 1.0),
                text_secondary_a: 0.60,
                text_placeholder: (1.0, 1.0, 1.0),
                text_placeholder_a: 0.51,
                fill_field: (1.0, 1.0, 1.0),
                fill_field_a: 0.10,
                fill_pressed: (1.0, 1.0, 1.0),
                fill_pressed_a: 0.20,
                line_weight: 400,
                control_weight: 400,
                light_on_dark: true,
            },
            (Theme::Dark, true) => Palette {
                surface: (48.0 / 255.0, 48.0 / 255.0, 48.0 / 255.0),
                ring: (1.0, 1.0, 1.0),
                ring_a: 0.50,
                text_primary: (1.0, 1.0, 1.0),
                text_primary_a: 1.00,
                text_secondary: (1.0, 1.0, 1.0),
                text_secondary_a: 0.90,
                text_placeholder: (1.0, 1.0, 1.0),
                text_placeholder_a: 0.68,
                fill_field: (1.0, 1.0, 1.0),
                fill_field_a: 0.14,
                fill_pressed: (1.0, 1.0, 1.0),
                fill_pressed_a: 0.26,
                line_weight: 400,
                control_weight: 450,
                light_on_dark: true,
            },
            (Theme::Light, false) => Palette {
                surface: (1.0, 1.0, 1.0),
                ring: (0.0, 0.0, 0.0),
                ring_a: 0.08,
                text_primary: (0.0, 0.0, 0.0),
                text_primary_a: 0.90,
                text_secondary: (0.0, 0.0, 0.0),
                text_secondary_a: 0.60,
                text_placeholder: (0.0, 0.0, 0.0),
                text_placeholder_a: 0.537,
                fill_field: (11.0 / 255.0, 11.0 / 255.0, 11.0 / 255.0),
                fill_field_a: 0.05,
                fill_pressed: (11.0 / 255.0, 11.0 / 255.0, 11.0 / 255.0),
                fill_pressed_a: 0.10,
                line_weight: 400,
                control_weight: 450,
                light_on_dark: false,
            },
            (Theme::Light, true) => Palette {
                surface: (1.0, 1.0, 1.0),
                ring: (0.0, 0.0, 0.0),
                ring_a: 0.50,
                text_primary: (0.0, 0.0, 0.0),
                text_primary_a: 1.00,
                text_secondary: (0.0, 0.0, 0.0),
                text_secondary_a: 0.75,
                text_placeholder: (0.0, 0.0, 0.0),
                text_placeholder_a: 0.60,
                fill_field: (11.0 / 255.0, 11.0 / 255.0, 11.0 / 255.0),
                fill_field_a: 0.08,
                fill_pressed: (11.0 / 255.0, 11.0 / 255.0, 11.0 / 255.0),
                fill_pressed_a: 0.15,
                line_weight: 400,
                control_weight: 500,
                light_on_dark: false,
            },
        }
    }
}

pub(crate) type Color = (f32, f32, f32);

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) surface: Color,
    pub(crate) ring: Color,
    pub(crate) ring_a: f32,
    pub(crate) text_primary: Color,
    pub(crate) text_primary_a: f32,
    pub(crate) text_secondary: Color,
    pub(crate) text_secondary_a: f32,
    text_placeholder: Color,
    text_placeholder_a: f32,
    pub(crate) fill_field: Color,
    pub(crate) fill_field_a: f32,
    pub(crate) fill_pressed: Color,
    pub(crate) fill_pressed_a: f32,
    line_weight: i32,
    pub(crate) control_weight: i32,
    pub(crate) light_on_dark: bool,
}

pub(crate) const SHADOW_RGB: Color = (11.0 / 255.0, 11.0 / 255.0, 11.0 / 255.0);
const GLOW_BLUE: Color = (84.0 / 255.0, 150.0 / 255.0, 232.0 / 255.0);
const GLOW_INDIGO: Color = (132.0 / 255.0, 116.0 / 255.0, 240.0 / 255.0);
const GLOW_CORAL: Color = (222.0 / 255.0, 116.0 / 255.0, 84.0 / 255.0);

pub(crate) const BAR_PROFILE: [f32; 5] = [0.38, 0.72, 1.0, 0.72, 0.38];

const WORD_REVEAL_S: f32 = 0.22;
const FACE_EXIT_S: f32 = 0.14;
const FACE_ENTER_DELAY_S: f32 = 0.08;
const FACE_ENTER_S: f32 = 0.22;

#[derive(Clone, Copy)]
pub struct WordSpan<'a> {
    pub text: &'a str,
    /// Seconds since this word arrived. Values below 0.22 get a subtle blur-sharpen reveal.
    pub age: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Badge {
    Ok,
    Warn,
    None,
}

#[derive(Clone, Copy)]
pub enum Face<'a> {
    Line {
        words: &'a [WordSpan<'a>],
        prompt: &'a str,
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
        badge: Badge,
        text: &'a str,
        trail: &'a str,
    },
}

#[derive(Clone, Copy)]
pub struct Transition<'a> {
    pub old: Face<'a>,
    pub t: f32,
}

#[derive(Clone, Copy, Default)]
pub struct GlowState {
    /// Presence of the perimeter glow, 0..=1.
    pub k: f32,
    /// Running animation clock in seconds.
    pub t: f32,
}

#[derive(Clone, Copy)]
pub struct Motion {
    pub scale: f32,
    pub translate_y: f32,
    pub opacity: f32,
    pub blur_dip: f32,
}

impl Default for Motion {
    fn default() -> Self {
        Motion {
            scale: 1.0,
            translate_y: 0.0,
            opacity: 1.0,
            blur_dip: 0.0,
        }
    }
}

pub struct DrawArgs<'a> {
    pub face: Face<'a>,
    pub transition: Option<Transition<'a>>,
    pub width: f32,
    pub height: f32,
    pub glow: GlowState,
    pub motion: Motion,
    pub style: Style,
    pub scale: f32,
}

pub struct Frame {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

#[derive(Clone, Copy)]
struct Pill {
    cx: f32,
    cy: f32,
    r: f32,
    half_x: f32,
    half_y: f32,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    w_dip: f32,
    h_dip: f32,
    r_dip: f32,
}

impl Pill {
    fn new(cw: i32, ch: i32, width_dip: f32, height_dip: f32, scale: f32) -> Self {
        let w_dip = if width_dip.is_finite() { width_dip.clamp(32.0, 420.0) } else { 44.0 };
        let h_dip = if height_dip.is_finite() { height_dip.clamp(32.0, 60.0) } else { 44.0 };
        let r_dip = (h_dip * 0.5).min(22.0);
        let w = w_dip * scale;
        let h = h_dip * scale;
        let r = r_dip * scale;
        let cx = cw as f32 * 0.5;
        let bottom = ch as f32 - BOTTOM_PAD_DIP * scale;
        let top = bottom - h;
        let cy = bottom - h * 0.5;
        let left = cx - w * 0.5;
        let right = cx + w * 0.5;
        Pill {
            cx,
            cy,
            r,
            half_x: (w * 0.5 - r).max(0.0),
            half_y: (h * 0.5 - r).max(0.0),
            left,
            right,
            top,
            bottom,
            w_dip,
            h_dip,
            r_dip,
        }
    }

    #[inline]
    fn sdf(&self, x: f32, y: f32) -> f32 {
        let qx = (x - self.cx).abs() - self.half_x;
        let qy = (y - self.cy).abs() - self.half_y;
        let ox = qx.max(0.0);
        let oy = qy.max(0.0);
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - self.r
    }
}

#[inline]
fn quant(v: f32) -> u32 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32
}

#[inline]
fn pack(r: f32, g: f32, b: f32, a: f32) -> u32 {
    let qa = quant(a);
    let qr = quant(r).min(qa);
    let qg = quant(g).min(qa);
    let qb = quant(b).min(qa);
    (qa << 24) | (qr << 16) | (qg << 8) | qb
}

/// Premultiplied source over premultiplied destination, pixel index i.
#[inline]
fn over(px: &mut [u32], i: usize, r: f32, g: f32, b: f32, a: f32) {
    if a <= 0.0 {
        return;
    }
    let a = a.min(1.0);
    let d = px[i];
    if d == 0 {
        px[i] = pack(r, g, b, a);
        return;
    }
    let inv = 1.0 - a;
    let da = ((d >> 24) & 255) as f32 * (1.0 / 255.0);
    let dr = ((d >> 16) & 255) as f32 * (1.0 / 255.0);
    let dg = ((d >> 8) & 255) as f32 * (1.0 / 255.0);
    let db = (d & 255) as f32 * (1.0 / 255.0);
    px[i] = pack(r + dr * inv, g + dg * inv, b + db * inv, a + da * inv);
}

#[inline]
pub(crate) fn solid(px: &mut [u32], i: usize, c: Color, a: f32) {
    let a = a.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    over(px, i, c.0 * a, c.1 * a, c.2 * a, a);
}

#[inline]
pub(crate) fn clip_box(xa: f32, ya: f32, xb: f32, yb: f32, w: i32, h: i32) -> (i32, i32, i32, i32) {
    let x0 = (xa.floor() as i32).max(0);
    let y0 = (ya.floor() as i32).max(0);
    let x1 = (xb.ceil() as i32).min(w);
    let y1 = (yb.ceil() as i32).min(h);
    (x0, y0, x1, y1)
}

#[inline]
pub(crate) fn falloff(d: f32, r: f32) -> f32 {
    if r <= 0.0 {
        return if d <= 0.0 { 1.0 } else { 0.0 };
    }
    let t = ((d + r) / (2.0 * r)).clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

#[inline]
fn smoothstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub(crate) fn ease_out_cubic(x: f32) -> f32 {
    let inv = 1.0 - x.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
pub(crate) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub(crate) fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    (lerp(a.0, b.0, t), lerp(a.1, b.1, t), lerp(a.2, b.2, t))
}

#[inline]
pub(crate) fn seg_dist(x: f32, y: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = x - ax;
    let wy = y - ay;
    let l2 = vx * vx + vy * vy;
    let t = if l2 > 0.0 { ((wx * vx + wy * vy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    let dx = wx - vx * t;
    let dy = wy - vy * t;
    (dx * dx + dy * dy).sqrt()
}

/// Hit test against the 28×28 circular stop button inside a 44 DIP line bar.
pub fn stop_button_hit(px: f32, py: f32, width_dip: f32, height_dip: f32, scale: f32) -> bool {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let cw = (CANVAS_W_DIP * scale).ceil() as i32;
    let ch = (CANVAS_H_DIP * scale).ceil() as i32;
    let pill = Pill::new(cw, ch, width_dip, height_dip, scale);
    let btn_cx = pill.right - 22.0 * scale;
    let dx = px - btn_cx;
    let dy = py - pill.cy;
    dx * dx + dy * dy <= (14.5 * scale) * (14.5 * scale)
}

/// Hit test against the pill SDF so empty transparent padding passes clicks through.
pub fn pill_hit(px: f32, py: f32, width_dip: f32, height_dip: f32, scale: f32) -> bool {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let cw = (CANVAS_W_DIP * scale).ceil() as i32;
    let ch = (CANVAS_H_DIP * scale).ceil() as i32;
    let pill = Pill::new(cw, ch, width_dip, height_dip, scale);
    pill.sdf(px, py) <= 0.5
}

pub fn draw(args: &DrawArgs) -> Frame {
    let scale = if args.scale.is_finite() && args.scale > 0.0 { args.scale } else { 1.0 };
    let cw = ((CANVAS_W_DIP * scale).ceil() as i32).max(1);
    let ch = ((CANVAS_H_DIP * scale).ceil() as i32).max(1);
    let mut frame = Frame { w: cw, h: ch, px: vec![0; (cw * ch) as usize] };

    if args.motion.opacity <= 0.001 {
        return frame;
    }

    let pal = args.style.palette();
    let pill = Pill::new(cw, ch, args.width, args.height, scale);

    // 1. Two-layer soft drop shadow (#0B0B0B): (0, 2, 4, 0.07) + (0, 8, 24, 0.14).
    draw_shadow(&mut frame, &pill, scale);

    // 2. Claude living perimeter glow (.aura behind pill, .wash clipped inside pill).
    let glow_pair = if args.glow.k > 0.003 && !args.style.high_contrast {
        Some(build_glow(&pill, args.glow, args.style.reduced_motion))
    } else {
        None
    };

    if let Some((ref aura, _, gw, gh)) = glow_pair {
        blend_glow_buf(&mut frame, aura, gw, gh, scale, None);
    }

    // 3. Solid pill surface (#303030 dark / #FFFFFF light).
    let (px0, py0, px1, py1) =
        clip_box(pill.left - 3.0 * scale, pill.top - 3.0 * scale, pill.right + 3.0 * scale, pill.bottom + 3.0 * scale, cw, ch);
    for y in py0..py1 {
        let py = y as f32 + 0.5;
        let row = (y * cw) as usize;
        for x in px0..px1 {
            let pxx = x as f32 + 0.5;
            let d = pill.sdf(pxx, py);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                solid(&mut frame.px, row + x as usize, pal.surface, cov);
            }
        }
    }

    // 4. Inner .wash glow clipped inside pill surface (under content).
    if let Some((_, ref wash, gw, gh)) = glow_pair {
        blend_glow_buf(&mut frame, wash, gw, gh, scale, Some(&pill));
    }

    // 5. Face content (with optional blur-sharpen cross-transition clipped to pill).
    match args.transition {
        Some(tr) if tr.t < if args.style.reduced_motion { 0.10 } else { FACE_ENTER_DELAY_S + FACE_ENTER_S } => {
            draw_transition(&mut frame, &pill, &tr, &args.face, &pal, args.style.reduced_motion, scale);
        }
        _ => {
            draw_face_clipped(&mut frame, &pill, &args.face, &pal, args.style.reduced_motion, scale);
        }
    }

    // 6. Crisp 1px outer hairline ring (drawn right outside pill boundary).
    for y in py0..py1 {
        let py = y as f32 + 0.5;
        let row = (y * cw) as usize;
        for x in px0..px1 {
            let pxx = x as f32 + 0.5;
            let d = pill.sdf(pxx, py);
            let pill_cov = (0.5 - d).clamp(0.0, 1.0);
            let outer_cov = (0.5 - (d - scale)).clamp(0.0, 1.0);
            let ring_cov = (outer_cov - pill_cov).max(0.0);
            if ring_cov > 0.0 {
                solid(&mut frame.px, row + x as usize, pal.ring, pal.ring_a * ring_cov);
            }
        }
    }

    // 7. Whole-HUD bottom-anchored motion (entrance spring / exit shrink+blur+fade).
    let need_blur = args.motion.blur_dip > 0.05 && !args.style.reduced_motion;
    let need_xform = (args.motion.scale - 1.0).abs() > 1e-4
        || args.motion.translate_y.abs() > 1e-3
        || args.motion.opacity < 0.999;

    if need_blur {
        let br = (args.motion.blur_dip * scale).round() as usize;
        if br > 0 {
            blur_frame_bbox(&mut frame, br);
        }
    }
    if need_xform {
        let ay = ch as f32 - BOTTOM_PAD_DIP * scale;
        transform_frame(&mut frame, args.motion, cw as f32 * 0.5, ay, scale);
    }

    frame
}

fn draw_shadow(f: &mut Frame, pill: &Pill, scale: f32) {
    let fw = f.w;
    let fh = f.h;
    let in_x0 = pill.left + pill.r;
    let in_x1 = pill.right - pill.r;
    let in_y0 = pill.top + pill.r;
    let in_y1 = pill.bottom - pill.r;
    let has_core = in_x1 > in_x0 + 1.0 && in_y1 > in_y0 + 1.0;

    let layers = [
        (8.0 * scale, 24.0 * scale, 0.14f32),
        (2.0 * scale, 4.0 * scale, 0.07f32),
    ];

    for (off_y, rad, alpha) in layers {
        let (sx0, sy0, sx1, sy1) = clip_box(
            pill.left - rad,
            pill.top - rad + off_y,
            pill.right + rad,
            pill.bottom + rad + off_y,
            fw,
            fh,
        );
        let qxs: Vec<f32> = (sx0..sx1)
            .map(|x| (x as f32 + 0.5 - pill.cx).abs() - pill.half_x)
            .collect();
        for y in sy0..sy1 {
            let py = y as f32 + 0.5;
            let qy = (py - off_y - pill.cy).abs() - pill.half_y;
            let oy = qy.max(0.0);
            let oy2 = oy * oy;
            let skip_row = has_core && py > in_y0 && py < in_y1;
            let row = (y * fw) as usize;
            for x in sx0..sx1 {
                if skip_row {
                    let pxx = x as f32 + 0.5;
                    if pxx > in_x0 && pxx < in_x1 {
                        continue;
                    }
                }
                let qx = qxs[(x - sx0) as usize];
                let ox = qx.max(0.0);
                let d = (ox * ox + oy2).sqrt() + qx.max(qy).min(0.0) - pill.r;
                let edge_fade = ((fh as f32 - py) / (4.0 * scale)).clamp(0.0, 1.0);
                let a = alpha * falloff(d, rad) * edge_fade;
                if a > 0.0 {
                    solid(&mut f.px, row + x as usize, SHADOW_RGB, a);
                }
            }
        }
    }
}

/// Parametric position along rounded-rectangle outline, clockwise from top-left tangent.
fn outline_point(t: f32, w: f32, h: f32, r: f32) -> (f32, f32) {
    let a = r.min(w * 0.5).min(h * 0.5);
    let e = (w - 2.0 * a).max(0.0);
    let side = (h - 2.0 * a).max(0.0);
    let n = PI * a * 0.5;
    let total = 2.0 * e + 2.0 * side + 4.0 * n;
    let mut i = t.rem_euclid(1.0) * total;

    if i < e {
        return (a + i, 0.0);
    }
    i -= e;
    if i < n {
        let ang = -PI * 0.5 + i / a;
        return (w - a + a * ang.cos(), a + a * ang.sin());
    }
    i -= n;
    if i < side {
        return (w, a + i);
    }
    i -= side;
    if i < n {
        let ang = i / a;
        return (w - a + a * ang.cos(), h - a + a * ang.sin());
    }
    i -= n;
    if i < e {
        return (w - a - i, h);
    }
    i -= e;
    if i < n {
        let ang = PI * 0.5 + i / a;
        return (a + a * ang.cos(), h - a + a * ang.sin());
    }
    i -= n;
    if i < side {
        return (0.0, h - a - i);
    }
    i -= side;
    let ang = PI + i / a;
    (a + a * ang.cos(), a + a * ang.sin())
}

#[inline]
fn glow_dot_falloff(t: f32) -> f32 {
    if t >= 1.0 {
        0.0
    } else if t <= 0.55 {
        1.0 - (0.4 / 0.55) * t
    } else {
        0.6 * (1.0 - (t - 0.55) / 0.45)
    }
}

fn splat_dot(buf: &mut [f32], gw: usize, gh: usize, cx: f32, cy: f32, rad: f32, c: Color, alpha: f32) {
    if alpha <= 0.0005 || rad <= 0.25 {
        return;
    }
    let x0 = ((cx - rad).floor() as i32).max(0) as usize;
    let y0 = ((cy - rad).floor() as i32).max(0) as usize;
    let x1 = ((cx + rad).ceil() as i32).min(gw as i32) as usize;
    let y1 = ((cy + rad).ceil() as i32).min(gh as i32) as usize;
    let inv_r = 1.0 / rad;
    for y in y0..y1 {
        let dy = y as f32 + 0.5 - cy;
        let dy2 = dy * dy;
        let row = y * gw;
        for x in x0..x1 {
            let dx = x as f32 + 0.5 - cx;
            let dist = (dx * dx + dy2).sqrt() * inv_r;
            if dist >= 1.0 {
                continue;
            }
            let a = (alpha * glow_dot_falloff(dist)).min(1.0);
            if a <= 0.0 {
                continue;
            }
            let idx = (row + x) * 4;
            let inv = 1.0 - a;
            buf[idx] = c.0 * a + buf[idx] * inv;
            buf[idx + 1] = c.1 * a + buf[idx + 1] * inv;
            buf[idx + 2] = c.2 * a + buf[idx + 2] * inv;
            buf[idx + 3] = a + buf[idx + 3] * inv;
        }
    }
}

/// Builds half-DIP resolution `.aura` and `.wash` buffers matching Claude's makeGlow().
fn build_glow(pill: &Pill, glow: GlowState, reduced_motion: bool) -> (Vec<f32>, Vec<f32>, usize, usize) {
    let gw = (CANVAS_W_DIP * 0.5).ceil() as usize; // 248
    let gh = (CANVAS_H_DIP * 0.5).ceil() as usize; // 70
    let mut aura = vec![0.0f32; gw * gh * 4];
    let mut wash = vec![0.0f32; gw * gh * 4];

    let n = ((pill.w_dip + pill.h_dip) / 5.0).round().max(16.0) as usize;
    let tm = if reduced_motion { 1.2 } else if glow.t.is_finite() { glow.t } else { 0.0 };
    let k = glow.k.clamp(0.0, 1.0);
    let ox_dip = (CANVAS_W_DIP - pill.w_dip) * 0.5;
    let oy_dip = CANVAS_H_DIP - BOTTOM_PAD_DIP - pill.h_dip;

    for i in 0..n {
        let s = i as f32 / n as f32;
        let v = s * 2.0 * PI;
        let (px_d, py_d) = outline_point(s, pill.w_dip, pill.h_dip, pill.r_dip);
        let gx = (ox_dip + px_d) * 0.5;
        let gy = (oy_dip + py_d) * 0.5;

        let g = (0.5
            + 0.28 * (3.0 * v + tm * 1.1).sin()
            + 0.20 * (5.0 * v - tm * 1.7 + 1.0).sin()
            + 0.12 * (8.0 * v + tm * 2.3).sin())
        .clamp(0.0, 1.0);
        let y = 0.5 + 0.5 * (2.0 * v - tm * 0.6 + 0.5 * (v * 3.0).sin()).sin();
        let cool = lerp_color(GLOW_BLUE, GLOW_INDIGO, y);

        splat_dot(&mut aura, gw, gh, gx, gy, (9.0 + 5.0 * g) * 0.5, cool, 0.095 * k * 0.45);
        splat_dot(&mut wash, gw, gh, gx, gy, (6.0 + 3.0 * g) * 0.5, cool, 0.070 * k * 0.45);

        let mut comet = 0.0f32;
        for phase in [0.0f32, 0.5f32] {
            let a = (tm * 0.22 + phase - s).rem_euclid(1.0);
            if a < 0.22 {
                comet = comet.max((PI * (a / 0.22).powf(0.6)).sin());
            }
        }
        if comet > 0.001 {
            splat_dot(&mut aura, gw, gh, gx, gy, (10.0 + 8.0 * comet) * 0.5, GLOW_CORAL, 0.095 * k * 1.5 * comet);
            splat_dot(&mut wash, gw, gh, gx, gy, (7.0 + 6.0 * comet) * 0.5, GLOW_CORAL, 0.070 * k * 1.5 * comet);
        }
    }

    // Two-pass separable box blur: radius 4 half-px (~7 DIP Gaussian) for aura, radius 2 (~4 DIP) for wash.
    let mut tmp = vec![0.0f32; gw * gh * 4];
    box_blur_rgba_f32(&mut aura, &mut tmp, gw, gh, 4);
    box_blur_rgba_f32(&mut aura, &mut tmp, gw, gh, 4);
    box_blur_rgba_f32(&mut wash, &mut tmp, gw, gh, 2);
    box_blur_rgba_f32(&mut wash, &mut tmp, gw, gh, 2);

    // Subtle saturate(1.15) and bottom edge fade mask (12..0 DIP above canvas bottom) on aura.
    for y in 0..gh {
        let y_dip = (y as f32 + 0.5) * 2.0;
        let bottom_mask = ((CANVAS_H_DIP - y_dip) / 12.0).clamp(0.0, 1.0);
        let top_mask = (y_dip / 10.0).clamp(0.0, 1.0);
        let row = y * gw;
        for x in 0..gw {
            let x_dip = (x as f32 + 0.5) * 2.0;
            let side_mask = (x_dip / 10.0).clamp(0.0, 1.0).min(((CANVAS_W_DIP - x_dip) / 10.0).clamp(0.0, 1.0));
            let m = bottom_mask * top_mask * side_mask;
            let idx = (row + x) * 4;
            let a = aura[idx + 3];
            if a <= 1e-5 || m <= 0.0 {
                aura[idx] = 0.0;
                aura[idx + 1] = 0.0;
                aura[idx + 2] = 0.0;
                aura[idx + 3] = 0.0;
                continue;
            }
            let inv_a = 1.0 / a;
            let r = aura[idx] * inv_a;
            let g = aura[idx + 1] * inv_a;
            let b = aura[idx + 2] * inv_a;
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let sr = (lum + 1.15 * (r - lum)).clamp(0.0, 1.0);
            let sg = (lum + 1.15 * (g - lum)).clamp(0.0, 1.0);
            let sb = (lum + 1.15 * (b - lum)).clamp(0.0, 1.0);
            let ma = (a * m).clamp(0.0, 1.0);
            aura[idx] = sr * ma;
            aura[idx + 1] = sg * ma;
            aura[idx + 2] = sb * ma;
            aura[idx + 3] = ma;
        }
    }

    (aura, wash, gw, gh)
}

fn box_blur_rgba_f32(buf: &mut [f32], tmp: &mut [f32], w: usize, h: usize, r: usize) {
    if r == 0 || w == 0 || h == 0 {
        return;
    }
    let inv = 1.0 / (2 * r + 1) as f32;
    let ri = r as isize;
    let wi = w as isize;
    let hi = h as isize;

    // Horizontal pass: buf -> tmp
    for y in 0..h {
        let row = y * w;
        let mut s = [0.0f32; 4];
        for dx in 0..=ri {
            if dx < wi {
                let p = (row + dx as usize) * 4;
                s[0] += buf[p];
                s[1] += buf[p + 1];
                s[2] += buf[p + 2];
                s[3] += buf[p + 3];
            }
        }
        for x in 0..wi {
            let dst = (row + x as usize) * 4;
            tmp[dst] = s[0] * inv;
            tmp[dst + 1] = s[1] * inv;
            tmp[dst + 2] = s[2] * inv;
            tmp[dst + 3] = s[3] * inv;

            let rem = x - ri;
            if rem >= 0 {
                let p = (row + rem as usize) * 4;
                s[0] -= buf[p];
                s[1] -= buf[p + 1];
                s[2] -= buf[p + 2];
                s[3] -= buf[p + 3];
            }
            let add = x + ri + 1;
            if add < wi {
                let p = (row + add as usize) * 4;
                s[0] += buf[p];
                s[1] += buf[p + 1];
                s[2] += buf[p + 2];
                s[3] += buf[p + 3];
            }
        }
    }

    // Vertical pass: tmp -> buf
    for x in 0..w {
        let mut s = [0.0f32; 4];
        for dy in 0..=ri {
            if dy < hi {
                let p = (dy as usize * w + x) * 4;
                s[0] += tmp[p];
                s[1] += tmp[p + 1];
                s[2] += tmp[p + 2];
                s[3] += tmp[p + 3];
            }
        }
        for y in 0..hi {
            let dst = (y as usize * w + x) * 4;
            buf[dst] = s[0] * inv;
            buf[dst + 1] = s[1] * inv;
            buf[dst + 2] = s[2] * inv;
            buf[dst + 3] = s[3] * inv;

            let rem = y - ri;
            if rem >= 0 {
                let p = (rem as usize * w + x) * 4;
                s[0] -= tmp[p];
                s[1] -= tmp[p + 1];
                s[2] -= tmp[p + 2];
                s[3] -= tmp[p + 3];
            }
            let add = y + ri + 1;
            if add < hi {
                let p = (add as usize * w + x) * 4;
                s[0] += tmp[p];
                s[1] += tmp[p + 1];
                s[2] += tmp[p + 2];
                s[3] += tmp[p + 3];
            }
        }
    }
}

fn box_blur_f32_1ch(buf: &mut [f32], tmp: &mut [f32], w: usize, h: usize, r: usize) {
    if r == 0 || w == 0 || h == 0 {
        return;
    }
    let inv = 1.0 / (2 * r + 1) as f32;
    let ri = r as isize;
    let wi = w as isize;
    let hi = h as isize;

    for y in 0..h {
        let row = y * w;
        let mut s = 0.0f32;
        for dx in 0..=ri {
            if dx < wi {
                s += buf[row + dx as usize];
            }
        }
        for x in 0..wi {
            tmp[row + x as usize] = s * inv;
            let rem = x - ri;
            if rem >= 0 {
                s -= buf[row + rem as usize];
            }
            let add = x + ri + 1;
            if add < wi {
                s += buf[row + add as usize];
            }
        }
    }
    for x in 0..w {
        let mut s = 0.0f32;
        for dy in 0..=ri {
            if dy < hi {
                s += tmp[dy as usize * w + x];
            }
        }
        for y in 0..hi {
            buf[y as usize * w + x] = s * inv;
            let rem = y - ri;
            if rem >= 0 {
                s -= tmp[rem as usize * w + x];
            }
            let add = y + ri + 1;
            if add < hi {
                s += tmp[add as usize * w + x];
            }
        }
    }
}

fn blend_glow_buf(f: &mut Frame, buf: &[f32], gw: usize, gh: usize, scale: f32, clip_pill: Option<&Pill>) {
    let fw = f.w;
    let fh = f.h;
    let (x0, y0, x1, y1) = match clip_pill {
        Some(p) => clip_box(p.left - 1.0, p.top - 1.0, p.right + 1.0, p.bottom + 1.0, fw, fh),
        None => (0, 0, fw, fh),
    };
    let inv_2s = 0.5 / scale;
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        let gy = (py * inv_2s - 0.5).clamp(0.0, (gh - 1) as f32);
        let gy0 = gy.floor() as usize;
        let gy1 = (gy0 + 1).min(gh - 1);
        let fy = gy - gy0 as f32;
        let row = (y * fw) as usize;
        for x in x0..x1 {
            let pxx = x as f32 + 0.5;
            let mask = match clip_pill {
                Some(p) => (0.5 - p.sdf(pxx, py)).clamp(0.0, 1.0),
                None => 1.0,
            };
            if mask <= 0.0 {
                continue;
            }
            let gx = (pxx * inv_2s - 0.5).clamp(0.0, (gw - 1) as f32);
            let gx0 = gx.floor() as usize;
            let gx1 = (gx0 + 1).min(gw - 1);
            let fx = gx - gx0 as f32;

            let i00 = (gy0 * gw + gx0) * 4;
            let i10 = (gy0 * gw + gx1) * 4;
            let i01 = (gy1 * gw + gx0) * 4;
            let i11 = (gy1 * gw + gx1) * 4;

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            let a = (buf[i00 + 3] * w00 + buf[i10 + 3] * w10 + buf[i01 + 3] * w01 + buf[i11 + 3] * w11) * mask;
            if a <= 0.001 {
                continue;
            }
            let r = (buf[i00] * w00 + buf[i10] * w10 + buf[i01] * w01 + buf[i11] * w11) * mask;
            let g = (buf[i00 + 1] * w00 + buf[i10 + 1] * w10 + buf[i01 + 1] * w01 + buf[i11 + 1] * w11) * mask;
            let b = (buf[i00 + 2] * w00 + buf[i10 + 2] * w10 + buf[i01 + 2] * w01 + buf[i11 + 2] * w11) * mask;
            over(&mut f.px, row + x as usize, r, g, b, a);
        }
    }
}

fn draw_face_clipped(f: &mut Frame, pill: &Pill, face: &Face, pal: &Palette, reduced_motion: bool, scale: f32) {
    let mut layer = Surface::new(pill, scale);
    draw_face_into(&mut layer, pill, face, pal, reduced_motion, scale);
    composite_surface(f, &layer, pill, 1.0);
}

fn draw_transition(
    f: &mut Frame,
    pill: &Pill,
    tr: &Transition,
    new_face: &Face,
    pal: &Palette,
    reduced_motion: bool,
    scale: f32,
) {
    // Outgoing face: 0..140ms, blurs 0 -> 3 DIP, fades 1 -> 0.
    let exit_dur = if reduced_motion { 0.10 } else { FACE_EXIT_S };
    if tr.t < exit_dur {
        let u = (tr.t / exit_dur).clamp(0.0, 1.0);
        let mut old_layer = Surface::new(pill, scale);
        draw_face_into(&mut old_layer, pill, &tr.old, pal, reduced_motion, scale);
        if !reduced_motion {
            let br = (3.0 * u * scale).round() as usize;
            if br > 0 {
                old_layer.blur(br);
            }
        }
        composite_surface(f, &old_layer, pill, 1.0 - u);
    }

    // Incoming face: 80..300ms (0..100ms reduced motion), blurs 3 -> 0 DIP, fades 0 -> 1.
    let enter_start = if reduced_motion { 0.0 } else { FACE_ENTER_DELAY_S };
    let enter_dur = if reduced_motion { 0.10 } else { FACE_ENTER_S };
    if tr.t >= enter_start {
        let raw = ((tr.t - enter_start) / enter_dur).clamp(0.0, 1.0);
        let p = if reduced_motion { raw } else { ease_out_cubic(raw) };
        let mut new_layer = Surface::new(pill, scale);
        draw_face_into(&mut new_layer, pill, new_face, pal, reduced_motion, scale);
        if !reduced_motion && p < 1.0 {
            let br = (3.0 * (1.0 - p) * scale).round() as usize;
            if br > 0 {
                new_layer.blur(br);
            }
        }
        composite_surface(f, &new_layer, pill, p);
    }
}

/// Tight pill-local premultiplied RGBA float surface so face blur never allocates full canvas.
struct Surface {
    ox: i32,
    oy: i32,
    w: usize,
    h: usize,
    px: Vec<f32>,
}

impl Surface {
    fn new(pill: &Pill, scale: f32) -> Self {
        let pad = (4.0 * scale).ceil();
        let ox = (pill.left - pad).floor().max(0.0) as i32;
        let oy = (pill.top - pad).floor().max(0.0) as i32;
        let x1 = (pill.right + pad).ceil().min(CANVAS_W_DIP * scale) as i32;
        let y1 = (pill.bottom + pad).ceil().min(CANVAS_H_DIP * scale) as i32;
        let w = (x1 - ox).max(1) as usize;
        let h = (y1 - oy).max(1) as usize;
        Surface {
            ox,
            oy,
            w,
            h,
            px: vec![0.0; w * h * 4],
        }
    }

    #[inline]
    fn solid_global(&mut self, gx: i32, gy: i32, c: Color, a: f32) {
        let lx = gx - self.ox;
        let ly = gy - self.oy;
        if lx < 0 || ly < 0 || lx >= self.w as i32 || ly >= self.h as i32 {
            return;
        }
        let a = a.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let idx = (ly as usize * self.w + lx as usize) * 4;
        let inv = 1.0 - a;
        self.px[idx] = c.0 * a + self.px[idx] * inv;
        self.px[idx + 1] = c.1 * a + self.px[idx + 1] * inv;
        self.px[idx + 2] = c.2 * a + self.px[idx + 2] * inv;
        self.px[idx + 3] = a + self.px[idx + 3] * inv;
    }

    fn blur(&mut self, r: usize) {
        let mut tmp = vec![0.0f32; self.px.len()];
        box_blur_rgba_f32(&mut self.px, &mut tmp, self.w, self.h, r);
        box_blur_rgba_f32(&mut self.px, &mut tmp, self.w, self.h, r);
    }
}

fn composite_surface(f: &mut Frame, s: &Surface, pill: &Pill, opacity: f32) {
    if opacity <= 0.001 {
        return;
    }
    let fw = f.w;
    let fh = f.h;
    for ly in 0..s.h {
        let gy = s.oy + ly as i32;
        if gy < 0 || gy >= fh {
            continue;
        }
        let py = gy as f32 + 0.5;
        let frow = (gy * fw) as usize;
        let srow = ly * s.w;
        for lx in 0..s.w {
            let idx = (srow + lx) * 4;
            let sa = s.px[idx + 3];
            if sa <= 0.001 {
                continue;
            }
            let gx = s.ox + lx as i32;
            if gx < 0 || gx >= fw {
                continue;
            }
            let pxx = gx as f32 + 0.5;
            let mask = (0.5 - pill.sdf(pxx, py)).clamp(0.0, 1.0) * opacity;
            if mask <= 0.001 {
                continue;
            }
            over(
                &mut f.px,
                frow + gx as usize,
                s.px[idx] * mask,
                s.px[idx + 1] * mask,
                s.px[idx + 2] * mask,
                sa * mask,
            );
        }
    }
}

fn draw_face_into(s: &mut Surface, pill: &Pill, face: &Face, pal: &Palette, reduced_motion: bool, scale: f32) {
    match *face {
        Face::Line {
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
            let has_text = !words.is_empty() || !prompt.is_empty();
            let btn_cx = if has_text || pill.w_dip > 52.0 {
                pill.right - 22.0 * scale
            } else {
                pill.cx
            };
            let btn_scale = if working && stop_pressed { 0.95 } else { 1.0 };
            let hover_t = if working { stop_hover.clamp(0.0, 1.0) } else { 0.0 };
            let btn_c = lerp_color(pal.fill_field, pal.fill_pressed, hover_t);
            let btn_a = lerp(pal.fill_field_a, pal.fill_pressed_a, hover_t);
            draw_circle(s, btn_cx, pill.cy, 14.0 * scale * btn_scale, btn_c, btn_a);

            if working {
                let bars_a = if reduced_motion { 0.0 } else { 1.0 - ease_out_cubic(tidy_t / 0.14) };
                if bars_a > 0.005 {
                    draw_bars(s, btn_cx, pill.cy, scale, &meter_bars, meter_intro, pal, bars_a);
                }
                let stop_p = if reduced_motion { 1.0 } else { ease_out_cubic((tidy_t - 0.04) / 0.18) };
                if stop_p > 0.005 {
                    draw_stop_square(
                        s,
                        btn_cx,
                        pill.cy,
                        scale * btn_scale,
                        0.78 + 0.22 * stop_p,
                        pal,
                        stop_p,
                    );
                }
            } else {
                draw_bars(s, btn_cx, pill.cy, scale, &meter_bars, meter_intro, pal, 1.0);
            }

            let text_alpha = ((pill.w_dip - 80.0) / 100.0).clamp(0.0, 1.0);
            let x0 = pill.left + 18.0 * scale;
            let max_w = pill.right - 44.0 * scale - x0;
            if text_alpha > 0.01 && max_w > 4.0 {
                if !words.is_empty() {
                    draw_line_words(
                        s,
                        words,
                        scroll,
                        right_fade,
                        working,
                        tidy_t,
                        x0,
                        max_w,
                        pill.cy,
                        text_alpha,
                        pal,
                        reduced_motion,
                        scale,
                    );
                } else if !prompt.is_empty() {
                    draw_single_text(
                        s,
                        prompt,
                        14.0,
                        pal.line_weight,
                        pal.text_placeholder,
                        pal.text_placeholder_a * text_alpha,
                        x0,
                        pill.cy,
                        max_w,
                        0.0,
                        right_fade * scale,
                        pal.light_on_dark,
                        scale,
                    );
                }
            }
        }
        Face::Check { t } => {
            let p = if reduced_motion { 1.0 } else { ease_out_cubic(t / 0.22) };
            draw_check_icon(s, pill.cx, pill.cy, scale, pal.text_primary, pal.text_primary_a, p);
        }
        Face::Pill { badge, text, trail } => {
            let mut cursor_x = pill.left + 16.0 * scale;
            if badge != Badge::None {
                let icx = cursor_x + 8.0 * scale;
                match badge {
                    Badge::Ok => draw_check_icon(s, icx, pill.cy, scale, pal.text_primary, pal.text_primary_a, 1.0),
                    Badge::Warn => draw_warn_icon(s, icx, pill.cy, scale, pal.text_secondary, pal.text_secondary_a),
                    Badge::None => {}
                }
                cursor_x += 23.0 * scale; // 16 icon + 7 gap
            }
            let max_end = pill.right - 16.0 * scale;
            if !text.is_empty() && cursor_x < max_end {
                let tw = measure_font_dip(text, 13.5, pal.control_weight, scale) * scale;
                let avail = (max_end - cursor_x).max(0.0);
                draw_single_text(
                    s,
                    text,
                    13.5,
                    pal.control_weight,
                    pal.text_primary,
                    pal.text_primary_a,
                    cursor_x,
                    pill.cy,
                    avail,
                    0.0,
                    0.0,
                    pal.light_on_dark,
                    scale,
                );
                cursor_x += tw;
            }
            if !trail.is_empty() && cursor_x + 12.0 * scale < max_end {
                cursor_x += 12.0 * scale; // 7 gap + 5 margin-left
                let avail = (max_end - cursor_x).max(0.0);
                draw_single_text(
                    s,
                    trail,
                    13.5,
                    pal.line_weight,
                    pal.text_secondary,
                    pal.text_secondary_a,
                    cursor_x,
                    pill.cy,
                    avail,
                    0.0,
                    0.0,
                    pal.light_on_dark,
                    scale,
                );
            }
        }
    }
}

fn draw_circle(s: &mut Surface, cx: f32, cy: f32, r: f32, c: Color, alpha: f32) {
    if alpha <= 0.0 || r <= 0.0 {
        return;
    }
    let x0 = (cx - r - 1.5).floor() as i32;
    let y0 = (cy - r - 1.5).floor() as i32;
    let x1 = (cx + r + 1.5).ceil() as i32;
    let y1 = (cy + r + 1.5).ceil() as i32;
    for y in y0..y1 {
        let dy = y as f32 + 0.5 - cy;
        let dy2 = dy * dy;
        for x in x0..x1 {
            let dx = x as f32 + 0.5 - cx;
            let cov = (0.5 - ((dx * dx + dy2).sqrt() - r)).clamp(0.0, 1.0);
            if cov > 0.0 {
                s.solid_global(x, y, c, alpha * cov);
            }
        }
    }
}

fn draw_bars(
    s: &mut Surface,
    cx: f32,
    cy: f32,
    scale: f32,
    vals: &[f32; 5],
    intro: f32,
    pal: &Palette,
    alpha: f32,
) {
    let intro = intro.clamp(0.0, 1.0);
    let rad = 1.0 * scale;
    for (i, &raw) in vals.iter().enumerate() {
        let l = if raw.is_finite() { raw.clamp(0.0, 1.0) } else { 0.0 };
        let h_dip = 2.2 + intro * (16.0 * BAR_PROFILE[i] * l + 1.6 * BAR_PROFILE[i]);
        let h = h_dip * scale;
        let bx = cx + (i as f32 - 2.0) * 3.7 * scale;
        let half = (h * 0.5 - rad).max(0.0);
        let x0 = (bx - rad - 1.5).floor() as i32;
        let y0 = (cy - h * 0.5 - 1.5).floor() as i32;
        let x1 = (bx + rad + 1.5).ceil() as i32;
        let y1 = (cy + h * 0.5 + 1.5).ceil() as i32;
        for y in y0..y1 {
            let dy = ((y as f32 + 0.5 - cy).abs() - half).max(0.0);
            for x in x0..x1 {
                let dx = x as f32 + 0.5 - bx;
                let cov = (0.5 - ((dx * dx + dy * dy).sqrt() - rad)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    s.solid_global(x, y, pal.text_primary, pal.text_primary_a * cov * alpha);
                }
            }
        }
    }
}

fn draw_stop_square(s: &mut Surface, cx: f32, cy: f32, scale: f32, size: f32, pal: &Palette, alpha: f32) {
    let half = 3.6 * scale * size;
    let rad = 1.6 * scale * size;
    let inner = (half - rad).max(0.0);
    let x0 = (cx - half - 1.5).floor() as i32;
    let y0 = (cy - half - 1.5).floor() as i32;
    let x1 = (cx + half + 1.5).ceil() as i32;
    let y1 = (cy + half + 1.5).ceil() as i32;
    for y in y0..y1 {
        let qy = (y as f32 + 0.5 - cy).abs() - inner;
        for x in x0..x1 {
            let qx = (x as f32 + 0.5 - cx).abs() - inner;
            let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                s.solid_global(x, y, pal.text_primary, pal.text_primary_a * cov * alpha);
            }
        }
    }
}

/// Claude 16×16 checkmark: (2.625,8.0) -> (6.75,12.375) -> (13.375,3.625), stroke 1.25.
fn draw_check_icon(s: &mut Surface, cx: f32, cy: f32, scale: f32, c: Color, alpha: f32, progress: f32) {
    let ox = cx - 8.0 * scale;
    let oy = cy - 8.0 * scale;
    let (ax, ay) = (ox + 2.625 * scale, oy + 8.0 * scale);
    let (bx, by) = (ox + 6.75 * scale, oy + 12.375 * scale);
    let (dx, dy) = (ox + 13.375 * scale, oy + 3.625 * scale);
    let l1 = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt();
    let l2 = ((dx - bx).powi(2) + (dy - by).powi(2)).sqrt();
    let len = (l1 + l2) * progress.clamp(0.0, 1.0);
    if len <= 0.0 {
        return;
    }
    let (p1x, p1y, p2x, p2y, has2) = if len <= l1 {
        let k = len / l1;
        (ax + (bx - ax) * k, ay + (by - ay) * k, bx, by, false)
    } else {
        let k = ((len - l1) / l2).min(1.0);
        (bx, by, bx + (dx - bx) * k, by + (dy - by) * k, true)
    };
    let rad = 0.625 * scale;
    let x0 = (ax.min(bx).min(dx) - rad - 1.5).floor() as i32;
    let y0 = (ay.min(by).min(dy) - rad - 1.5).floor() as i32;
    let x1 = (ax.max(bx).max(dx) + rad + 1.5).ceil() as i32;
    let y1 = (ay.max(by).max(dy) + rad + 1.5).ceil() as i32;
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        for x in x0..x1 {
            let pxx = x as f32 + 0.5;
            let d1 = seg_dist(pxx, py, ax, ay, p1x, p1y);
            let d = if has2 { d1.min(seg_dist(pxx, py, bx, by, p2x, p2y)) } else { d1 } - rad;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                s.solid_global(x, y, c, alpha * cov);
            }
        }
    }
}

/// Claude 16×16 warning icon: circle r=6.377, stem (8,5.62)->(8,7.38), dot (8,10).
fn draw_warn_icon(s: &mut Surface, cx: f32, cy: f32, scale: f32, c: Color, alpha: f32) {
    let rad = 0.625 * scale;
    let ring_r = 6.377 * scale;
    let dot_r = 0.95 * scale;
    let x0 = (cx - 8.5 * scale).floor() as i32;
    let y0 = (cy - 8.5 * scale).floor() as i32;
    let x1 = (cx + 8.5 * scale).ceil() as i32;
    let y1 = (cy + 8.5 * scale).ceil() as i32;
    let ay = cy + (5.62 - 8.0) * scale;
    let by = cy + (7.38 - 8.0) * scale;
    let dot_y = cy + (10.0 - 8.0) * scale;
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        let dy = py - cy;
        for x in x0..x1 {
            let pxx = x as f32 + 0.5;
            let dx = pxx - cx;
            let d_ring = ((dx * dx + dy * dy).sqrt() - ring_r).abs() - rad;
            let d_stem = seg_dist(pxx, py, cx, ay, cx, by) - rad;
            let d_dot = (dx * dx + (py - dot_y).powi(2)).sqrt() - dot_r;
            let d = d_ring.min(d_stem).min(d_dot);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                s.solid_global(x, y, c, alpha * cov);
            }
        }
    }
}

// --- 2× supersampled GDI text rendering with cached fonts ---

thread_local! {
    static FONT_CACHE: RefCell<HashMap<(i32, i32), usize>> = RefCell::new(HashMap::new());
}

fn cached_font_2x(font_dip: f32, weight: i32, scale: f32) -> HFONT {
    let fh = -((font_dip * scale * 2.0).round().max(1.0) as i32);
    let key = (fh, weight);
    FONT_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(&raw) = map.get(&key) {
            return HFONT(raw as *mut c_void);
        }
        let face: Vec<u16> = "Segoe UI Variable Text\0".encode_utf16().collect();
        let font = unsafe {
            CreateFontW(
                fh,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                PCWSTR(face.as_ptr()),
            )
        };
        if !font.is_invalid() {
            map.insert(key, font.0 as usize);
        }
        font
    })
}

/// Frees the cached fonts. The waiting process calls this when its menu closes.
pub(crate) fn release_fonts() {
    FONT_CACHE.with(|cache| {
        for (_, raw) in cache.borrow_mut().drain() {
            let _ = unsafe { DeleteObject(HFONT(raw as *mut c_void).into()) };
        }
    });
}

struct DibDc {
    dc: HDC,
    bmp: HBITMAP,
    old_font: HGDIOBJ,
    old_bmp: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl DibDc {
    fn new(font: HFONT, w: i32, h: i32) -> Option<Self> {
        let w = w.max(1);
        let h = h.max(1);
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return None;
        }
        let old_font = unsafe { SelectObject(dc, font.into()) };
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let bmp = match unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) } {
            Ok(b) if !bits_ptr.is_null() => b,
            _ => {
                unsafe {
                    SelectObject(dc, old_font);
                    let _ = DeleteDC(dc);
                }
                return None;
            }
        };
        let old_bmp = unsafe { SelectObject(dc, bmp.into()) };
        unsafe {
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            SetBkColor(dc, COLORREF(0));
            SetBkMode(dc, TRANSPARENT);
        }
        Some(DibDc {
            dc,
            bmp,
            old_font,
            old_bmp,
            bits: bits_ptr.cast(),
            w,
            h,
        })
    }

    fn metrics(&self) -> TEXTMETRICW {
        let mut tm = TEXTMETRICW::default();
        unsafe {
            let _ = GetTextMetricsW(self.dc, &mut tm);
        }
        tm
    }

    fn draw_text(&self, x: i32, y: i32, u16s: &[u16]) {
        if !u16s.is_empty() {
            unsafe {
                let _ = TextOutW(self.dc, x, y, u16s);
            }
        }
    }

    /// Downsamples 2× GDI bitmap into a 1× coverage slice (`w1 = w/2, h1 = h/2`) with optical gamma.
    fn downsample(&self, out: &mut [f32], w1: usize, h1: usize, light_on_dark: bool) {
        unsafe {
            let _ = GdiFlush();
        }
        let gamma = if light_on_dark { 0.88 } else { 1.04 };
        let w2 = self.w as usize;
        for y in 0..h1 {
            let y2 = y * 2;
            if y2 + 1 >= self.h as usize {
                break;
            }
            for x in 0..w1 {
                let x2 = x * 2;
                if x2 + 1 >= w2 {
                    break;
                }
                let sum = unsafe {
                    *self.bits.add((y2 * w2 + x2) * 4) as u32
                        + *self.bits.add((y2 * w2 + x2 + 1) * 4) as u32
                        + *self.bits.add(((y2 + 1) * w2 + x2) * 4) as u32
                        + *self.bits.add(((y2 + 1) * w2 + x2 + 1) * 4) as u32
                };
                if sum > 0 {
                    let c = (sum as f32 * (1.0 / 1020.0)).powf(gamma);
                    out[y * w1 + x] = c;
                }
            }
        }
    }
}

impl Drop for DibDc {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.is_invalid() {
                SelectObject(self.dc, self.old_bmp);
                let _ = DeleteObject(self.bmp.into());
            }
            if !self.old_font.is_invalid() {
                SelectObject(self.dc, self.old_font);
            }
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

fn measure_2x(dc: HDC, text: &[u16]) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut sz = SIZE::default();
    if unsafe { GetTextExtentPoint32W(dc, text, &mut sz) }.as_bool() {
        sz.cx
    } else {
        0
    }
}

pub(crate) fn measure_font_dip(text: &str, font_dip: f32, weight: i32, scale: f32) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let font = cached_font_2x(font_dip, weight, scale);
    if font.is_invalid() {
        return 0.0;
    }
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return 0.0;
    }
    let old = unsafe { SelectObject(dc, font.into()) };
    let wide: Vec<u16> = text.encode_utf16().collect();
    let px_2x = measure_2x(dc, &wide);
    unsafe {
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
    }
    px_2x as f32 / (2.0 * scale)
}

/// Width of a line of text in DIPs using the 14px line font, not clamped.
pub fn text_width(text: &str, scale: f32) -> f32 {
    measure_font_dip(text, 14.0, 400, scale)
}

/// Pill width in DIPs that hugs a 36px notice pill: 16 + icon_slot + text + trail_slot + 16.
pub fn pill_width(badge: Badge, text: &str, trail: &str, scale: f32) -> f32 {
    let icon_slot = if badge != Badge::None { 23.0 } else { 0.0 };
    let text_w = measure_font_dip(text, 13.5, 450, scale);
    let trail_slot = if !trail.is_empty() {
        12.0 + measure_font_dip(trail, 13.5, 400, scale)
    } else {
        0.0
    };
    (16.0 + icon_slot + text_w + trail_slot + 16.0).clamp(36.0, MAX_W_DIP)
}

fn baseline_y_2x(dib_h_2x: i32, tm: &TEXTMETRICW, font_dip: f32, scale: f32) -> i32 {
    let em_2x = font_dip * scale * 2.0;
    let ascent = if tm.tmAscent > 0 { tm.tmAscent as f32 } else { em_2x * 0.85 };
    let leading = tm.tmInternalLeading.max(0) as f32;
    let cap_h = (ascent - leading).max(em_2x * 0.65);
    // Optical center of cap/x-height sits slightly above baseline by ~0.46 * cap_h.
    let baseline = dib_h_2x as f32 * 0.5 + cap_h * 0.46;
    (baseline - ascent).round() as i32
}

/// The height and coverage of one line of text, `w1` pixels wide.
fn text_coverage(text: &str, font_dip: f32, weight: i32, w1: usize, light_on_dark: bool, scale: f32) -> Option<(usize, Vec<f32>)> {
    let font = cached_font_2x(font_dip, weight, scale);
    if font.is_invalid() {
        return None;
    }
    let h1 = ((font_dip * 2.1 * scale).ceil() as usize).max(8);
    let dib = DibDc::new(font, (w1 * 2) as i32, (h1 * 2) as i32)?;
    let y_dib = baseline_y_2x(dib.h, &dib.metrics(), font_dip, scale);
    let wide: Vec<u16> = text.encode_utf16().collect();
    dib.draw_text(0, y_dib, &wide);
    let mut cov = vec![0.0f32; w1 * h1];
    dib.downsample(&mut cov, w1, h1, light_on_dark);
    Some((h1, cov))
}

#[allow(clippy::too_many_arguments)]
fn draw_single_text(
    s: &mut Surface,
    text: &str,
    font_dip: f32,
    weight: i32,
    c: Color,
    alpha: f32,
    x0: f32,
    cy: f32,
    max_w: f32,
    left_ramp: f32,
    right_ramp: f32,
    light_on_dark: bool,
    scale: f32,
) {
    if text.is_empty() || alpha <= 0.001 || max_w <= 1.0 {
        return;
    }
    let w1 = (max_w.ceil() as usize).max(1);
    let Some((h1, cov_buf)) = text_coverage(text, font_dip, weight, w1, light_on_dark, scale) else { return };

    let xs = x0.round() as i32;
    let ys = (cy - h1 as f32 * 0.5).round() as i32;
    for j in 0..h1 {
        let row = j * w1;
        for i in 0..w1 {
            let mut cov = cov_buf[row + i];
            if cov <= 0.001 {
                continue;
            }
            let lx = i as f32 + 0.5;
            if left_ramp > 0.5 && lx < left_ramp {
                cov *= (lx / left_ramp).clamp(0.0, 1.0);
            }
            if right_ramp > 0.5 && lx > max_w - right_ramp {
                cov *= ((max_w - lx) / right_ramp).clamp(0.0, 1.0);
            }
            if cov > 0.001 {
                s.solid_global(xs + i as i32, ys + j as i32, c, alpha * cov);
            }
        }
    }
}

/// One line of text as coverage, 0 to 255, so it can be drawn again and again without GDI.
pub(crate) struct TextMask {
    pub w: i32,
    pub h: i32,
    pub cov: Vec<u8>,
}

/// Only as wide as the text, and never wider than `max_w` pixels.
pub(crate) fn rasterize_text_mask(text: &str, font_dip: f32, weight: i32, max_w: f32, light_on_dark: bool, scale: f32) -> TextMask {
    // Two more pixels: a glyph may lean out a little past its width.
    let w = (measure_font_dip(text, font_dip, weight, scale) * scale + 2.0).min(max_w).ceil().max(1.0) as usize;
    match text_coverage(text, font_dip, weight, w, light_on_dark, scale) {
        Some((h, cov)) => TextMask { w: w as i32, h: h as i32, cov: cov.into_iter().map(|c| quant(c) as u8).collect() },
        None => TextMask { w: 0, h: 0, cov: Vec::new() },
    }
}

/// Draws a mask from `x0` on, centered on `cy`, clipped on the right at `max_x` pixels.
#[allow(clippy::too_many_arguments)]
pub(crate) fn blit_text_mask_clipped(px: &mut [u32], fw: i32, fh: i32, mask: &TextMask, x0: f32, cy: f32, max_x: i32, c: Color, alpha: f32) {
    if alpha <= 0.001 || mask.cov.is_empty() {
        return;
    }
    let xs = x0.round() as i32;
    let ys = (cy - mask.h as f32 * 0.5).round() as i32;
    let x_end = (xs + mask.w).min(fw).min(max_x);
    for y in ys.max(0)..(ys + mask.h).min(fh) {
        for x in xs.max(0)..x_end {
            let cov = mask.cov[((y - ys) * mask.w + x - xs) as usize];
            if cov > 0 {
                solid(px, (y * fw + x) as usize, c, alpha * f32::from(cov) * (1.0 / 255.0));
            }
        }
    }
}

/// Draws a mask from `x0` on, centered on `cy`, in pixels.
#[allow(clippy::too_many_arguments)]
pub(crate) fn blit_text_mask(px: &mut [u32], fw: i32, fh: i32, mask: &TextMask, x0: f32, cy: f32, c: Color, alpha: f32) {
    blit_text_mask_clipped(px, fw, fh, mask, x0, cy, fw, c, alpha);
}

#[allow(clippy::too_many_arguments)]
fn draw_line_words(
    s: &mut Surface,
    words: &[WordSpan],
    scroll: f32,
    right_fade_dip: f32,
    working: bool,
    tidy_t: f32,
    x0: f32,
    max_w: f32,
    cy: f32,
    alpha: f32,
    pal: &Palette,
    reduced_motion: bool,
    scale: f32,
) {
    let font = cached_font_2x(14.0, pal.line_weight, scale);
    if font.is_invalid() {
        return;
    }
    let w1 = (max_w.ceil() as usize).max(1);
    let h1 = ((30.0 * scale).ceil() as usize).max(12);
    let Some(dib) = DibDc::new(font, (w1 * 2) as i32, (h1 * 2) as i32) else {
        return;
    };
    let tm = dib.metrics();
    let y_dib = baseline_y_2x(dib.h, &tm, 14.0, scale);
    let scroll_2x = -(scroll.max(0.0) * scale * 2.0).round() as i32;

    // Measure full prefix per word so GDI kerning/spaces match natural layout.
    let mut prefix: Vec<u16> = Vec::new();
    let mut pending_blur: Vec<(i32, Vec<u16>, f32)> = Vec::new();
    let mut drew_settled = false;

    for (idx, span) in words.iter().enumerate() {
        let mut word_start_2x = measure_2x(dib.dc, &prefix);
        if idx > 0 {
            prefix.push(b' ' as u16);
            word_start_2x = measure_2x(dib.dc, &prefix);
        }
        let u16s: Vec<u16> = span.text.encode_utf16().collect();
        let x_2x = scroll_2x + word_start_2x;
        let word_w_2x = measure_2x(dib.dc, &u16s);
        let visible = x_2x + word_w_2x > -16 && x_2x < dib.w + 16;

        let fresh = !working && !reduced_motion && span.age < WORD_REVEAL_S;
        if visible {
            if fresh {
                pending_blur.push((x_2x, u16s.clone(), span.age.max(0.0)));
            } else {
                dib.draw_text(x_2x, y_dib, &u16s);
                drew_settled = true;
            }
        }
        prefix.extend_from_slice(&u16s);
    }

    let mut cov_buf = vec![0.0f32; w1 * h1];
    if drew_settled {
        dib.downsample(&mut cov_buf, w1, h1, pal.light_on_dark);
    }

    // Per-word blur-sharpen reveal for newly arrived words.
    for (x_2x, u16s, age) in pending_blur {
        let p = ease_out_cubic(age / WORD_REVEAL_S);
        let br = (2.0 * (1.0 - p) * scale).round() as usize;
        let pad = (br + 2) as i32;
        let ww_2x = measure_2x(dib.dc, &u16s);
        let lx0 = ((x_2x as f32 * 0.5).floor() as i32 - pad).max(0);
        let lx1 = (((x_2x + ww_2x) as f32 * 0.5).ceil() as i32 + pad).min(w1 as i32);
        if lx1 <= lx0 {
            continue;
        }
        let lw = (lx1 - lx0) as usize;
        if let Some(wdib) = DibDc::new(font, (lw * 2) as i32, (h1 * 2) as i32) {
            wdib.draw_text(x_2x - lx0 * 2, y_dib, &u16s);
            let mut wcov = vec![0.0f32; lw * h1];
            wdib.downsample(&mut wcov, lw, h1, pal.light_on_dark);
            if br > 0 {
                let mut tmp = vec![0.0f32; lw * h1];
                box_blur_f32_1ch(&mut wcov, &mut tmp, lw, h1, br);
                box_blur_f32_1ch(&mut wcov, &mut tmp, lw, h1, br);
            }
            for j in 0..h1 {
                let dst_row = j * w1 + lx0 as usize;
                let src_row = j * lw;
                for i in 0..lw {
                    let v = wcov[src_row + i] * p;
                    if v > 0.001 {
                        let cur = cov_buf[dst_row + i];
                        cov_buf[dst_row + i] = cur + v * (1.0 - cur);
                    }
                }
            }
        }
    }

    let left_ramp = (scroll / 20.0).clamp(0.0, 1.0) * 22.0 * scale;
    let right_ramp = right_fade_dip.max(0.0) * scale;
    let shimmer_on = working && !reduced_motion;
    let phase = (tidy_t / 1.5).rem_euclid(1.0);
    let xs = x0.round() as i32;
    let ys = (cy - h1 as f32 * 0.5).round() as i32;
    let inv_w = 1.0 / max_w.max(1.0);

    for j in 0..h1 {
        let row = j * w1;
        let ly = j as f32 + 0.5;
        for i in 0..w1 {
            let mut cov = cov_buf[row + i];
            if cov <= 0.001 {
                continue;
            }
            let lx = i as f32 + 0.5;
            if left_ramp > 0.5 && lx < left_ramp {
                cov *= (lx / left_ramp).clamp(0.0, 1.0);
            }
            if right_ramp > 0.5 && lx > max_w - right_ramp {
                cov *= ((max_w - lx) / right_ramp).clamp(0.0, 1.0);
            }
            if shimmer_on {
                // 100deg diagonal shimmer band sweeping left->right every 1.5s linear.
                let proj = (lx + ly * 0.1763) * inv_w;
                let u = (2.0 * (1.0 - phase) + proj) / 3.0;
                let d = ((u - 0.50).abs() / 0.12).clamp(0.0, 1.0);
                cov *= 0.60 + 0.40 * smoothstep(d);
            }
            if cov > 0.001 {
                s.solid_global(xs + i as i32, ys + j as i32, pal.text_primary, pal.text_primary_a * alpha * cov);
            }
        }
    }
}

fn blur_frame_bbox(f: &mut Frame, r: usize) {
    let fw = f.w as usize;
    let fh = f.h as usize;
    let (mut x0, mut y0, mut x1, mut y1) = (fw, fh, 0usize, 0usize);
    for y in 0..fh {
        let row = y * fw;
        for x in 0..fw {
            if f.px[row + x] != 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let pad = r * 2;
    let bx0 = x0.saturating_sub(pad);
    let by0 = y0.saturating_sub(pad);
    let bx1 = (x1 + pad).min(fw);
    let by1 = (y1 + pad).min(fh);
    let bw = bx1 - bx0;
    let bh = by1 - by0;
    let mut buf = vec![0.0f32; bw * bh * 4];
    for y in 0..bh {
        let frow = (by0 + y) * fw + bx0;
        let brow = y * bw;
        for x in 0..bw {
            let p = f.px[frow + x];
            let idx = (brow + x) * 4;
            buf[idx] = ((p >> 16) & 255) as f32 * (1.0 / 255.0);
            buf[idx + 1] = ((p >> 8) & 255) as f32 * (1.0 / 255.0);
            buf[idx + 2] = (p & 255) as f32 * (1.0 / 255.0);
            buf[idx + 3] = ((p >> 24) & 255) as f32 * (1.0 / 255.0);
        }
    }
    let mut tmp = vec![0.0f32; buf.len()];
    box_blur_rgba_f32(&mut buf, &mut tmp, bw, bh, r);
    box_blur_rgba_f32(&mut buf, &mut tmp, bw, bh, r);
    for y in 0..bh {
        let frow = (by0 + y) * fw + bx0;
        let brow = y * bw;
        for x in 0..bw {
            let idx = (brow + x) * 4;
            f.px[frow + x] = pack(buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]);
        }
    }
}

/// Scales around the point (ax, ay), then slides and fades the whole picture.
fn transform_frame(f: &mut Frame, motion: Motion, ax: f32, ay: f32, scale: f32) {
    let src = f.px.clone();
    transform_into(&src, &mut f.px, f.w, f.h, motion, ax, ay, scale);
}

/// Like `transform_frame`, from one picture into another of the same size.
#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_into(src: &[u32], dst: &mut [u32], fw: i32, fh: i32, motion: Motion, ax: f32, ay: f32, scale: f32) {
    let inv_s = 1.0 / motion.scale.max(0.05);
    let dy = motion.translate_y * scale;
    let op = motion.opacity.clamp(0.0, 1.0);
    dst.fill(0);

    let sample = |sx: i32, sy: i32| -> u32 {
        if sx < 0 || sy < 0 || sx >= fw || sy >= fh {
            return 0;
        }
        src[(sy * fw + sx) as usize]
    };
    let split = |p: u32| -> (f32, f32, f32, f32) {
        (
            ((p >> 16) & 255) as f32 * (1.0 / 255.0),
            ((p >> 8) & 255) as f32 * (1.0 / 255.0),
            (p & 255) as f32 * (1.0 / 255.0),
            ((p >> 24) & 255) as f32 * (1.0 / 255.0),
        )
    };

    // Most of the picture is one flat color, so the last flat result is nearly always the next one too.
    let mut flat = (0u32, 0u32);
    for y in 0..fh {
        let syf = ay + (y as f32 + 0.5 - ay - dy) * inv_s - 0.5;
        if syf < -1.0 || syf >= fh as f32 {
            continue;
        }
        let sy0 = syf.floor() as i32;
        let fy = syf - sy0 as f32;
        let row = (y * fw) as usize;
        for x in 0..fw {
            let sxf = ax + (x as f32 + 0.5 - ax) * inv_s - 0.5;
            if sxf < -1.0 || sxf >= fw as f32 {
                continue;
            }
            let sx0 = sxf.floor() as i32;
            let fx = sxf - sx0 as f32;
            let p00 = sample(sx0, sy0);
            let p10 = sample(sx0 + 1, sy0);
            let p01 = sample(sx0, sy0 + 1);
            let p11 = sample(sx0 + 1, sy0 + 1);
            if p00 == p10 && p00 == p01 && p00 == p11 {
                if p00 != flat.0 {
                    let (r, g, b, a) = split(p00);
                    flat = (p00, if a * op <= 0.001 { 0 } else { pack(r * op, g * op, b * op, a * op) });
                }
                dst[row + x as usize] = flat.1;
                continue;
            }
            let (p00, p10, p01, p11) = (split(p00), split(p10), split(p01), split(p11));
            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;
            let a = (p00.3 * w00 + p10.3 * w10 + p01.3 * w01 + p11.3 * w11) * op;
            if a <= 0.001 {
                continue;
            }
            let r = (p00.0 * w00 + p10.0 * w10 + p01.0 * w01 + p11.0 * w11) * op;
            let g = (p00.1 * w00 + p10.1 * w10 + p01.1 * w01 + p11.1 * w11) * op;
            let b = (p00.2 * w00 + p10.2 * w10 + p01.2 * w01 + p11.2 * w11) * op;
            dst[row + x as usize] = pack(r, g, b, a);
        }
    }
}

#[cfg(debug_assertions)]
pub fn shots(folder: &str) {
    let dir = std::path::Path::new(folder);
    let _ = std::fs::create_dir_all(dir);

    let short_words = [
        WordSpan { text: "Send", age: 1.0 },
        WordSpan { text: "the", age: 1.0 },
        WordSpan { text: "report", age: 1.0 },
        WordSpan { text: "to", age: 0.14 },
        WordSpan { text: "Maya", age: 0.07 },
    ];
    let long_raw = "we should move the meeting to Thursday afternoon and tell everyone on the team before lunch";
    let long_words: Vec<WordSpan> = long_raw
        .split_whitespace()
        .enumerate()
        .map(|(i, t)| WordSpan { text: t, age: if i == 15 { 0.09 } else { 1.0 } })
        .collect();
    let tidy_words: Vec<WordSpan> = ["Send", "the", "report", "to", "Maya"]
        .into_iter()
        .map(|t| WordSpan { text: t, age: 1.0 })
        .collect();

    let dark = Style::dark();
    let light = Style::light();
    let bg_dark = (28u8, 31u8, 38u8); // #1C1F26
    let bg_light = (220u8, 228u8, 238u8); // #DCE4EE

    let long_scroll = |sc: f32| (text_width(long_raw, sc) - TEXT_ROOM_DIP + 18.0).max(0.0);

    let build_cases = |sc: f32| -> Vec<(&'static str, DrawArgs<'_>, (u8, u8, u8))> {
        let scroll = long_scroll(sc);
        vec![
            (
                "dark_dots",
                DrawArgs {
                    face: Face::Line {
                        words: &[],
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 8.0,
                        meter_bars: [0.0; 5],
                        meter_intro: 1.0,
                        working: false,
                        tidy_t: 0.0,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 44.0,
                    height: 44.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_handsfree",
                DrawArgs {
                    face: Face::Line {
                        words: &[],
                        prompt: "Tap Right Alt to finish",
                        scroll: 0.0,
                        right_fade: 8.0,
                        meter_bars: [0.22, 0.45, 0.72, 0.35, 0.16],
                        meter_intro: 1.0,
                        working: false,
                        tidy_t: 0.0,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_words_short",
                DrawArgs {
                    face: Face::Line {
                        words: &short_words,
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 8.0,
                        meter_bars: [0.35, 0.65, 0.95, 0.50, 0.25],
                        meter_intro: 1.0,
                        working: false,
                        tidy_t: 0.0,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_words_long",
                DrawArgs {
                    face: Face::Line {
                        words: &long_words,
                        prompt: "",
                        scroll,
                        right_fade: 8.0,
                        meter_bars: [0.85, 0.50, 0.78, 0.38, 0.62],
                        meter_intro: 1.0,
                        working: false,
                        tidy_t: 0.0,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_tidy_0.4",
                DrawArgs {
                    face: Face::Line {
                        words: &tidy_words,
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 28.0,
                        meter_bars: [0.4; 5],
                        meter_intro: 1.0,
                        working: true,
                        tidy_t: 0.4,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState { k: 0.95, t: 0.4 },
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_tidy_hover",
                DrawArgs {
                    face: Face::Line {
                        words: &tidy_words,
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 28.0,
                        meter_bars: [0.4; 5],
                        meter_intro: 1.0,
                        working: true,
                        tidy_t: 0.85,
                        stop_hover: 1.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState { k: 1.0, t: 0.85 },
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_tidy_1.6",
                DrawArgs {
                    face: Face::Line {
                        words: &tidy_words,
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 28.0,
                        meter_bars: [0.4; 5],
                        meter_intro: 1.0,
                        working: true,
                        tidy_t: 1.6,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState { k: 1.0, t: 1.6 },
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_done",
                DrawArgs {
                    face: Face::Check { t: 1.0 },
                    transition: None,
                    width: 36.0,
                    height: 36.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_copied",
                DrawArgs {
                    face: Face::Pill {
                        badge: Badge::Ok,
                        text: "Copied",
                        trail: "Ctrl+V to paste",
                    },
                    transition: None,
                    width: pill_width(Badge::Ok, "Copied", "Ctrl+V to paste", sc),
                    height: 36.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_warn",
                DrawArgs {
                    face: Face::Pill {
                        badge: Badge::Warn,
                        text: "No internet",
                        trail: "",
                    },
                    transition: None,
                    width: pill_width(Badge::Warn, "No internet", "", sc),
                    height: 36.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_enter_mid",
                DrawArgs {
                    face: Face::Line {
                        words: &short_words,
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 8.0,
                        meter_bars: [0.35, 0.65, 0.95, 0.50, 0.25],
                        meter_intro: 0.6,
                        working: false,
                        tidy_t: 0.0,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState::default(),
                    motion: Motion {
                        scale: 0.95,
                        translate_y: 5.0,
                        opacity: 0.85,
                        blur_dip: 0.0,
                    },
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "dark_leave_mid",
                DrawArgs {
                    face: Face::Pill {
                        badge: Badge::Ok,
                        text: "Copied",
                        trail: "Ctrl+V to paste",
                    },
                    transition: None,
                    width: pill_width(Badge::Ok, "Copied", "Ctrl+V to paste", sc),
                    height: 36.0,
                    glow: GlowState::default(),
                    motion: Motion {
                        scale: 0.96,
                        translate_y: 0.0,
                        opacity: 0.55,
                        blur_dip: 1.5,
                    },
                    style: dark,
                    scale: sc,
                },
                bg_dark,
            ),
            (
                "light_dots",
                DrawArgs {
                    face: Face::Line {
                        words: &[],
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 8.0,
                        meter_bars: [0.0; 5],
                        meter_intro: 1.0,
                        working: false,
                        tidy_t: 0.0,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 44.0,
                    height: 44.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: light,
                    scale: sc,
                },
                bg_light,
            ),
            (
                "light_words_short",
                DrawArgs {
                    face: Face::Line {
                        words: &short_words,
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 8.0,
                        meter_bars: [0.35, 0.65, 0.95, 0.50, 0.25],
                        meter_intro: 1.0,
                        working: false,
                        tidy_t: 0.0,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: light,
                    scale: sc,
                },
                bg_light,
            ),
            (
                "light_tidy_0.4",
                DrawArgs {
                    face: Face::Line {
                        words: &tidy_words,
                        prompt: "",
                        scroll: 0.0,
                        right_fade: 28.0,
                        meter_bars: [0.4; 5],
                        meter_intro: 1.0,
                        working: true,
                        tidy_t: 0.4,
                        stop_hover: 0.0,
                        stop_pressed: false,
                    },
                    transition: None,
                    width: 400.0,
                    height: 44.0,
                    glow: GlowState { k: 0.95, t: 0.4 },
                    motion: Motion::default(),
                    style: light,
                    scale: sc,
                },
                bg_light,
            ),
            (
                "light_done",
                DrawArgs {
                    face: Face::Check { t: 1.0 },
                    transition: None,
                    width: 36.0,
                    height: 36.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: light,
                    scale: sc,
                },
                bg_light,
            ),
            (
                "light_copied",
                DrawArgs {
                    face: Face::Pill {
                        badge: Badge::Ok,
                        text: "Copied",
                        trail: "Ctrl+V to paste",
                    },
                    transition: None,
                    width: pill_width(Badge::Ok, "Copied", "Ctrl+V to paste", sc),
                    height: 36.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: light,
                    scale: sc,
                },
                bg_light,
            ),
            (
                "light_warn",
                DrawArgs {
                    face: Face::Pill {
                        badge: Badge::Warn,
                        text: "No internet",
                        trail: "",
                    },
                    transition: None,
                    width: pill_width(Badge::Warn, "No internet", "", sc),
                    height: 36.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style: light,
                    scale: sc,
                },
                bg_light,
            ),
        ]
    };

    for (name, args, bg) in build_cases(2.0) {
        let frame = draw(&args);
        let _ = std::fs::write(dir.join(format!("{name}.bmp")), to_bmp(&frame, bg));
    }

    let mut lines = String::new();
    for (name, args, _) in build_cases(1.25) {
        let t0 = std::time::Instant::now();
        for _ in 0..40 {
            let f = draw(&args);
            std::hint::black_box(&f);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0 / 40.0;
        lines.push_str(&format!("{name}: {ms:.3} ms\n"));
    }
    let _ = std::fs::write(dir.join("times.txt"), lines);
    crate::menu::shots(folder);
}

#[cfg(debug_assertions)]
pub(crate) fn to_bmp(f: &Frame, bg: (u8, u8, u8)) -> Vec<u8> {
    let w = f.w;
    let h = f.h;
    let pix = (w as usize) * (h as usize);
    let size = 54 + pix * 4;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&((pix * 4) as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let (br, bgc, bb) = (
        bg.0 as f32 * (1.0 / 255.0),
        bg.1 as f32 * (1.0 / 255.0),
        bg.2 as f32 * (1.0 / 255.0),
    );
    for y in (0..h).rev() {
        for x in 0..w {
            let p = f.px[(y * w + x) as usize];
            let a = ((p >> 24) & 255) as f32 * (1.0 / 255.0);
            let r = ((p >> 16) & 255) as f32 * (1.0 / 255.0);
            let g = ((p >> 8) & 255) as f32 * (1.0 / 255.0);
            let b = (p & 255) as f32 * (1.0 / 255.0);
            let inv = 1.0 - a;
            out.push(quant(b + bb * inv) as u8);
            out.push(quant(g + bgc * inv) as u8);
            out.push(quant(r + br * inv) as u8);
            out.push(255);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_face<'a>(words: &'a [WordSpan<'a>], working: bool) -> Face<'a> {
        Face::Line {
            words,
            prompt: "",
            scroll: 0.0,
            right_fade: if working { 28.0 } else { 8.0 },
            meter_bars: [0.4; 5],
            meter_intro: 1.0,
            working,
            tidy_t: 0.5,
            stop_hover: 0.0,
            stop_pressed: false,
        }
    }

    #[test]
    fn dark_and_light_surfaces_are_solid() {
        for (style, expected) in [(Style::dark(), 48u32), (Style::light(), 255u32)] {
            for scale in [1.0f32, 1.25] {
                let f = draw(&DrawArgs {
                    face: Face::Pill { badge: Badge::None, text: "", trail: "" },
                    transition: None,
                    width: 200.0,
                    height: 36.0,
                    glow: GlowState::default(),
                    motion: Motion::default(),
                    style,
                    scale,
                });
                let cy = (f.h as f32 - (BOTTOM_PAD_DIP + 18.0) * scale) as i32;
                let c = f.px[(f.w / 2 + f.w * cy) as usize];
                assert_eq!(c >> 24, 255);
                assert_eq!((c >> 16) & 255, expected);
                assert_eq!((c >> 8) & 255, expected);
                assert_eq!(c & 255, expected);
            }
        }
    }

    #[test]
    fn corners_are_transparent() {
        let words = [WordSpan { text: "Hello", age: 1.0 }];
        for style in [Style::dark(), Style::light()] {
            for scale in [1.0f32, 1.25, 2.0] {
                for glow_k in [0.0f32, 1.0] {
                    let f = draw(&DrawArgs {
                        face: line_face(&words, glow_k > 0.0),
                        transition: None,
                        width: 400.0,
                        height: 44.0,
                        glow: GlowState { k: glow_k, t: 0.5 },
                        motion: Motion::default(),
                        style,
                        scale,
                    });
                    for i in [0, f.w - 1, (f.h - 1) * f.w, f.h * f.w - 1] {
                        let a = f.px[i as usize] >> 24;
                        assert!(a <= 3, "corner {i} scale {scale} alpha {a}");
                    }
                }
            }
        }
    }

    #[test]
    fn premultiplied_everywhere() {
        let words = [
            WordSpan { text: "Hello", age: 1.0 },
            WordSpan { text: "world", age: 0.08 },
        ];
        let old = line_face(&words, false);
        let faces = [
            line_face(&words, false),
            line_face(&words, true),
            Face::Check { t: 0.15 },
            Face::Pill { badge: Badge::Ok, text: "Copied", trail: "Ctrl+V to paste" },
            Face::Pill { badge: Badge::Warn, text: "No internet", trail: "" },
        ];
        for style in [Style::dark(), Style::light()] {
            for face in faces {
                for tr in [None, Some(Transition { old, t: 0.12 })] {
                    let f = draw(&DrawArgs {
                        face,
                        transition: tr,
                        width: 320.0,
                        height: 44.0,
                        glow: GlowState { k: 0.8, t: 0.7 },
                        motion: Motion {
                            scale: 0.96,
                            translate_y: 2.0,
                            opacity: 0.85,
                            blur_dip: 1.0,
                        },
                        style,
                        scale: 1.25,
                    });
                    assert_eq!(f.px.len(), (f.w * f.h) as usize);
                    for &p in &f.px {
                        let a = (p >> 24) & 255;
                        let r = (p >> 16) & 255;
                        let g = (p >> 8) & 255;
                        let b = p & 255;
                        assert!(r <= a && g <= a && b <= a, "r={r} g={g} b={b} a={a}");
                    }
                }
            }
        }
    }

    #[test]
    fn long_and_unicode_text_do_not_panic() {
        let long_s = "very_long_word ".repeat(300);
        let long_words: Vec<WordSpan> = long_s
            .split_whitespace()
            .take(120)
            .map(|t| WordSpan { text: t, age: 1.0 })
            .collect();
        let f = draw(&DrawArgs {
            face: line_face(&long_words, true),
            transition: None,
            width: 400.0,
            height: 44.0,
            glow: GlowState { k: 1.0, t: 0.4 },
            motion: Motion::default(),
            style: Style::dark(),
            scale: 1.25,
        });
        assert!(f.w > 0 && f.h > 0);

        let uni = [
            WordSpan { text: "Привет", age: 1.0 },
            WordSpan { text: "😀🎉", age: 0.05 },
        ];
        let f = draw(&DrawArgs {
            face: line_face(&uni, false),
            transition: None,
            width: 300.0,
            height: 44.0,
            glow: GlowState::default(),
            motion: Motion::default(),
            style: Style::light(),
            scale: 1.25,
        });
        assert_eq!(f.px.len(), (f.w * f.h) as usize);
    }

    #[test]
    fn pill_width_hugs_content_and_clamps() {
        assert_eq!(pill_width(Badge::None, "", "", 1.0), 36.0);
        let w = pill_width(Badge::Ok, "Copied", "Ctrl+V to paste", 1.0);
        assert!(w > 120.0 && w < 300.0, "w={w}");
        let w_warn = pill_width(Badge::Warn, "No internet", "", 1.0);
        assert!(w_warn > 80.0 && w_warn < 200.0, "w_warn={w_warn}");
        assert_eq!(pill_width(Badge::Warn, &"long ".repeat(200), "", 1.25), MAX_W_DIP);
    }

    #[test]
    fn done_check_draws_in() {
        let count_bright = |f: &Frame, scale: f32| {
            let cx = f.w / 2;
            let cy = (f.h as f32 - (BOTTOM_PAD_DIP + 18.0) * scale) as i32;
            let r = (7.0 * scale).ceil() as i32;
            let mut n = 0;
            for y in (cy - r).max(0)..(cy + r).min(f.h) {
                for x in (cx - r).max(0)..(cx + r).min(f.w) {
                    let p = f.px[(y * f.w + x) as usize];
                    if ((p >> 16) & 255) > 150 {
                        n += 1;
                    }
                }
            }
            n
        };
        for scale in [1.0f32, 1.25, 2.0] {
            let start = draw(&DrawArgs {
                face: Face::Check { t: 0.0 },
                transition: None,
                width: 36.0,
                height: 36.0,
                glow: GlowState::default(),
                motion: Motion::default(),
                style: Style::dark(),
                scale,
            });
            assert_eq!(count_bright(&start, scale), 0);
            let end = draw(&DrawArgs {
                face: Face::Check { t: 1.0 },
                transition: None,
                width: 36.0,
                height: 36.0,
                glow: GlowState::default(),
                motion: Motion::default(),
                style: Style::dark(),
                scale,
            });
            assert!(count_bright(&end, scale) > 0);
        }
    }

    #[test]
    fn tidy_glow_is_visible_and_fades_at_bottom() {
        let words = [WordSpan { text: "Test", age: 1.0 }];
        let scale = 1.25f32;
        let off = draw(&DrawArgs {
            face: line_face(&words, false),
            transition: None,
            width: 400.0,
            height: 44.0,
            glow: GlowState::default(),
            motion: Motion::default(),
            style: Style::dark(),
            scale,
        });
        let on = draw(&DrawArgs {
            face: line_face(&words, true),
            transition: None,
            width: 400.0,
            height: 44.0,
            glow: GlowState { k: 1.0, t: 0.6 },
            motion: Motion::default(),
            style: Style::dark(),
            scale,
        });
        let mut diff_px = 0;
        let top_probe = (on.h as f32 - (BOTTOM_PAD_DIP + 54.0) * scale) as i32;
        for x in 60..(on.w - 60) {
            let idx = (top_probe * on.w + x) as usize;
            if on.px[idx] != off.px[idx] {
                diff_px += 1;
            }
        }
        assert!(diff_px > 40, "expected visible aura above pill, got {diff_px}");

        // Bottom edge row must stay transparent (glow faded cleanly above taskbar edge).
        let bottom_row = (on.h - 1) as usize * on.w as usize;
        for x in 0..on.w as usize {
            assert_eq!(on.px[bottom_row + x] >> 24, 0, "bottom edge not clean at x={x}");
        }
    }
}
