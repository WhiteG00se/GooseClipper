use super::renderer::{Align, Renderer, Rgba, TextStyle};
use super::state::{App, Popup};
use super::timeline_view::{format_time, timeline_height};
use super::widgets::{
    CONTROL_H, CTRL_ACTIVE_BG, CTRL_BG, ERROR_TEXT, Hit, Look, Painter, Rect, TEXT_PRIMARY,
    TEXT_SECONDARY, WINDOW_BG, WINDOW_FROST_TOP, glyph,
};
use crate::timeline::Step;

pub const PAD: f32 = 18.0;
const GAP: f32 = 10.0;
pub const HEADER_H: f32 = 28.0;
const FOOTER_H: f32 = 34.0;
const ICON_W: f32 = 36.0;
const STEP_W: f32 = 48.0;
pub const SPEEDS: [f64; 8] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 4.0];

pub struct Layout {
    pub preview: Rect,
    pub controls: Rect,
    pub timeline: Rect,
    pub footer: Rect,
}

impl Layout {
    pub fn new(w: f32, h: f32) -> Self {
        let inner = w - PAD * 2.0;
        let footer = Rect::new(PAD, h - PAD - FOOTER_H, inner, FOOTER_H);
        let timeline_h = timeline_height(h);
        let timeline = Rect::new(PAD, footer.y - GAP - timeline_h, inner, timeline_h);
        let controls = Rect::new(PAD, timeline.y - GAP - CONTROL_H, inner, CONTROL_H);
        let top = PAD + HEADER_H + GAP;
        let preview = Rect::new(PAD, top, inner, (controls.y - GAP - top).max(1.0));
        Self { preview, controls, timeline, footer }
    }
}

pub fn paint(r: &mut Renderer, app: &mut App) -> Result<(), String> {
    let (w, h) = app.size;
    let mut zones = std::mem::take(&mut app.zones);
    zones.clear();
    r.begin_frame();
    let window = Rect::new(0.0, 0.0, w, h);
    r.fill_rect(window, WINDOW_BG);
    r.fill_rect(window, WINDOW_FROST_TOP);
    r.fill_rect(Rect { h: 1.0, ..window }, Rgba::new(255, 255, 255, 0.09));

    let mut p = Painter { r, zones: &mut zones, hovered: app.hovered };
    paint_header(&mut p, app);
    paint_preview(&mut p, app);
    paint_controls(&mut p, app);
    app.paint_timeline(&mut p);
    paint_footer(&mut p, app);
    if app.export.open {
        app.paint_export(&mut p);
    }
    r.end_frame()?;
    app.zones = zones;
    Ok(())
}

fn paint_header(p: &mut Painter, app: &App) {
    let size = HEADER_H;
    p.r.draw_app_icon(Rect::new(PAD, PAD - 2.0, 32.0, 32.0));
    let title = Rect::new(PAD + 40.0, PAD, 200.0, size);
    p.text("Goose Clipper", title, TextStyle::Title, Align::Left, TEXT_PRIMARY);

    let mut x = app.size.0 - PAD - size;
    let maximize = if app.maximized { glyph::RESTORE } else { glyph::MAXIMIZE };
    let mut button = |id, label, look, gap: f32| {
        p.button(id, Rect::new(x, PAD, size, size), label, TextStyle::Icon, look);
        x -= size + gap;
    };
    button(Hit::Close, glyph::CLOSE, Look::Normal, 6.0);
    button(Hit::Maximize, maximize, Look::Normal, 6.0);
    button(Hit::Minimize, glyph::MINIMIZE, Look::Normal, 24.0);
    button(Hit::Redo, glyph::REDO, Look::enabled(app.timeline.can_redo()), 6.0);
    button(Hit::Undo, glyph::UNDO, Look::enabled(app.timeline.can_undo()), 6.0);
}

