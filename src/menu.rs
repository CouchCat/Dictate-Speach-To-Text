//! The tray menu: a small layered window drawn with the same tools and colors as the dictation bar.
//! It runs on the waiter's own message loop, so the dictation keys keep working while it is open.
use crate::bar::{
    self, blit_text_mask, blit_text_mask_clipped, clip_box, ease_out_cubic, falloff, lerp, lerp_color,
    measure_font_dip, rasterize_text_mask, seg_dist, solid, Color, Frame, Motion, Style, TextMask, BAR_PROFILE,
    SHADOW_RGB,
};
use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// Sizes in DIP, measured from the top left of the card.
const MARGIN: f32 = 28.0;
const CARD_W: f32 = 256.0;
const CARD_H: f32 = 254.0;
const CARD_R: f32 = 14.0;
const HEADER_H: f32 = 40.0;
const ROW_X: f32 = 6.0;
const ROW_H: f32 = 36.0;
const ROW_R: f32 = 8.0;
const ROW_TOP: [f32; 5] = [46.0, 84.0, 122.0, 167.0, 212.0];
const DIVIDERS: [f32; 3] = [HEADER_H, 162.0, 207.0];
const ICON_CX: f32 = 23.5;
const LABEL_X: f32 = 41.0;
const RIGHT_X: f32 = 240.0;
const SCREEN_INSET: f32 = 8.0;

const ENTER_S: f32 = 0.16;
const EXIT_S: f32 = 0.10;
const HOVER_S: f32 = 0.09;
const SWITCH_S: f32 = 0.15;
/// The tray click that closes the menu also ends in a button-up, which must not open it again.
const REOPEN_AFTER: Duration = Duration::from_millis(180);

const WHITE: Color = (1.0, 1.0, 1.0);
const BLACK: Color = (0.0, 0.0, 0.0);
const TERRACOTTA: Color = (217.0 / 255.0, 119.0 / 255.0, 87.0 / 255.0);

/// Half the width of an icon stroke, in DIP.
const PEN: f32 = 0.625;

const TIMER: usize = 1;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Item {
    Cleanup,
    RightAlt,
    Words,
    Startup,
    Quit,
}

const ITEMS: [(Item, &str); 5] = [
    (Item::Cleanup, "Clean up dictation"),
    (Item::RightAlt, "Right Alt too"),
    (Item::Words, "Words to recognize..."),
    (Item::Startup, "Start with Windows"),
    (Item::Quit, "Quit"),
];

#[derive(Clone, Copy)]
pub struct State {
    pub cleanup: bool,
    pub right_alt: bool,
    pub startup: bool,
    pub word_count: usize,
}

impl State {
    fn switches(&self) -> [bool; 5] {
        [self.cleanup, self.right_alt, false, self.startup, false]
    }
}

/// What the menu can ask of its owner. None of these run while the menu's state is borrowed.
#[derive(Clone, Copy)]
pub struct Actions {
    /// Saves a switch and returns what is saved now, so the menu never shows a change that failed.
    pub set: fn(Item, bool) -> bool,
    pub words: fn(),
    pub quit: fn(HWND),
    /// The window and its memory are gone.
    pub closed: fn(),
}

thread_local! {
    static MENU: RefCell<Option<Menu>> = const { RefCell::new(None) };
    static CLOSED_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

// --- Drawing ---

/// Everything one picture of the menu depends on. Amounts run from 0 to 1.
struct View {
    lit: [f32; 5],
    pressed: [f32; 5],
    on: [f32; 5],
    focus: Option<usize>,
    motion: Motion,
    /// The canvas point the menu grows out of.
    anchor: (f32, f32),
    style: Style,
    scale: f32,
}

/// Where to draw: the pixels of a `Frame`, or the window's own.
struct Buf<'a> {
    w: i32,
    h: i32,
    px: &'a mut [u32],
}

fn buf(f: &mut Frame) -> Buf<'_> {
    Buf { w: f.w, h: f.h, px: &mut f.px }
}

/// A text ready to draw, and its width in pixels.
struct Label {
    mask: TextMask,
    w: f32,
}

/// Every text that is drawn again on each frame. Made once per open, so no font has to stay around.
struct Labels {
    key: Label,
    alt: Label,
    rows: [Label; 5],
    count: Option<Label>,
}

impl Labels {
    fn new(style: Style, scale: f32, word_count: usize) -> Labels {
        let pal = style.palette();
        let label = |text: &str, font_dip: f32, weight: i32| Label {
            mask: rasterize_text_mask(text, font_dip, weight, 160.0 * scale, pal.light_on_dark, scale),
            w: measure_font_dip(text, font_dip, weight, scale) * scale,
        };
        Labels {
            key: label("Right Ctrl", 10.5, 450),
            alt: label(" · Alt", 10.5, 450),
            rows: ITEMS.map(|(_, text)| label(text, 13.5, pal.control_weight)),
            count: (word_count > 0).then(|| label(&word_count.to_string(), 12.0, 400)),
        }
    }
}

/// Margin, card width and card height in whole pixels, so the card edges stay crisp at any scale.
fn card_px(scale: f32) -> (i32, i32, i32) {
    let px = |dip: f32| (dip * scale).round() as i32;
    (px(MARGIN), px(CARD_W), px(CARD_H))
}

#[derive(Clone, Copy)]
struct Rect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    r: f32,
}

impl Rect {
    fn sdf(&self, x: f32, y: f32) -> f32 {
        let qx = (x - (self.x0 + self.x1) * 0.5).abs() - (self.x1 - self.x0) * 0.5 + self.r;
        let qy = (y - (self.y0 + self.y1) * 0.5).abs() - (self.y1 - self.y0) * 0.5 + self.r;
        let (ox, oy) = (qx.max(0.0), qy.max(0.0));
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - self.r
    }

    fn grow(&self, by: f32) -> Rect {
        Rect { x0: self.x0 - by, y0: self.y0 - by, x1: self.x1 + by, y1: self.y1 + by, r: self.r + by }
    }

    fn circle(cx: f32, cy: f32, r: f32) -> Rect {
        Rect { x0: cx - r, y0: cy - r, x1: cx + r, y1: cy + r, r }
    }
}

