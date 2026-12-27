use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use super::paint::paint_progress;
use super::renderer::{Align, Rgba, TextStyle};
use super::state::{App, Event, Popup};
use super::timeline_view::format_time;
use super::widgets::{
    CONTROL_H, CTRL_ACTIVE_BG, CTRL_ACTIVE_BORDER, CTRL_BG, CTRL_HOVER, ERROR_TEXT, Hit, HitZone, Look,
    POPUP_BG, Painter, Rect, TEXT_PRIMARY, TEXT_SECONDARY, CARD_BORDER, glyph,
};
use crate::export::{
    Control, Format, PICTURE_FORMATS, VIDEO_FORMATS, VideoSettings, check_target, export_picture,
    export_video, frame_rates, original_fps, original_size, sizes,
};
use crate::media::Fps;

const PANEL_W: f32 = 480.0;
const PAD: f32 = 20.0;
const FORMAT_H: f32 = 46.0;
const FORMAT_GAP: f32 = 6.0;

struct Running {
    progress: f32,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

pub struct ExportPanel {
    pub open: bool,
    is_video: bool,
    video_format: Format,
    picture_format: Format,
    /// Indexes into the offered choices.
    size: usize,
    fps: usize,
    running: Option<Running>,
}

impl Default for ExportPanel {
    fn default() -> Self {
        Self {
            open: false,
            is_video: true,
            video_format: VIDEO_FORMATS[0],
            picture_format: PICTURE_FORMATS[0],
            size: 0,
            fps: 0,
            running: None,
        }
    }
}

impl ExportPanel {
    pub fn format(&self) -> Format {
        if self.is_video { self.video_format } else { self.picture_format }
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub fn set_progress(&mut self, progress: f32) {
        if let Some(running) = &mut self.running {
            running.progress = progress;
        }
    }

    pub fn finished(&mut self) {
        self.running = None;
    }

    pub fn cancel(&self) {
        if let Some(running) = &self.running {
            running.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Lets a canceled export delete its unfinished file before the app closes.
    pub fn cancel_and_wait(&mut self) {
        self.cancel();
        if let Some(running) = self.running.take() {
            let _ = running.thread.join();
        }
    }

    pub fn show_tab(&mut self, is_video: bool) {
        self.is_video = is_video;
        // Videos and pictures offer different sizes.
        self.size = 0;
    }

    pub fn choose_format(&mut self, format: Format) {
        if self.is_video {
            self.video_format = format;
        } else {
            self.picture_format = format;
        }
    }
}

impl App {
    pub fn open_export(&mut self) {
        self.pause();
        self.message = None;
        self.export.open = true;
        self.export.size = 0;
        self.export.fps = 0;
    }

    fn export_sizes(&self) -> Vec<(String, (u32, u32))> {
        match self.timeline.current() {
            Some((index, _)) if !self.export.is_video => {
                let media = &self.timeline.clips[index].media;
                sizes((media.width, media.height))
            }
            _ => sizes(original_size(&self.timeline.clips)),
        }
    }

    fn export_rates(&self) -> Vec<(String, Fps)> {
        frame_rates(original_fps(&self.timeline.clips))
    }

    pub fn choose_export_option(&mut self, popup: Popup, index: usize) {
        match popup {
            Popup::ExportSize => self.export.size = index,
            Popup::ExportFps => self.export.fps = index,
            Popup::Speed => {}
        }
    }

    /// Suggested name without extension.
    pub fn export_name(&self) -> String {
        let Some((index, _)) = self.timeline.current() else {
            return String::new();
        };
        let clip = if self.export.is_video { &self.timeline.clips[0] } else { &self.timeline.clips[index] };
        let stem = clip.media.source.file_stem().unwrap_or_default().to_string_lossy();
        if self.export.is_video {
            format!("{stem} cut")
        } else {
            format!("{stem} {}", format_time(self.timeline.playhead).replace(':', "-"))
        }
    }

    pub fn start_export(&mut self, target: PathBuf) {
        let Some((index, frame)) = self.timeline.current().filter(|_| !self.export.is_running()) else {
            return;
        };
        if let Err(e) = check_target(&self.timeline, &target) {
            self.show_error(e);
            return;
        }
        self.message = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let notifier = self.notifier.clone();
        let format = self.export.format();
        let size = self.export_sizes()[self.export.size].1;
        let stop = cancel.clone();
        let thread = if self.export.is_video {
            let clips = self.timeline.clips.clone();
            let settings = VideoSettings { format, size, fps: self.export_rates()[self.export.fps].1 };
            std::thread::spawn(move || {
                let progress = |value| notifier.send(Event::Progress(value));
                let control = Control { cancel: &stop, progress: &progress };
                let result = export_video(&clips, settings, &target, &control);
                notifier.send(Event::Exported(result.map(|saved| saved.then_some(target))));
            })
        } else {
            let clip = self.timeline.clips[index].clone();
            std::thread::spawn(move || {
                let result = export_picture(&clip, frame, format, size, &target);
                notifier.send(Event::Exported(result.map(|()| Some(target))));
            })
        };
        self.export.running = Some(Running { progress: 0.0, cancel, thread });
    }

    pub fn paint_export(&self, p: &mut Painter) {
        let (w, h) = self.size;
        let window = Rect::new(0.0, 0.0, w, h);
        p.r.fill_rect(window, Rgba::new(6, 7, 9, 0.72));
        block_all(p, window);

        let is_video = self.export.is_video;
        let formats: &[Format] = if is_video { &VIDEO_FORMATS } else { &PICTURE_FORMATS };
        let list_h = formats.len() as f32 * (FORMAT_H + FORMAT_GAP);
        let options_h = (CONTROL_H + 8.0) * if is_video { 2.0 } else { 1.0 };
        let panel_h = PAD * 2.0 + 28.0 + 12.0 + CONTROL_H + 12.0 + list_h + 26.0 + options_h + 8.0 + 36.0;
        let panel = Rect::new((w - PANEL_W) * 0.5, ((h - panel_h) * 0.5).max(0.0), PANEL_W, panel_h);
        p.r.fill_round_rect(panel, 14.0, POPUP_BG);
        p.r.stroke_round_rect(panel, 14.0, 1.0, CARD_BORDER);
        let inner = panel.inset(PAD, PAD);
        let mut y = inner.y;

        p.text("Export", Rect { h: 28.0, ..inner }, TextStyle::Title, Align::Left, TEXT_PRIMARY);
        let running = self.export.running.as_ref();
        // Nothing can be changed while exporting.
        let choice = |on: bool| match on {
            true => Look::Active,
            false => Look::enabled(running.is_none()),
        };
        let close = Rect::new(inner.right() - 28.0, y, 28.0, 28.0);
        p.button(Hit::CloseExport, close, glyph::CLOSE, TextStyle::Icon, choice(false));
        y += 28.0 + 12.0;

        let tab = Rect::new(inner.x, y, (inner.w - 8.0) * 0.5, CONTROL_H);
        p.button(Hit::ExportVideoTab, tab, "Video", TextStyle::Small, choice(is_video));
        let tab = Rect { x: tab.right() + 8.0, ..tab };
        p.button(Hit::ExportPictureTab, tab, "Picture (shown frame)", TextStyle::Small, choice(!is_video));
        y += CONTROL_H + 12.0;

        for (i, &format) in formats.iter().enumerate() {
            let row = Rect::new(inner.x, y + i as f32 * (FORMAT_H + FORMAT_GAP), inner.w, FORMAT_H);
            paint_format(p, format, row, self.export.format() == format);
        }
        y += list_h;
        let explanation = "Lossless: perfect quality, huge file.  Lossy: tiny quality loss, much smaller file.";
        p.text(explanation, Rect::new(inner.x, y, inner.w, 18.0), TextStyle::Caption, Align::Left, TEXT_SECONDARY);
        y += 26.0;

        let mut popup = None;
        let mut option = |p: &mut Painter, label: &str, id, kind, items: Vec<String>, chosen: usize| {
            p.text(label, Rect::new(inner.x, y, 130.0, CONTROL_H), TextStyle::Body, Align::Left, TEXT_PRIMARY);
            let rect = Rect::new(inner.x + 130.0, y, inner.w - 130.0, CONTROL_H);
            let open = self.popup == Some(kind);
            p.dropdown(id, rect, &items[chosen], open);
            if open {
                let items: Vec<_> = items.into_iter().enumerate().map(|(i, s)| (s, i == chosen)).collect();
                popup = Some((rect, items));
            }
            y += CONTROL_H + 8.0;
        };
        let labels = self.export_sizes().into_iter().map(|(label, _)| label).collect();
        option(p, "Resolution", Hit::ExportSize, Popup::ExportSize, labels, self.export.size);
        if is_video {
            let labels = self.export_rates().into_iter().map(|(label, _)| label).collect();
            option(p, "Frame rate", Hit::ExportFps, Popup::ExportFps, labels, self.export.fps);
        }

        let bottom = Rect::new(inner.x, inner.bottom() - 36.0, inner.w, 36.0);
        if let Some(running) = running {
            // Only canceling is possible now.
            block_all(p, window);
            if is_video {
                let bar = Rect { w: bottom.w - 108.0, ..bottom };
                paint_progress(p, bar, running.progress);
                let cancel = Rect { x: bar.right() + 8.0, w: 100.0, ..bottom };
                p.button(Hit::CancelExport, cancel, "Cancel", TextStyle::BodyMedium, Look::Normal);
            } else {
                p.text("Saving\u{2026}", bottom, TextStyle::BodyMedium, Align::Center, TEXT_SECONDARY);
            }
        } else {
            p.button(Hit::StartExport, bottom, "Save as\u{2026}", TextStyle::BodyMedium, Look::Active);
        }
        if let Some(message) = self.message.as_ref().filter(|m| m.is_error) {
            let line = Rect::new(20.0, (panel.bottom() + 4.0).min(h - 22.0), w - 40.0, 20.0);
            p.text(&message.text, line, TextStyle::Small, Align::Center, ERROR_TEXT);
        }
        if let Some((anchor, items)) = popup {
            p.popup(anchor, &items, h);
        }
    }
}

/// Leaves only the window buttons clickable.
fn block_all(p: &mut Painter, window: Rect) {
    p.zones.retain(|z| matches!(z.id, Hit::Minimize | Hit::Maximize | Hit::Close));
    p.zones.insert(0, HitZone { id: Hit::Blocker, rect: window });
}

fn paint_format(p: &mut Painter, format: Format, row: Rect, selected: bool) {
    let id = Hit::ExportFormat(format);
    let bg = match () {
        _ if selected => CTRL_ACTIVE_BG,
        _ if p.hovered == Some(id) => CTRL_HOVER,
        _ => CTRL_BG,
    };
    p.r.fill_round_rect(row, 9.0, bg);
    p.r.stroke_round_rect(row, 9.0, 1.0, if selected { CTRL_ACTIVE_BORDER } else { CARD_BORDER });
    let name = Rect::new(row.x + 14.0, row.y + 5.0, 200.0, 19.0);
    p.text(format.name(), name, TextStyle::BodyMedium, Align::Left, TEXT_PRIMARY);
    let hint = Rect::new(name.x, name.bottom(), row.w - 120.0, 17.0);
    p.text(format.hint(), hint, TextStyle::Caption, Align::Left, TEXT_SECONDARY);
    let badge = Rect::new(row.right() - 90.0, row.y + (row.h - 22.0) * 0.5, 78.0, 22.0);
    p.quality_badge(badge, format.is_lossless());
    p.zone(id, row);
}