fn paint_preview(p: &mut Painter, app: &App) {
    let area = app.layout().preview;
    if app.timeline.clips.is_empty() {
        p.card(area);
        let middle = area.y + area.h * 0.5;
        let text = if app.importing > 0 { "Opening\u{2026}" } else { "Drop videos or pictures here" };
        let line = Rect::new(area.x, middle - 34.0, area.w, 24.0);
        p.text(text, line, TextStyle::Title, Align::Center, TEXT_SECONDARY);
        if app.importing == 0 {
            let button = Rect::new(area.x + area.w * 0.5 - 70.0, middle + 4.0, 140.0, 34.0);
            p.button(Hit::AddFiles, button, "Open files", TextStyle::BodyMedium, Look::Active);
        }
        return;
    }
    let canvas = app.canvas();
    p.r.fill_rect(canvas, Rgba::new(0, 0, 0, 1.0));
    if let Some(image) = &app.frame {
        p.r.draw_frame(image, canvas.fit((image.width, image.height)));
    }
}

fn paint_controls(p: &mut Painter, app: &App) {
    let row = app.layout().controls;
    let any = Look::enabled(!app.timeline.clips.is_empty());
    let icon = |x: f32| Rect::new(x, row.y, ICON_W, row.h);
    let play = if app.is_playing() { glyph::PAUSE } else { glyph::PLAY };
    let mut popup = None;
    let mut x = row.x;
    for button in [Some((true, false)), Some((false, false)), None, Some((false, true)), Some((true, true))] {
        let Some((big, forward)) = button else {
            p.button(Hit::PlayPause, icon(x), play, TextStyle::Icon, any);
            x += ICON_W + 6.0;
            continue;
        };
        let rect = Rect { w: STEP_W, ..icon(x) };
        let chosen = app.steps[usize::from(big)];
        p.step_button(rect, (big, forward), chosen.short_label(), any);
        if app.popup == Some(Popup::Step { big, forward }) {
            let items = Step::ALL.iter().map(|&s| (s.label().to_string(), s == chosen)).collect();
            popup = Some((Rect { w: 160.0, ..rect }, items));
        }
        x += STEP_W + 6.0;
    }
    let speed = Rect::new(x, row.y, 170.0, row.h);
    let open = app.popup == Some(Popup::PlaybackSpeed);
    let text = format!("Preview Speed {}", speed_label(app.playback_speed));
    p.dropdown(Hit::PlaybackSpeed, speed, &text, open);
    if open {
        popup = Some((speed, speed_items(app.playback_speed)));
    }
    if let Some((anchor, items)) = popup {
        // Drawn over the preview, which is painted before.
        p.popup(anchor, &items, row.bottom());
    }
    let time = format!("{} / {}", format_time(app.timeline.playhead), format_time(app.timeline.duration()));
    let label = Rect::new(speed.right() + 12.0, row.y, 146.0, row.h);
    p.text(&time, label, TextStyle::Body, Align::Left, TEXT_SECONDARY);

    let Some((index, _)) = app.timeline.current() else {
        return;
    };
    let clip = &app.timeline.clips[index];
    let mut x = row.right() - ICON_W;
    p.button(Hit::Split, icon(x), glyph::CUT, TextStyle::Icon, Look::Normal);
    if clip.media.is_picture {
        x -= ICON_W + 20.0;
        p.button(Hit::Longer, icon(x), glyph::PLUS, TextStyle::Icon, Look::Normal);
        x -= 62.0;
        let seconds = format!("{:.1} s", clip.duration());
        p.text(&seconds, Rect::new(x, row.y, 62.0, row.h), TextStyle::BodyMedium, Align::Center, TEXT_PRIMARY);
        x -= ICON_W;
        p.button(Hit::Shorter, icon(x), glyph::MINUS, TextStyle::Icon, Look::Normal);
        return;
    }
    if clip.media.audio.is_some() {
        x -= ICON_W + 6.0;
        let symbol = if clip.muted { glyph::MUTED } else { glyph::SOUND };
        p.button(Hit::Mute, icon(x), symbol, TextStyle::Icon, Look::active(clip.muted));
    }
}