#[inline]
fn cover(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// Paints color `c` inside `area`, with the alpha `alpha(x, y)` gives for each pixel center.
fn paint(f: &mut Buf, area: Rect, c: Color, alpha: impl Fn(f32, f32) -> f32) {
    let (x0, y0, x1, y1) = clip_box(area.x0 - 1.0, area.y0 - 1.0, area.x1 + 1.0, area.y1 + 1.0, f.w, f.h);
    for y in y0..y1 {
        for x in x0..x1 {
            solid(f.px, (y * f.w + x) as usize, c, alpha(x as f32 + 0.5, y as f32 + 0.5));
        }
    }
}

fn fill(f: &mut Buf, r: Rect, c: Color, a: f32) {
    if a > 0.0 {
        paint(f, r, c, |x, y| a * cover(r.sdf(x, y)));
    }
}

/// A line `width` thick just inside the edge of `r`.
fn outline(f: &mut Buf, r: Rect, width: f32, c: Color, a: f32) {
    if a > 0.0 {
        paint(f, r, c, |x, y| {
            let d = r.sdf(x, y);
            a * (cover(d) - cover(d + width))
        });
    }
}

/// How far a point is from the ink of an icon, in DIP, below 0 inside. Icons fill a 15 DIP box around (0, 0).
/// Mirrored halves are only worked out once, with `abs`.
fn icon_sdf(item: Item, lx: f32, ly: f32) -> f32 {
    let (ax, ay) = (lx.abs(), ly.abs());
    let line = match item {
        // Four-point sparkle: each side is an arc of a circle around (C, C) from tip to tip.
        Item::Cleanup => {
            const TIP: f32 = 6.8;
            const C: f32 = 8.0;
            // The circle goes through the tips: the root of (C - TIP)^2 + C^2.
            const R: f32 = 8.0895;
            let (x, y) = (ax.max(ay) - C, ax.min(ay) - C);
            if x * C <= y * (C - TIP) {
                ((x * x + y * y).sqrt() - R).abs()
            } else {
                let (x, y) = (x + C - TIP, y + C);
                (x * x + y * y).sqrt()
            }
        }
        // A key with an A on it.
        Item::RightAlt => Rect { r: 3.0, ..Rect::circle(0.0, 0.0, 6.4) }
            .sdf(lx, ly)
            .abs()
            .min(seg_dist(ax, ly, 0.0, -3.0, 2.4, 3.0))
            .min(seg_dist(ax, ly, 0.0, 1.0, 1.6, 1.0)),
        Item::Words => [(-4.0, 6.2), (0.0, 6.2), (4.0, 3.5)]
            .into_iter()
            .map(|(y, end)| seg_dist(lx, ly, -6.0, y, -5.8, y).min(seg_dist(lx, ly, -2.5, y, end, y)))
            .fold(f32::MAX, f32::min),
        Item::Startup => ((lx * lx + ly * ly).sqrt() - 6.4)
            .abs()
            .min(seg_dist(lx, ly, 0.0, 3.0, 0.0, -3.0))
            .min(seg_dist(ax, ly, 0.0, -3.0, 2.5, -0.5)),
        // An open door and an arrow out of it.
        Item::Quit => {
            let (cx, cy) = (lx + 4.2, ay - 4.0);
            let door = if cx < 0.0 && cy > 0.0 {
                ((cx * cx + cy * cy).sqrt() - 2.0).abs()
            } else {
                seg_dist(lx, ay, -4.2, 6.0, -1.0, 6.0).min(seg_dist(lx, ay, -6.2, 0.0, -6.2, 4.0))
            };
            door.min(seg_dist(lx, ly, -2.0, 0.0, 6.4, 0.0)).min(seg_dist(lx, ay, 6.4, 0.0, 3.4, 3.0))
        }
    };
    line - PEN
}

fn chevron_sdf(lx: f32, ly: f32) -> f32 {
    seg_dist(lx, ly.abs(), 1.8, 0.0, -1.6, 3.4) - PEN
}

/// Inks a shape given in DIP around (cx, cy).
fn stroke_sdf(f: &mut Buf, sdf: impl Fn(f32, f32) -> f32, cx: f32, cy: f32, c: Color, a: f32, scale: f32) {
    // On a pixel center straight strokes stay sharp.
    let (cx, cy) = (cx.floor() + 0.5, cy.floor() + 0.5);
    paint(f, Rect::circle(cx, cy, 8.0 * scale), c, |x, y| a * cover(sdf((x - cx) / scale, (y - cy) / scale) * scale));
}

fn text(f: &mut Buf, label: &Label, x: f32, cy: f32, c: Color, a: f32) {
    blit_text_mask(f.px, f.w, f.h, &label.mask, x, cy, c, a);
}

/// Card, shadow, brand and dividers: everything that does not move.
fn draw_card(f: &mut Buf, style: Style, scale: f32) {
    let pal = style.palette();
    let (m, w, h) = card_px(scale);
    let card = Rect { x0: m as f32, y0: m as f32, x1: (m + w) as f32, y1: (m + h) as f32, r: CARD_R * scale };
    let (fw, fh) = (f.w as f32, f.h as f32);
    let (in_x0, in_x1) = (card.x0 + card.r, card.x1 - card.r);
    let (in_y0, in_y1) = (card.y0 + card.r, card.y1 - card.r);
    let in_core = |x: f32, y: f32| x > in_x0 && x < in_x1 && y > in_y0 && y < in_y1;
    for (off, rad, alpha) in [(8.0 * scale, 24.0 * scale, 0.16f32), (2.0 * scale, 4.0 * scale, 0.08)] {
        let bounds = Rect {
            x0: card.x0 - rad,
            y0: card.y0 - rad + off,
            x1: card.x1 + rad,
            y1: card.y1 + rad + off,
            r: 0.0,
        };
        paint(f, bounds, SHADOW_RGB, |x, y| {
            // Under the solid card nobody sees it.
            if in_core(x, y) || card.sdf(x, y) < -1.0 {
                return 0.0;
            }
            // The shadow is gone before the canvas ends, so its edge can never show.
            let edge = x.min(y).min(fw - x).min(fh - y) - 0.5;
            alpha * falloff(card.sdf(x, y - off), rad) * (edge / (8.0 * scale)).clamp(0.0, 1.0)
        });
    }
    let surf = 0xFF00_0000
        | ((((pal.surface.0.clamp(0.0, 1.0) * 255.0 + 0.5) as u32) & 255) << 16)
        | ((((pal.surface.1.clamp(0.0, 1.0) * 255.0 + 0.5) as u32) & 255) << 8)
        | (((pal.surface.2.clamp(0.0, 1.0) * 255.0 + 0.5) as u32) & 255);
    let (fx0, fy0, fx1, fy1) = clip_box(card.x0 - 1.0, card.y0 - 1.0, card.x1 + 1.0, card.y1 + 1.0, f.w, f.h);
    for y in fy0..fy1 {
        let py = y as f32 + 0.5;
        let row = (y * f.w) as usize;
        let in_v = py > in_y0 && py < in_y1;
        let in_top_bot = py > card.y0 + 1.0 && py < card.y1 - 1.0;
        for x in fx0..fx1 {
            let px = x as f32 + 0.5;
            if (in_v && px > card.x0 + 1.0 && px < card.x1 - 1.0) || (in_top_bot && px > in_x0 && px < in_x1) {
                f.px[row + x as usize] = surf;
            } else {
                solid(&mut f.px, row + x as usize, pal.surface, cover(card.sdf(px, py)));
            }
        }
    }
    if pal.light_on_dark && !style.high_contrast {
        paint(f, Rect { y1: card.y0 + card.r, ..card }, WHITE, |x, y| {
            let d = card.sdf(x, y);
            let up = ((card.y0 + card.r - y) / card.r).clamp(0.0, 1.0);
            0.045 * up * (cover(d) - cover(d + scale))
        });
    }
    // Just outside the card, like the ring of the bar.
    paint(f, card.grow(scale), pal.ring, |x, y| {
        if in_core(x, y) {
            return 0.0;
        }
        let d = card.sdf(x, y);
        pal.ring_a * (cover(d - scale) - cover(d))
    });

    let line_a = match (style.high_contrast, pal.light_on_dark) {
        (true, _) => pal.ring_a,
        (false, true) => 0.08,
        (false, false) => 0.07,
    };
    let inset = (12.0 * scale).round();
    for top in DIVIDERS {
        let y0 = card.y0 + (top * scale).round();
        let line = Rect { x0: card.x0 + inset, y0, x1: card.x1 - inset, y1: y0 + scale.round().max(1.0), r: 0.0 };
        fill(f, line, pal.ring, line_a);
    }

    let cy = card.y0 + HEADER_H * 0.5 * scale;
    for (i, part) in BAR_PROFILE.iter().enumerate() {
        let cx = card.x0 + (ICON_CX + (i as f32 - 2.0) * 3.0) * scale;
        let half = 7.0 * part * scale;
        let bar = Rect { x0: cx - 0.8 * scale, y0: cy - half, x1: cx + 0.8 * scale, y1: cy + half, r: 0.8 * scale };
        fill(f, bar, pal.text_primary, pal.text_primary_a);
    }
    let x = card.x0 + LABEL_X * scale;
    let (c, a) = (pal.text_primary, pal.text_primary_a);
    let name = rasterize_text_mask("Dictate", 13.5, 600, 80.0 * scale, pal.light_on_dark, scale);
    blit_text_mask(f.px, f.w, f.h, &name, x, cy, c, a);
}

/// "Right Ctrl", growing to "Right Ctrl · Alt" as `alt` goes to 1.
fn draw_shortcut(f: &mut Buf, labels: &Labels, alt: f32, style: Style, scale: f32) {
    let pal = style.palette();
    let m = card_px(scale).0 as f32;
    let x1 = m + RIGHT_X * scale;
    let x0 = x1 - labels.key.w - labels.alt.w * alt - 16.0 * scale;
    let cy = m + HEADER_H * 0.5 * scale;
    fill(f, Rect { x0, y0: cy - 10.0 * scale, x1, y1: cy + 10.0 * scale, r: 10.0 * scale }, pal.fill_field, pal.fill_field_a);
    let (c, a, x) = (pal.text_secondary, pal.text_secondary_a, x0 + 8.0 * scale);
    text(f, &labels.key, x, cy, c, a);
    blit_text_mask_clipped(f.px, f.w, f.h, &labels.alt.mask, x + labels.key.w, cy, (x1 - 6.0 * scale).round() as i32, c, a * alt);
}

fn draw_switch(f: &mut Buf, right: f32, cy: f32, on: f32, style: Style, scale: f32) {
    let pal = style.palette();
    let track = Rect { x0: right - 32.0 * scale, y0: cy - 9.0 * scale, x1: right, y1: cy + 9.0 * scale, r: 9.0 * scale };
    let cx = lerp(track.x0, track.x1 - 18.0 * scale, on) + 9.0 * scale;
    let thumb = Rect::circle(cx, cy, 7.0 * scale);
    if style.high_contrast {
        fill(f, track, pal.text_primary, on);
        outline(f, track, 1.25 * scale, pal.text_primary, 1.0);
        fill(f, thumb.grow(-scale), lerp_color(pal.text_primary, pal.surface, on), 1.0);
        return;
    }
    let (off, off_a) = if pal.light_on_dark { (WHITE, 0.16) } else { (BLACK, 0.14) };
    fill(f, track, lerp_color(off, TERRACOTTA, on), lerp(off_a, 1.0, on));
    let shade = Rect::circle(cx, cy + 0.75 * scale, 7.0 * scale);
    paint(f, shade.grow(2.0 * scale), BLACK, |x, y| 0.20 * falloff(shade.sdf(x, y), 2.0 * scale) * cover(track.sdf(x, y)));
    fill(f, thumb, WHITE, 1.0);
}

fn row_rect(i: usize, scale: f32) -> Rect {
    let m = card_px(scale).0 as f32;
    let px = |dip: f32| m + (dip * scale).round();
    Rect {
        x0: px(ROW_X),
        y0: px(ROW_TOP[i]),
        x1: px(CARD_W - ROW_X),
        y1: px(ROW_TOP[i] + ROW_H),
        r: ROW_R * scale,
    }
}

fn draw_row(f: &mut Buf, v: &View, labels: &Labels, i: usize) {
    let item = ITEMS[i].0;
    let (scale, pal, hc) = (v.scale, v.style.palette(), v.style.high_contrast);
    let dark = pal.light_on_dark;
    let row = row_rect(i, scale);
    let (cy, left) = ((row.y0 + row.y1) * 0.5, card_px(scale).0 as f32);
    let (lit, pressed) = (v.lit[i], v.pressed[i]);

    let (rest_a, lit_a) = match (hc, dark) {
        (true, _) => (0.90, 1.0),
        (false, true) => (0.65, 0.93),
        (false, false) => (0.58, 0.90),
    };
    let mut ink = pal.text_primary;
    let mut ink_a = pal.text_primary_a;
    let icon_a = lerp(rest_a, lit_a, lit);
    if item == Item::Quit {
        let (red, wash, wash_a) = if dark {
            ((240.0 / 255.0, 113.0 / 255.0, 103.0 / 255.0), (235.0 / 255.0, 87.0 / 255.0, 87.0 / 255.0), 0.14)
        } else {
            ((201.0 / 255.0, 59.0 / 255.0, 59.0 / 255.0), (217.0 / 255.0, 56.0 / 255.0, 56.0 / 255.0), 0.10)
        };
        ink = lerp_color(ink, red, lit);
        ink_a = lerp(ink_a, 1.0, lit);
        fill(f, row, wash, wash_a * lit * lerp(1.0, 1.6, pressed));
    } else {
        fill(f, row, lerp_color(pal.fill_field, pal.fill_pressed, pressed), lerp(pal.fill_field_a, pal.fill_pressed_a, pressed) * lit);
    }
    if v.focus == Some(i) {
        outline(f, row, 1.25 * scale, ink, if hc { 1.0 } else { 0.55 } * lit);
    }

    stroke_sdf(f, |x, y| icon_sdf(item, x, y), left + ICON_CX * scale, cy, ink, icon_a, scale);
    let (x, right) = (left + LABEL_X * scale, left + RIGHT_X * scale);
    text(f, &labels.rows[i], x, cy, ink, ink_a);

    match item {
        Item::Words => {
            stroke_sdf(f, chevron_sdf, right - 4.0 * scale, cy, ink, icon_a, scale);
            if let Some(count) = &labels.count {
                text(f, count, right - 14.0 * scale - count.w, cy, pal.text_secondary, pal.text_secondary_a);
            }
        }
        Item::Quit => {}
        _ => draw_switch(f, right, cy, v.on[i], v.style, scale),
    }
}

fn blank(scale: f32) -> Frame {
    let (m, w, h) = card_px(scale);
    let (w, h) = (w + 2 * m, h + 2 * m);
    Frame { w, h, px: vec![0; (w * h) as usize] }
}

fn still_card(style: Style, scale: f32) -> Frame {
    let mut f = blank(scale);
    draw_card(&mut buf(&mut f), style, scale);
    f
}

/// The whole menu at rest, on top of `card` from `still_card`.
fn draw_menu(f: &mut Buf, v: &View, labels: &Labels, card: &Frame) {
    f.px.copy_from_slice(&card.px);
    draw_shortcut(f, labels, v.on[1], v.style, v.scale);
    for i in 0..ITEMS.len() {
        draw_row(f, v, labels, i);
    }
}

// --- Where things are ---

/// The row at a point of the window. Two rows of a group share the gap between them.
fn hit(x: i32, y: i32, scale: f32) -> Option<usize> {
    let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
    (0..ITEMS.len()).find(|&i| {
        let r = row_rect(i, scale);
        x >= r.x0 && x < r.x1 && y >= r.y0 - scale && y < r.y1 + scale
    })
}

fn on_card(x: i32, y: i32, scale: f32) -> bool {
    let (m, w, h) = card_px(scale);
    (m..m + w).contains(&x) && (m..m + h).contains(&y)
}

fn next_row(from: Option<usize>, forward: bool) -> usize {
    let n = ITEMS.len();
    match (from, forward) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
    }
}

