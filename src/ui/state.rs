use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::export_panel::ExportPanel;
use super::paint::Layout;
use super::timeline_view::{Drag, View};
use super::widgets::{Hit, HitZone, Rect};
use crate::export::original_size;
use crate::media::{Image, Media, TempDir, fit, import};
use crate::player::{Playback, StillRequest, Stills};
use crate::timeline::{Step, Timeline};

/// Posted when a background thread has sent an `Event`.
pub const WM_APP_EVENT: u32 = WM_APP + 1;
/// Larger previews would be slow without looking much better.
const MAX_PREVIEW: (u32, u32) = (1920, 1080);

pub enum Event {
    Imported(Result<Media, String>),
    ImportDone,
    Still(StillRequest, Option<Arc<Image>>),
    Playback { id: u64, ended: bool },
    Progress(f32),
    /// The saved file, or `None` if canceled.
    Exported(Result<Option<PathBuf>, String>),
}

/// Sends events from background threads to the window.
#[derive(Clone)]
pub struct Notifier {
    tx: Sender<Event>,
    hwnd: isize,
}

impl Notifier {
    pub fn send(&self, event: Event) {
        let _ = self.tx.send(event);
        unsafe {
            let _ = PostMessageW(HWND(self.hwnd as *mut _), WM_APP_EVENT, WPARAM(0), LPARAM(0));
        }
    }
}

/// What the window has to do after an input. Dialogs must not run while the state is borrowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    AddFiles,
    SaveAs,
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Popup {
    PlaybackSpeed,
    ClipSpeed(usize),
    /// Opened at one of the two buttons, but applies to both.
    Step { big: bool, forward: bool },
    ExportSize,
    ExportFps,
}

pub struct Message {
    pub text: String,
    pub is_error: bool,
}

pub struct App {
    pub timeline: Timeline,
    pub view: View,
    pub drag: Option<Drag>,
    /// Only for watching, not exported.
    pub playback_speed: f64,
    /// Of the `<` `>` and the `<<` `>>` buttons.
    pub steps: [Step; 2],
    pub export: ExportPanel,
    pub popup: Option<Popup>,
    pub zones: Vec<HitZone>,
    pub hovered: Option<Hit>,
    pub message: Option<Message>,
    /// Import jobs that are still running.
    pub importing: u32,
    pub frame: Option<Arc<Image>>,
    /// Window size in DIPs, and pixels per DIP.
    pub size: (f32, f32),
    pub scale: f32,
    pub maximized: bool,
    pub notifier: Notifier,
    events: Receiver<Event>,
    playback: Option<(u64, Playback)>,
    playback_count: u64,
    stills: Stills,
    wanted_still: Option<StillRequest>,
    temp: TempDir,
}

impl App {
    pub fn new(hwnd: HWND) -> Result<Self, String> {
        let (tx, events) = channel();
        let notifier = Notifier { tx, hwnd: hwnd.0 as isize };
        let still_notifier = notifier.clone();
        Ok(Self {
            timeline: Timeline::default(),
            view: View::default(),
            drag: None,
            playback_speed: 1.0,
            steps: [Step::Frame, Step::Second],
            export: ExportPanel::default(),
            popup: None,
            zones: Vec::new(),
            hovered: None,
            message: None,
            importing: 0,
            frame: None,
            size: (0.0, 0.0),
            scale: 1.0,
            maximized: false,
            notifier,
            events,
            playback: None,
            playback_count: 0,
            stills: Stills::new(move |request, image| still_notifier.send(Event::Still(request, image))),
            wanted_still: None,
            temp: TempDir::new()?,
        })
    }

    pub fn layout(&self) -> Layout {
        Layout::new(self.size.0, self.size.1)
    }

    /// The part of the preview the exported video fills.
    pub fn canvas(&self) -> Rect {
        self.layout().preview.fit(original_size(&self.timeline.clips))
    }

