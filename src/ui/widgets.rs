use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use super::renderer::{Align, Renderer, Rgba, TextStyle};
use crate::export::Format;

pub const CONTROL_H: f32 = 30.0;
pub const POPUP_ITEM_H: f32 = 30.0;

// Opaque dark frosted-glass palette
pub const WINDOW_BG: Rgba = Rgba::new(13, 14, 18, 1.0);
pub const WINDOW_FROST_TOP: Rgba = Rgba::new(120, 155, 210, 0.025);
pub const CARD_BG: Rgba = Rgba::new(255, 255, 255, 0.038);
pub const CARD_BORDER: Rgba = Rgba::new(255, 255, 255, 0.075);
pub const CTRL_BG: Rgba = Rgba::new(255, 255, 255, 0.048);
pub const CTRL_HOVER: Rgba = Rgba::new(255, 255, 255, 0.105);
pub const CTRL_ACTIVE_BG: Rgba = Rgba::new(125, 200, 255, 0.22);
pub const CTRL_ACTIVE_BORDER: Rgba = Rgba::new(155, 218, 255, 0.58);
pub const TEXT_PRIMARY: Rgba = Rgba::new(255, 255, 255, 0.94);
pub const TEXT_SECONDARY: Rgba = Rgba::new(255, 255, 255, 0.56);
pub const TEXT_MUTED: Rgba = Rgba::new(255, 255, 255, 0.32);
pub const ACCENT: Rgba = Rgba::new(130, 205, 255, 0.95);
pub const ERROR_TEXT: Rgba = Rgba::new(255, 145, 138, 0.95);
pub const POPUP_BG: Rgba = Rgba::new(16, 18, 24, 1.0);
const CLOSE_HOVER: Rgba = Rgba::new(225, 70, 65, 0.85);
const LOSSY: Rgba = Rgba::new(255, 200, 92, 1.0);
const LOSSLESS: Rgba = Rgba::new(120, 225, 150, 1.0);

/// Glyphs of the Segoe MDL2 Assets font.
pub mod glyph {
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const BACK: &str = "\u{E76B}";
    pub const FORWARD: &str = "\u{E76C}";
    pub const SPEED: &str = "\u{EC4A}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const REDO: &str = "\u{E7A6}";
    pub const CUT: &str = "\u{E8C6}";
    pub const DELETE: &str = "\u{E74D}";
    pub const SOUND: &str = "\u{E767}";
    pub const MUTED: &str = "\u{E74F}";
    pub const MINIMIZE: &str = "\u{E921}";
    pub const MAXIMIZE: &str = "\u{E922}";
    pub const RESTORE: &str = "\u{E923}";
    pub const CLOSE: &str = "\u{E8BB}";
    pub const MINUS: &str = "\u{E738}";
    pub const PLUS: &str = "\u{E710}";
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    pub fn inset(self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy, (self.w - dx * 2.0).max(0.0), (self.h - dy * 2.0).max(0.0))
    }

    pub fn intersect(self, other: Self) -> Self {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let (right, bottom) = (self.right().min(other.right()), self.bottom().min(other.bottom()));
        Self::new(x, y, (right - x).max(0.0), (bottom - y).max(0.0))
    }

    /// Centers the largest area with the given shape.
    pub fn fit(self, (w, h): (u32, u32)) -> Self {
        let scale = (self.w / w as f32).min(self.h / h as f32);
        let (fw, fh) = (w as f32 * scale, h as f32 * scale);
        Self::new(self.x + (self.w - fw) * 0.5, self.y + (self.h - fh) * 0.5, fw, fh)
    }

    pub fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Minimize,
    Maximize,
    Close,
    Undo,
    Redo,
    AddFiles,
    Step { big: bool, forward: bool },
    PlayPause,
    PlaybackSpeed,
    ClipSpeed(usize),
    Mute,
    Shorter,
    Longer,
    Split,
    Delete(usize),
    Ruler,
    Clip(usize),
    TrimStart(usize),
    TrimEnd(usize),
    OpenExport,
    CloseExport,
    ExportVideoTab,
    ExportPictureTab,
    ExportFormat(Format),
    ExportSize,
    ExportFps,
    StartExport,
    CancelExport,
    PopupItem(usize),
    /// Blocks clicks on what is underneath.
    Blocker,
}