struct Place {
    /// Top left of the window on the screen, shadow margin included.
    x: i32,
    y: i32,
    above: bool,
    anchor: (f32, f32),
}

/// Above the cursor in the lower half of the screen, below it otherwise, always inside the work area.
fn place(pt: POINT, work: RECT, scale: f32) -> Place {
    let (m, w, h) = card_px(scale);
    let inset = (SCREEN_INSET * scale).round() as i32;
    let above = pt.y >= work.top + (work.bottom - work.top) / 2;
    let fit = |want: i32, lo: i32, hi: i32| want.min(hi).max(lo);
    let x = fit(pt.x - w / 2, work.left + inset, work.right - inset - w);
    let want = if above { pt.y - inset - h } else { pt.y + inset };
    let y = fit(want, work.top + inset, work.bottom - inset - h);
    let anchor = ((m + (pt.x - x).clamp(0, w)) as f32, (if above { m + h } else { m }) as f32);
    Place { x: x - m, y: y - m, above, anchor }
}

// --- The window ---

/// The picture memory Windows reads the menu from. Freed when the menu closes.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u32,
    w: i32,
    h: i32,
}

impl Canvas {
    fn new(w: i32, h: i32) -> Option<Canvas> {
        if w <= 0 || h <= 0 {
            return None;
        }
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
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if pixels.is_null() {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap.into());
            Some(Canvas { dc, bitmap, old, pixels: pixels.cast(), w, h })
        }
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        // The bitmap holds w * h pixels and lives as long as `self`; only `present` lets GDI read them.
        unsafe { std::slice::from_raw_parts_mut(self.pixels, (self.w * self.h) as usize) }
    }

    fn present(&self, window: HWND) {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = SIZE { cx: self.w, cy: self.h };
        unsafe {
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
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// A value on its way somewhere. A new goal starts from wherever it is now.
#[derive(Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    secs: f32,
}

impl Tween {
    fn at(v: f32, now: Instant) -> Tween {
        Tween { from: v, to: v, start: now, secs: 0.0 }
    }

    fn go(&mut self, to: f32, secs: f32, now: Instant) {
        if to != self.to {
            *self = Tween { from: self.value(now), to, start: now, secs };
        }
    }

    fn moving(&self, now: Instant) -> bool {
        (now - self.start).as_secs_f32() < self.secs
    }

    fn value(&self, now: Instant) -> f32 {
        if !self.moving(now) {
            return self.to;
        }
        lerp(self.from, self.to, ease_out_cubic((now - self.start).as_secs_f32() / self.secs))
    }
}

/// Lit, pressed and on for each row, and the row in focus.
type Amounts = ([[f32; 5]; 3], Option<usize>);

struct Menu {
    window: HWND,
    owner: HWND,
    actions: Actions,
    canvas: Canvas,
    card: Frame,
    labels: Labels,
    /// Only while opening or closing: the picture that is moved around, and the amounts it was drawn with.
    motion_buf: Option<(Amounts, Frame)>,
    style: Style,
    scale: f32,
    anchor: (f32, f32),
    /// Where the menu slides in from, in DIP.
    slide: f32,
    on: [bool; 5],
    hover: Option<usize>,
    /// Only set by the keyboard.
    focus: Option<usize>,
    pressed: Option<usize>,
    lit_t: [Tween; 5],
    pressed_t: [Tween; 5],
    on_t: [Tween; 5],
    enter: Tween,
    exit: Tween,
    closing: bool,
    ticking: bool,
    tracking_mouse: bool,
    mouse: Option<(i32, i32)>,
}

impl Menu {
    fn view(&self, now: Instant) -> View {
        let enter = self.enter.value(now);
        View {
            lit: self.lit_t.map(|t| t.value(now)),
            pressed: self.pressed_t.map(|t| t.value(now)),
            on: self.on_t.map(|t| t.value(now)),
            focus: self.focus,
            motion: Motion {
                scale: lerp(0.95, 1.0, enter),
                translate_y: lerp(self.slide, 0.0, enter),
                opacity: enter * (1.0 - self.exit.value(now)),
                blur_dip: 0.0,
            },
            anchor: self.anchor,
            style: self.style,
            scale: self.scale,
        }
    }

    fn draw(&mut self, v: &View) {
        let (w, h, m) = (self.canvas.w, self.canvas.h, v.motion);
        if m.scale == 1.0 && m.translate_y == 0.0 && m.opacity >= 0.999 {
            self.motion_buf = None;
            draw_menu(&mut Buf { w, h, px: self.canvas.pixels_mut() }, v, &self.labels, &self.card);
            return;
        }
        if m.opacity <= 0.001 {
            self.canvas.pixels_mut().fill(0);
            return;
        }
        // Opening and closing move the same picture around, so it is only drawn again when it changes.
        let amounts = ([v.lit, v.pressed, v.on], v.focus);
        let (drawn, menu) = self.motion_buf.get_or_insert_with(|| (([[-1.0; 5]; 3], None), blank(v.scale)));
        if *drawn != amounts {
            draw_menu(&mut buf(menu), v, &self.labels, &self.card);
            *drawn = amounts;
        }
        bar::transform_into(&menu.px, self.canvas.pixels_mut(), w, h, m, v.anchor.0, v.anchor.1, v.scale);
    }

    /// Draws the state as it is now. The timer only runs while something still moves.
    fn refresh(&mut self) {
        let now = Instant::now();
        let secs = |s: f32| if self.style.reduced_motion { 0.0 } else { s };
        for i in 0..ITEMS.len() {
            let here = Some(i);
            let lit = self.hover == here || self.focus == here;
            let pressed = self.pressed == here && self.hover == here;
            self.lit_t[i].go(f32::from(lit), secs(HOVER_S), now);
            self.pressed_t[i].go(f32::from(pressed), secs(HOVER_S), now);
            self.on_t[i].go(f32::from(self.on[i]), secs(SWITCH_S), now);
        }
        self.exit.go(f32::from(self.closing), secs(EXIT_S), now);
        let v = self.view(now);
        self.draw(&v);
        self.canvas.present(self.window);

        let mut parts = self.lit_t.iter().chain(&self.pressed_t).chain(&self.on_t).chain([&self.enter, &self.exit]);
        // While closing the timer also has to come once more to take the window away.
        let busy = self.closing || parts.any(|t| t.moving(now));
        if busy != self.ticking {
            self.ticking = busy;
            unsafe {
                if busy {
                    // 10 ms fires on every 15.6 ms Windows tick, about 64 times a second.
                    SetTimer(Some(self.window), TIMER, 10, None);
                } else {
                    let _ = KillTimer(Some(self.window), TIMER);
                }
            }
        }
    }
}

/// Runs `f` on the open menu. None if there is none, it is fading out, or Windows called back into us.
fn with_menu<T>(f: impl FnOnce(&mut Menu) -> T) -> Option<T> {
    MENU.with(|m| m.try_borrow_mut().ok()?.as_mut().filter(|m| !m.closing).map(f))
}

/// The tray icon was clicked: opens the menu at `pt`, or closes the open one.
pub fn toggle(owner: HWND, pt: POINT, state: State, actions: Actions) {
    if MENU.with_borrow(|m| m.is_some()) {
        dismiss();
        return;
    }
    if CLOSED_AT.get().is_some_and(|t| t.elapsed() < REOPEN_AFTER) {
        return;
    }
    unsafe { open(owner, pt, state, actions) };
}

unsafe fn open(owner: HWND, pt: POINT, state: State, actions: Actions) -> Option<()> {
    let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut area = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(monitor, &mut area);
    let (mut dpi, mut dpi_y) = (96, 96);
    let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
    let scale = dpi as f32 / 96.0;
    let spot = place(pt, area.rcWork, scale);
    let style = Style::detect();
    let card = still_card(style, scale);
    let labels = Labels::new(style, scale, state.word_count);
    // All text is pixels now.
    bar::release_fonts();
    let canvas = Canvas::new(card.w, card.h)?;

    let class = WNDCLASSW {
        lpfnWndProc: Some(on_message),
        hInstance: GetModuleHandleW(None).ok()?.into(),
        lpszClassName: w!("DictateMenu"),
        ..Default::default()
    };
    // Fails from the second time on, when the class is already there.
    RegisterClassW(&class);
    let window = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        w!("DictateMenu"),
        w!("Dictate menu"),
        WS_POPUP,
        spot.x,
        spot.y,
        card.w,
        card.h,
        None,
        None,
        Some(class.hInstance),
        None,
    )
    .ok()?;

    let now = Instant::now();
    let on = state.switches();
    let mut enter = Tween::at(0.0, now);
    enter.go(1.0, if style.reduced_motion { 0.0 } else { ENTER_S }, now);
    let mut menu = Menu {
        window,
        owner,
        actions,
        canvas,
        card,
        labels,
        motion_buf: None,
        style,
        scale,
        anchor: spot.anchor,
        slide: if spot.above { 6.0 } else { -6.0 },
        on,
        hover: None,
        focus: None,
        pressed: None,
        lit_t: [Tween::at(0.0, now); 5],
        pressed_t: [Tween::at(0.0, now); 5],
        on_t: on.map(|on| Tween::at(f32::from(on), now)),
        enter,
        exit: Tween::at(0.0, now),
        closing: false,
        ticking: false,
        tracking_mouse: false,
        mouse: None,
    };
    menu.refresh();
    MENU.set(Some(menu));
    // From here Windows calls on_message, so nothing may be borrowed.
    let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
    // Without this a click elsewhere would not close the menu, and keys would not reach it.
    let _ = SetForegroundWindow(window);
    Some(())
}