    pub fn add_files(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.importing += 1;
        self.message = None;
        let notifier = self.notifier.clone();
        let temp = self.temp.path().to_path_buf();
        std::thread::spawn(move || {
            for path in paths {
                notifier.send(Event::Imported(import(&path, &temp)));
            }
            notifier.send(Event::ImportDone);
        });
    }

    pub fn show_error(&mut self, text: String) {
        self.message = Some(Message { text, is_error: true });
    }

    pub fn is_playing(&self) -> bool {
        self.playback.is_some()
    }

    pub fn pause(&mut self) {
        self.playback = None;
    }

    pub fn toggle_playback(&mut self) {
        if self.playback.take().is_some() || self.timeline.clips.is_empty() {
            return;
        }
        if self.timeline.at_end() {
            self.timeline.seek(0.0);
        }
        self.playback_count += 1;
        let id = self.playback_count;
        let notifier = self.notifier.clone();
        let playback = Playback::start(&self.timeline, self.preview_size(), self.playback_speed, move |ended| {
            notifier.send(Event::Playback { id, ended });
        });
        self.playback = Some((id, playback));
        self.wanted_still = None;
    }

    pub fn set_playback_speed(&mut self, speed: f64) {
        self.playback_speed = speed;
        if self.is_playing() {
            self.pause();
            self.toggle_playback();
        }
    }

    /// Size of the canvas in pixels.
    fn preview_size(&self) -> (u32, u32) {
        let canvas = self.canvas();
        let px = |v: f32| ((v * self.scale).round() as u32).max(2);
        let (w, h) = (px(canvas.w), px(canvas.h));
        if w > MAX_PREVIEW.0 || h > MAX_PREVIEW.1 { fit(w, h, MAX_PREVIEW.0, MAX_PREVIEW.1) } else { (w, h) }
    }

    /// Makes the preview show the frame under the playhead.
    pub fn refresh_frame(&mut self) {
        if self.is_playing() || self.size.0 <= 0.0 {
            return;
        }
        let Some((index, frame)) = self.timeline.current() else {
            self.frame = None;
            self.wanted_still = None;
            return;
        };
        let clip = &self.timeline.clips[index];
        let max = self.preview_size();
        let size = fit(clip.media.width, clip.media.height, max.0, max.1);
        // Cut points and speed don't change how a frame looks.
        let same = self.wanted_still.as_ref().is_some_and(|w| {
            w.clip.media == clip.media && w.size == size && (w.frame == frame || clip.media.is_picture)
        });
        if !same {
            let request = StillRequest { clip: clip.clone(), frame, size };
            self.wanted_still = Some(request.clone());
            self.stills.request(request);
        }
    }

    pub fn handle_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Imported(Ok(media)) => self.timeline.add(Arc::new(media)),
                Event::Imported(Err(e)) => self.show_error(e),
                Event::ImportDone => self.importing -= 1,
                Event::Still(request, image) => {
                    if self.wanted_still.as_ref() == Some(&request) {
                        self.frame = image;
                    }
                }
                Event::Playback { id, ended } => self.handle_playback(id, ended),
                Event::Progress(value) => self.export.set_progress(value),
                Event::Exported(result) => {
                    self.export.finished();
                    match result {
                        Ok(Some(path)) => {
                            self.export.open = false;
                            let text = format!("Saved: {}", path.display());
                            self.message = Some(Message { text, is_error: false });
                        }
                        Ok(None) => {}
                        Err(e) => self.show_error(e),
                    }
                }
            }
        }
    }

    fn handle_playback(&mut self, id: u64, ended: bool) {
        let Some((current, playback)) = &self.playback else {
            return;
        };
        if *current != id {
            return;
        }
        if let Some((time, image)) = playback.take_frame() {
            let row = |timeline: &Timeline| timeline.current().map(|(i, _)| i);
            let before = row(&self.timeline);
            self.timeline.seek(time);
            self.frame = Some(image);
            self.follow_time();
            // Otherwise the other rows couldn't be reached while playing.
            if row(&self.timeline) != before {
                self.follow_row();
            }
        }
        if ended {
            self.playback = None;
            self.timeline.seek(f64::MAX);
        }
    }
}