pub struct HitZone {
    pub id: Hit,
    pub rect: Rect,
}

/// Draws controls and collects where they can be clicked.
pub struct Painter<'a> {
    pub r: &'a mut Renderer,
    pub zones: &'a mut Vec<HitZone>,
    pub hovered: Option<Hit>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Normal,
    Active,
    Disabled,
}

impl Look {
    pub fn enabled(on: bool) -> Self {
        if on { Self::Normal } else { Self::Disabled }
    }

    pub fn active(on: bool) -> Self {
        if on { Self::Active } else { Self::Normal }
    }
}

impl Painter<'_> {
    pub fn text(&self, text: &str, rect: Rect, style: TextStyle, align: Align, color: Rgba) {
        self.r.draw_text(text, rect, style, align, color);
    }

    pub fn card(&self, rect: Rect) {
        self.r.fill_round_rect(rect, 14.0, CARD_BG);
        self.r.stroke_round_rect(rect, 14.0, 1.0, CARD_BORDER);
    }

    pub fn zone(&mut self, id: Hit, rect: Rect) {
        self.zones.push(HitZone { id, rect });
    }

    /// Fills its whole rect, so it also works at the very edge of the screen.
    pub fn header_button(&mut self, id: Hit, rect: Rect, icon: &str, enabled: bool) {
        let hovered = enabled && self.hovered == Some(id);
        if hovered {
            self.r.fill_rect(rect, if id == Hit::Close { CLOSE_HOVER } else { CTRL_HOVER });
        }
        let color = match enabled {
            false => TEXT_MUTED,
            true if hovered => TEXT_PRIMARY,
            true => TEXT_SECONDARY,
        };
        self.text(icon, rect, TextStyle::Icon, Align::Center, color);
        if enabled {
            self.zone(id, rect);
        }
    }

    pub fn button(&mut self, id: Hit, rect: Rect, label: &str, style: TextStyle, look: Look) {
        let color = self.empty_button(id, rect, look);
        self.text(label, rect, style, Align::Center, color);
    }

    /// An icon with a text below.
    pub fn icon_button(&mut self, id: Hit, rect: Rect, icon: &str, label: &str, look: Look) {
        let color = self.empty_button(id, rect, look);
        let half = Rect { h: rect.h * 0.5, ..rect };
        self.text(icon, Rect { y: rect.y + 3.0, ..half }, TextStyle::Icon, Align::Center, color);
        self.text(label, Rect { y: rect.y + half.h - 2.0, ..half }, TextStyle::Caption, Align::Center, color);
    }

    /// One or two arrows, with the length of the step behind them.
    pub fn step_button(&mut self, rect: Rect, (big, forward): (bool, bool), label: &str, look: Look) {
        let color = self.empty_button(Hit::Step { big, forward }, rect, look);
        let arrow = if forward { glyph::FORWARD } else { glyph::BACK };
        let side = if forward { 1.0 } else { -1.0 };
        // The font has no double arrows.
        let offsets: &[f32] = if big { &[7.0, 14.0] } else { &[11.0] };
        for offset in offsets {
            let rect = Rect { x: rect.x + side * offset, ..rect };
            self.text(arrow, rect, TextStyle::Icon, Align::Center, color);
        }
        let label_rect = Rect { x: rect.x - side * 8.0, ..rect };
        self.text(label, label_rect, TextStyle::Caption, Align::Center, color);
    }

    /// Returns the color for the content.
    fn empty_button(&mut self, id: Hit, rect: Rect, look: Look) -> Rgba {
        let hovered = look != Look::Disabled && self.hovered == Some(id);
        let bg = match look {
            Look::Active if hovered => Rgba::new(145, 212, 255, 0.32),
            Look::Active => CTRL_ACTIVE_BG,
            _ if hovered => CTRL_HOVER,
            _ => CTRL_BG,
        };
        let color = match look {
            Look::Disabled => TEXT_MUTED,
            Look::Normal if !hovered => TEXT_SECONDARY,
            _ => TEXT_PRIMARY,
        };
        self.r.fill_round_rect(rect, 8.0, bg);
        let border = if look == Look::Active { CTRL_ACTIVE_BORDER } else { Rgba::new(255, 255, 255, 0.06) };
        self.r.stroke_round_rect(rect, 8.0, 1.0, border);
        if look != Look::Disabled {
            self.zone(id, rect);
        }
        color
    }

    pub fn dropdown(&mut self, id: Hit, rect: Rect, label: &str, open: bool) {
        let bg = if open || self.hovered == Some(id) { CTRL_HOVER } else { CTRL_BG };
        self.r.fill_round_rect(rect, 8.0, bg);
        let border = if open { CTRL_ACTIVE_BORDER } else { CARD_BORDER };
        self.r.stroke_round_rect(rect, 8.0, 1.0, border);
        let text = Rect { w: rect.w - 34.0, x: rect.x + 12.0, ..rect };
        self.text(label, text, TextStyle::BodyMedium, Align::Left, TEXT_PRIMARY);
        let arrow = Rect::new(rect.right() - 26.0, rect.y, 20.0, rect.h);
        let symbol = if open { "\u{25B4}" } else { "\u{25BE}" };
        self.text(symbol, arrow, TextStyle::Small, Align::Center, TEXT_SECONDARY);
        self.zone(id, rect);
    }

    /// A list of choices above or below `anchor`, wherever it fits.
    pub fn popup(&mut self, anchor: Rect, items: &[(String, bool)], window_h: f32) {
        let h = items.len() as f32 * POPUP_ITEM_H + 10.0;
        let below = anchor.bottom() + 4.0;
        let y = if below + h < window_h - 8.0 { below } else { (anchor.y - h - 4.0).max(8.0) };
        let rect = Rect::new(anchor.x, y, anchor.w, h);
        self.r.fill_round_rect(rect, 10.0, POPUP_BG);
        self.r.stroke_round_rect(rect, 10.0, 1.0, CTRL_ACTIVE_BORDER);
        self.zone(Hit::Blocker, rect);
        for (i, (label, selected)) in items.iter().enumerate() {
            let id = Hit::PopupItem(i);
            let row = Rect::new(rect.x + 5.0, y + 5.0 + i as f32 * POPUP_ITEM_H, rect.w - 10.0, POPUP_ITEM_H - 2.0);
            if *selected {
                self.r.fill_round_rect(row, 6.0, CTRL_ACTIVE_BG);
            } else if self.hovered == Some(id) {
                self.r.fill_round_rect(row, 6.0, CTRL_HOVER);
            }
            let color = if *selected { TEXT_PRIMARY } else { TEXT_SECONDARY };
            self.text(label, row.inset(10.0, 0.0), TextStyle::Body, Align::Left, color);
            self.zone(id, row);
        }
    }

    /// The colored lossy / lossless label.
    pub fn quality_badge(&self, rect: Rect, lossless: bool) {
        let (label, color) = if lossless { ("LOSSLESS", LOSSLESS) } else { ("LOSSY", LOSSY) };
        let radius = rect.h * 0.5;
        self.r.fill_round_rect(rect, radius, Rgba(color.0, color.1, color.2, 0.14));
        self.r.stroke_round_rect(rect, radius, 1.0, Rgba(color.0, color.1, color.2, 0.5));
        self.text(label, rect, TextStyle::Caption, Align::Center, color);
    }
}