/// Fades the menu out. The timer removes it: destroying a window while it loses focus upsets Windows.
fn dismiss() {
    with_menu(|m| {
        m.closing = true;
        m.refresh();
    });
}

/// Takes the menu away now, if there is one.
pub fn dismiss_immediate() {
    let Some(menu) = MENU.with(|m| m.try_borrow_mut().ok()?.take()) else { return };
    let (window, closed) = (menu.window, menu.actions.closed);
    drop(menu);
    let _ = unsafe { DestroyWindow(window) };
    bar::release_fonts();
    CLOSED_AT.set(Some(Instant::now()));
    closed();
}

fn activate(i: usize) {
    let Some((owner, actions, on)) = with_menu(|m| (m.owner, m.actions, m.on[i])) else { return };
    match ITEMS[i].0 {
        Item::Words => {
            dismiss_immediate();
            (actions.words)();
        }
        Item::Quit => {
            dismiss_immediate();
            (actions.quit)(owner);
        }
        item => {
            let saved = (actions.set)(item, !on);
            with_menu(|m| {
                m.on[i] = saved;
                m.refresh();
            });
        }
    }
}

fn on_key(key: VIRTUAL_KEY, repeat: bool) {
    let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    let last = ITEMS.len() - 1;
    let step = |forward: bool| {
        with_menu(|m| {
            m.focus = Some(next_row(m.focus.or(m.hover), forward));
            m.hover = None;
            m.refresh();
        });
    };
    let jump = |i: usize| {
        with_menu(|m| {
            m.focus = Some(i);
            m.hover = None;
            m.refresh();
        });
    };
    match key {
        VK_DOWN => step(true),
        VK_UP => step(false),
        VK_TAB => step(!back),
        VK_HOME => jump(0),
        VK_END => jump(last),
        VK_ESCAPE => dismiss(),
        // Holding the key down must not flip a switch over and over.
        VK_SPACE | VK_RETURN if !repeat => {
            if let Some(i) = with_menu(|m| m.focus.or(m.hover)).flatten() {
                activate(i);
            }
        }
        _ => {}
    }
}