pub fn speed_label(speed: f64) -> String {
    format!("{speed}\u{00D7}")
}

/// The choices of a speed list.
pub fn speed_items(chosen: f64) -> Vec<(String, bool)> {
    SPEEDS.iter().map(|&s| (speed_label(s), s == chosen)).collect()
}

fn paint_footer(p: &mut Painter, app: &App) {
    let row = app.layout().footer;
    let add = Rect { w: 120.0, ..row };
    p.button(Hit::AddFiles, add, "Add files", TextStyle::BodyMedium, Look::Normal);
    let export = Rect { x: row.right() - 120.0, w: 120.0, ..row };
    // Files that are still opening could change the offered sizes and frame rates.
    let ready = !app.timeline.clips.is_empty() && app.importing == 0;
    let look = if ready { Look::Active } else { Look::Disabled };
    p.button(Hit::OpenExport, export, "Export", TextStyle::BodyMedium, look);

    let hint = app.hovered.map(|hit| hint(app, hit)).unwrap_or_default();
    let (text, color) = match &app.message {
        Some(m) if m.is_error => (m.text.as_str(), ERROR_TEXT),
        Some(m) => (m.text.as_str(), TEXT_PRIMARY),
        None if app.importing > 0 => ("Opening\u{2026}", TEXT_SECONDARY),
        None => (hint.as_str(), TEXT_SECONDARY),
    };
    let middle = Rect::new(add.right() + 14.0, row.y, export.x - add.right() - 28.0, row.h);
    p.text(text, middle, TextStyle::Small, Align::Center, color);
}

fn hint(app: &App, hit: Hit) -> String {
    let text = match hit {
        Hit::Undo => "Undo (Ctrl+Z)",
        Hit::Redo => "Redo (Ctrl+Y)",
        Hit::AddFiles => "Open videos or pictures (Ctrl+O)",
        Hit::Step { big, forward } => {
            let direction = if forward { "Forward" } else { "Back" };
            let arrow = if forward { "Right" } else { "Left" };
            let ctrl = if big { "Ctrl + " } else { "" };
            let step = app.steps[usize::from(big)].label();
            return format!("{direction}: {step} ({ctrl}{arrow} arrow). Right-click to change");
        }
        Hit::PlayPause => "Play or pause (Space)",
        Hit::PlaybackSpeed => "Speed of the preview only, the export stays the same",
        Hit::ClipSpeed(_) => "Speed of this clip, also in the export",
        Hit::Mute => "Sound of the selected clip on or off (M)",
        Hit::Shorter | Hit::Longer => "How long the picture is shown",
        Hit::Split => "Cut the selected clip into two rows at the blue line (S)",
        Hit::Delete(_) => "Remove this clip (Del removes the selected one)",
        Hit::Ruler => "Click or drag to move the blue line. Ctrl + mouse wheel: zoom, Shift: scroll",
        Hit::Clip(_) => "Click to select, drag up or down to reorder. Ctrl + mouse wheel: zoom, Shift: scroll",
        Hit::TrimStart(_) | Hit::TrimEnd(_) => "Drag to make the clip shorter or longer",
        Hit::OpenExport => "Save as a video or picture",
        _ => "",
    };
    text.to_string()
}

pub fn paint_progress(p: &mut Painter, rect: Rect, progress: f32) {
    p.r.fill_round_rect(rect, 8.0, CTRL_BG);
    let filled = Rect { w: rect.w * progress, ..rect };
    p.r.push_clip(filled);
    p.r.fill_round_rect(rect, 8.0, CTRL_ACTIVE_BG);
    p.r.pop_clip();
    let label = format!("{}%", (progress * 100.0) as u32);
    p.text(&label, rect, TextStyle::BodyMedium, Align::Center, TEXT_PRIMARY);
}