fn on_mouse(window: HWND, x: i32, y: i32) {
    let mut cursor_change = None;
    let track = with_menu(|m| {
        // Windows also sends this when only the picture changed. That must not take over from the keyboard.
        if m.mouse == Some((x, y)) {
            return false;
        }
        m.mouse = Some((x, y));
        let hover = hit(x, y, m.scale);
        if hover != m.hover || m.focus.is_some() {
            if hover.is_some() != m.hover.is_some() {
                cursor_change = Some(hover.is_some());
            }
            m.hover = hover;
            m.focus = None;
            m.refresh();
        }
        !std::mem::replace(&mut m.tracking_mouse, true)
    });
    if let Some(hand) = cursor_change {
        unsafe {
            SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
        }
    }
    if track == Some(true) {
        let mut ask = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: window,
            dwHoverTime: 0,
        };
        let _ = unsafe { TrackMouseEvent(&mut ask) };
    }
}

unsafe extern "system" fn on_message(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
    match msg {
        WM_TIMER => {
            let gone = MENU.with(|m| {
                m.try_borrow_mut().is_ok_and(|mut m| {
                    m.as_mut().is_some_and(|m| {
                        m.refresh();
                        m.closing && !m.exit.moving(Instant::now())
                    })
                })
            });
            if gone {
                dismiss_immediate();
            }
        }
        WM_MOUSEMOVE => on_mouse(window, x, y),
        WM_MOUSELEAVE_MSG => {
            with_menu(|m| {
                m.tracking_mouse = false;
                m.mouse = None;
                m.hover = None;
                m.refresh();
            });
        }
        WM_LBUTTONDOWN => {
            let inside = with_menu(|m| {
                m.pressed = hit(x, y, m.scale);
                m.hover = m.pressed;
                m.focus = None;
                m.refresh();
                on_card(x, y, m.scale)
            });
            match inside {
                Some(true) => {
                    SetCapture(window);
                }
                // The shadow looks like outside, so it acts like outside.
                Some(false) => dismiss(),
                None => {}
            }
        }
        WM_LBUTTONUP => {
            let clicked = with_menu(|m| m.pressed.take().filter(|&i| hit(x, y, m.scale) == Some(i))).flatten();
            let _ = ReleaseCapture();
            with_menu(Menu::refresh);
            if let Some(i) = clicked {
                activate(i);
            }
        }
        WM_CAPTURECHANGED => {
            with_menu(|m| {
                if m.pressed.take().is_some() {
                    m.refresh();
                }
            });
        }
        WM_SETCURSOR => {
            let hand = with_menu(|m| m.hover.is_some()) == Some(true);
            let cursor = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW });
            SetCursor(cursor.ok());
            return LRESULT(1);
        }
        WM_KEYDOWN => on_key(VIRTUAL_KEY(wp.0 as u16), lp.0 & (1 << 30) != 0),
        WM_ACTIVATE if wp.0 as u32 & 0xFFFF == WA_INACTIVE => dismiss(),
        WM_KILLFOCUS | WM_CLOSE | WM_DISPLAYCHANGE | WM_DPICHANGED => dismiss(),
        WM_DESTROY => {
            if let Some(menu) = MENU.with(|m| m.try_borrow_mut().ok()?.take()) {
                let closed = menu.actions.closed;
                drop(menu);
                bar::release_fonts();
                CLOSED_AT.set(Some(Instant::now()));
                closed();
            }
        }
        // Alt alone would start Windows' own menu loop, which holds up the dictation keys.
        WM_SYSCOMMAND if wp.0 as u32 & 0xFFF0 == SC_KEYMENU => {}
        _ => return DefWindowProcW(window, msg, wp, lp),
    }
    LRESULT(0)
}

// --- Pictures for checking the look ---

#[cfg(any(test, debug_assertions))]
fn still(style: Style, scale: f32, lit: Option<usize>) -> View {
    View {
        lit: std::array::from_fn(|i| f32::from(lit == Some(i))),
        pressed: [0.0; 5],
        on: [1.0, 1.0, 0.0, 0.0, 0.0],
        focus: None,
        motion: Motion::default(),
        anchor: (0.0, 0.0),
        style,
        scale,
    }
}

#[cfg(any(test, debug_assertions))]
fn picture(v: &View, word_count: usize) -> Frame {
    let mut f = blank(v.scale);
    draw_menu(&mut buf(&mut f), v, &Labels::new(v.style, v.scale, word_count), &still_card(v.style, v.scale));
    f
}

#[cfg(debug_assertions)]
pub fn shots(folder: &str) {
    let dir = std::path::Path::new(folder);
    let _ = std::fs::create_dir_all(dir);
    let (dark, light) = (Style::dark(), Style::light());
    let contrast = Style { high_contrast: true, ..dark };
    let (bg_dark, bg_light) = ((28, 31, 38), (220, 228, 238));
    let cases = [
        ("menu_dark_idle", dark, None, 0, bg_dark),
        ("menu_dark_hover", dark, Some(0), 7, bg_dark),
        ("menu_dark_quit_hover", dark, Some(4), 0, bg_dark),
        ("menu_light_idle", light, None, 0, bg_light),
        ("menu_light_hover", light, Some(1), 7, bg_light),
        ("menu_dark_hc", contrast, None, 0, (11, 13, 18)),
    ];
    let mut times = String::new();
    for (name, style, lit, words, bg) in cases {
        let frame = picture(&still(style, 2.0, lit), words);
        let _ = std::fs::write(dir.join(format!("{name}.bmp")), bar::to_bmp(&frame, bg));
    }
    for scale in [1.25f32, 2.0] {
        let (card, labels) = (still_card(dark, scale), Labels::new(dark, scale, 7));
        let idle = still(dark, scale, Some(0));
        let entering = Motion { scale: 0.97, translate_y: 3.0, opacity: 0.6, blur_dip: 0.0 };
        let mut time = |name: &str, draw: &mut dyn FnMut()| {
            let start = Instant::now();
            for _ in 0..40 {
                draw();
            }
            times.push_str(&format!("{name} {scale}x: {:.3} ms\n", start.elapsed().as_secs_f64() * 25.0));
        };
        let (mut menu, mut out) = (blank(scale), blank(scale));
        time("menu_card_once_per_open", &mut || drop(still_card(dark, scale)));
        time("menu_labels_once_per_open", &mut || drop(Labels::new(dark, scale, 7)));
        time("menu_frame", &mut || draw_menu(&mut buf(&mut menu), &idle, &labels, &card));
        time("menu_frame_entering", &mut || {
            bar::transform_into(&menu.px, &mut out.px, menu.w, menu.h, entering, 0.0, 0.0, scale);
        });
    }
    let _ = std::fs::write(dir.join("menu_times.txt"), times);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCALES: [f32; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];

    fn styles() -> [Style; 4] {
        let (dark, light) = (Style::dark(), Style::light());
        [dark, light, Style { high_contrast: true, ..dark }, Style { high_contrast: true, ..light }]
    }

    #[test]
    fn surfaces_are_solid() {
        for (style, expected) in [(Style::dark(), 0xFF303030u32), (Style::light(), 0xFFFFFFFF)] {
            for scale in SCALES {
                let f = picture(&still(style, scale, None), 0);
                // Between two groups, left of the divider.
                let m = card_px(scale).0;
                let (x, y) = (m + (4.0 * scale) as i32, m + (162.0 * scale) as i32);
                assert_eq!(f.px[(y * f.w + x) as usize], expected, "scale {scale}");
            }
        }
    }

    #[test]
    fn shadow_ends_before_the_canvas_does() {
        for style in styles() {
            for scale in SCALES {
                let f = picture(&still(style, scale, None), 0);
                let edge = |x: i32, y: i32| f.px[(y * f.w + x) as usize] >> 24;
                for x in 0..f.w {
                    assert!(edge(x, 0) == 0 && edge(x, f.h - 1) == 0, "x {x} scale {scale}");
                }
                for y in 0..f.h {
                    assert!(edge(0, y) == 0 && edge(f.w - 1, y) == 0, "y {y} scale {scale}");
                }
                // There is a shadow at all, below the card.
                let (m, _, h) = card_px(scale);
                assert!(edge(f.w / 2, m + h + (6.0 * scale) as i32) > 10);
            }
        }
    }

    #[test]
    fn premultiplied_everywhere() {
        for style in styles() {
            let mut views = vec![still(style, 1.25, None)];
            views.extend((0..5).map(|i| still(style, 1.25, Some(i))));
            views.push(View { pressed: [1.0; 5], lit: [1.0; 5], focus: Some(2), ..still(style, 1.25, None) });
            views.push(View { on: [0.4; 5], lit: [0.5; 5], ..still(style, 1.25, None) });
            let motion = Motion { scale: 0.96, translate_y: -4.0, opacity: 0.5, blur_dip: 0.0 };
            for v in views {
                let f = picture(&v, 12);
                let mut moved = blank(1.25);
                bar::transform_into(&f.px, &mut moved.px, f.w, f.h, motion, 90.0, 40.0, 1.25);
                for p in f.px.into_iter().chain(moved.px) {
                    let a = p >> 24;
                    assert!((p >> 16) & 255 <= a && (p >> 8) & 255 <= a && p & 255 <= a, "{p:08x}");
                }
            }
        }
    }

    #[test]
    fn icons_have_ink_where_they_should_and_stay_in_their_box() {
        let inked = [
            (Item::Cleanup, vec![(6.8, 0.0), (0.0, -6.8), (-2.34, 2.34)], vec![(0.0, 0.0), (5.0, 5.0)]),
            (Item::RightAlt, vec![(6.4, 0.0), (0.0, -3.0), (-2.4, 3.0), (0.0, 1.0)], vec![(6.4, 6.4), (0.0, -1.0)]),
            (Item::Words, vec![(-5.9, 4.0), (6.2, -4.0), (3.5, 4.0)], vec![(-4.0, 0.0), (6.2, 4.0)]),
            (Item::Startup, vec![(0.0, 6.4), (0.0, 0.0), (2.5, -0.5)], vec![(3.0, 3.0)]),
            (Item::Quit, vec![(-1.0, 6.0), (-6.2, 0.0), (-5.6, -5.4), (6.4, 0.0), (3.4, -3.0)], vec![(3.0, 6.0), (-6.2, 6.0)]),
        ];
        for (item, ink, gaps) in inked {
            for (x, y) in ink {
                assert!(icon_sdf(item, x, y) < -0.5, "{item:?} {x} {y}");
            }
            for (x, y) in gaps {
                assert!(icon_sdf(item, x, y) > 0.1, "{item:?} {x} {y}");
            }
            for i in -80..=80 {
                let t = i as f32 / 10.0;
                for (x, y) in [(t, 7.5), (t, -7.5), (7.5, t), (-7.5, t)] {
                    assert!(icon_sdf(item, x, y) > 0.0, "{item:?} {x} {y}");
                }
            }
        }
        assert!(chevron_sdf(1.8, 0.0) < -0.5 && chevron_sdf(-1.6, -3.4) < -0.5 && chevron_sdf(-1.6, 0.0) > 0.5);
    }

    #[test]
    fn rows_are_hit_and_nothing_else() {
        for scale in SCALES {
            let at = |x: f32, y: f32| hit(((MARGIN + x) * scale) as i32, ((MARGIN + y) * scale) as i32, scale);
            for (i, top) in ROW_TOP.iter().enumerate() {
                for x in [9.0, 128.0, 247.0] {
                    assert_eq!(at(x, top + 2.0), Some(i));
                    assert_eq!(at(x, top + ROW_H - 2.0), Some(i));
                }
                assert_eq!(at(2.0, top + 18.0), None, "card padding");
                assert_eq!(at(-10.0, top + 18.0), None, "shadow");
                assert_eq!(at(CARD_W + 10.0, top + 18.0), None, "shadow");
            }
            assert_eq!(at(128.0, 20.0), None, "header");
            for y in DIVIDERS {
                assert_eq!(at(128.0, y + 0.8), None, "divider {y}");
            }
            assert_eq!(at(128.0, -10.0), None);
            assert_eq!(at(128.0, CARD_H + 10.0), None);
            assert!(on_card((40.0 * scale) as i32, (40.0 * scale) as i32, scale));
            assert!(!on_card((20.0 * scale) as i32, (40.0 * scale) as i32, scale));
        }
    }

    #[test]
    fn keyboard_goes_round() {
        assert_eq!(next_row(None, true), 0);
        assert_eq!(next_row(None, false), 4);
        assert_eq!(next_row(Some(1), true), 2);
        assert_eq!(next_row(Some(4), true), 0);
        assert_eq!(next_row(Some(0), false), 4);
    }

    #[test]
    fn card_stays_in_the_work_area() {
        // Taskbar at the bottom, top, left and right, and a second screen left of the first.
        let works = [
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 },
            RECT { left: 0, top: 40, right: 1920, bottom: 1080 },
            RECT { left: 60, top: 0, right: 1920, bottom: 1080 },
            RECT { left: 0, top: 0, right: 1860, bottom: 1080 },
            RECT { left: -2560, top: -200, right: 0, bottom: 1200 },
        ];
        for work in works {
            for scale in SCALES {
                let (m, w, h) = card_px(scale);
                let inset = (SCREEN_INSET * scale).round() as i32;
                for x in [work.left - 50, work.left, (work.left + work.right) / 2, work.right, work.right + 50] {
                    for y in [work.top - 30, work.top, work.top + 500, work.bottom, work.bottom + 30] {
                        let p = place(POINT { x, y }, work, scale);
                        let (left, top) = (p.x + m, p.y + m);
                        assert!(left >= work.left + inset && left + w <= work.right - inset);
                        assert!(top >= work.top + inset && top + h <= work.bottom - inset);
                        assert_eq!(p.above, y >= (work.top + work.bottom) / 2);
                        assert!(p.anchor.0 >= m as f32 && p.anchor.0 <= (m + w) as f32);
                    }
                }
            }
        }
    }

    #[test]
    fn tween_turns_around_without_a_jump() {
        let start = Instant::now();
        let mid = start + Duration::from_millis(50);
        let mut t = Tween::at(0.0, start);
        t.go(1.0, 0.15, start);
        let half = t.value(mid);
        assert!(half > 0.0 && half < 1.0 && t.moving(mid));
        t.go(0.0, 0.15, mid);
        assert_eq!(t.value(mid), half);
        let end = mid + Duration::from_millis(151);
        assert_eq!(t.value(end), 0.0);
        assert!(!t.moving(end));
    }

    thread_local!(static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });

    fn log(what: String) {
        LOG.with_borrow_mut(|l| l.push(what));
    }

    fn pump(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut msg = MSG::default();
        while Instant::now() < end {
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Shows the real window for about 5 seconds: cargo test real_window -- --ignored
    #[test]
    #[ignore]
    fn real_window_works_and_leaks_nothing() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS};
        let actions = Actions {
            set: |item, on| {
                log(format!("{item:?} {on}"));
                // As if saving Start with Windows failed.
                on && item != Item::Startup
            },
            words: || log("words".into()),
            quit: |_| log("quit".into()),
            closed: || log("closed".into()),
        };
        let state = State { cleanup: true, right_alt: false, startup: false, word_count: 7 };
        let click = || toggle(HWND::default(), POINT { x: 600, y: 600 }, state, actions);
        let window = || MENU.with_borrow(|m| m.as_ref().map(|m| m.window));
        let send = |msg: u32, wp: usize, lp: isize| unsafe {
            SendMessageW(window().unwrap(), msg, Some(WPARAM(wp)), Some(LPARAM(lp)));
        };
        let key = |k: VIRTUAL_KEY| send(WM_KEYDOWN, k.0 as usize, 0);
        let objects = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let took = || LOG.with_borrow_mut(std::mem::take);

        let mut counts = Vec::new();
        for _ in 0..6 {
            click();
            pump(300);
            assert_eq!(with_menu(|m| m.ticking), Some(false), "no timer at rest");
            assert_eq!(with_menu(|m| m.motion_buf.is_none()), Some(true), "no second picture at rest");
            let open = objects();
            key(VK_DOWN);
            key(VK_SPACE);
            key(VK_DOWN);
            key(VK_SPACE);
            key(VK_DOWN);
            key(VK_DOWN);
            key(VK_SPACE);
            assert_eq!(took(), ["Cleanup false", "RightAlt true", "Startup true"]);
            assert_eq!(with_menu(|m| m.on), Some([false, true, false, false, false]));
            pump(200);
            assert_eq!(objects(), open, "drawing makes no GDI objects");
            click();
            assert!(window().is_some(), "fades first");
            click();
            pump(150);
            assert!(window().is_none());
            click();
            assert!(window().is_none(), "the same click must not open it again");
            assert_eq!(took(), ["closed"]);
            pump(200);
            counts.push(objects());
        }
        assert_eq!(counts[1], counts[5], "GDI objects {counts:?}");

        // Pressed on one row and let go on another does nothing; on the same row it counts.
        click();
        pump(200);
        let scale = with_menu(|m| m.scale).unwrap();
        let point = |i: usize| {
            let r = row_rect(i, scale);
            (r.x0 as isize + 20) | ((r.y0 as isize + 10) << 16)
        };
        send(WM_LBUTTONDOWN, 0, point(0));
        send(WM_LBUTTONUP, 0, point(1));
        assert!(took().is_empty());
        send(WM_LBUTTONDOWN, 0, point(2));
        send(WM_LBUTTONUP, 0, point(2));
        assert_eq!(took(), ["closed", "words"]);
        pump(200);
        click();
        key(VK_END);
        key(VK_RETURN);
        assert_eq!(took(), ["closed", "quit"]);
        pump(200);
        click();
        send(WM_ACTIVATE, WA_INACTIVE as usize, 0);
        pump(150);
        assert_eq!(took(), ["closed"]);
        assert!(window().is_none());
    }
}
