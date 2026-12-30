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
use crate::player::{Player, PlayerEvent};
use crate::timeline::{Step, Timeline};

/// Posted when a background thread has sent an `Event`.
pub const WM_APP_EVENT: u32 = WM_APP + 1;
/// Larger previews would be slow without looking much better.
const MAX_PREVIEW: (u32, u32) = (1920, 1080);

pub enum Event {
    Imported(Result<Media, String>),
    ImportDone,
    Player(PlayerEvent),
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
    playing: bool,
    play_size: (u32, u32),
    player: Player,
    /// `(media_id, frame, max_size, scrubbing)` last requested while paused.
    shown_still: Option<(u64, i64, (u32, u32), bool)>,
    temp: TempDir,
}

impl App {
    pub fn new(hwnd: HWND) -> Result<Self, String> {
        let (tx, events) = channel();
        let notifier = Notifier { tx, hwnd: hwnd.0 as isize };
        let player_notifier = notifier.clone();
        Ok(Self {
            timeline: Timeline::default(),
            view: View::default(),
            drag: None,
            playback_speed: 1.0,
            steps: [Step::FiveSeconds, Step::Row],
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
            playing: false,
            play_size: (0, 0),
            player: Player::new(move |event| player_notifier.send(Event::Player(event))),
            shown_still: None,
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
        self.playing
    }

    pub fn pause(&mut self) {
        if self.playing {
            self.playing = false;
            self.player.pause();
        }
    }

    pub fn toggle_playback(&mut self) {
        if self.is_playing() || self.timeline.clips.is_empty() {
            self.pause();
            return;
        }
        if self.timeline.at_end() {
            self.timeline.seek(0.0);
        }
        self.play_from_playhead();
    }

    /// Plays or jumps playback to the current playhead without restarting readers.
    pub fn play_from_playhead(&mut self) {
        let size = self.preview_size();
        self.play_size = size;
        self.playing = true;
        self.shown_still = None;
        self.player.play(&self.timeline, size, self.playback_speed);
    }

    pub fn set_playback_speed(&mut self, speed: f64) {
        self.playback_speed = speed;
        if self.is_playing() {
            self.play_from_playhead();
        }
    }

    pub fn clear_shown_still(&mut self) {
        self.shown_still = None;
    }

    pub fn sync_open_media(&self) {
        self.player.retain_media(&self.timeline.clips);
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
        if self.size.0 <= 0.0 {
            return;
        }
        let max = self.preview_size();
        if self.is_playing() {
            if max != self.play_size {
                self.play_from_playhead();
            }
            return;
        }
        let Some((index, frame)) = self.timeline.current() else {
            self.frame = None;
            self.shown_still = None;
            self.player.pause();
            return;
        };
        let clip = &self.timeline.clips[index];
        let scrubbing = matches!(self.drag, Some(Drag::Scrub { moved: true, .. } | Drag::Trim(_)));
        let key = (clip.media.id, if clip.media.is_picture { 0 } else { frame }, max, scrubbing);
        if self.shown_still != Some(key) {
            self.shown_still = Some(key);
            self.player.show(&self.timeline, max, scrubbing);
        }
    }

    pub fn handle_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Imported(Ok(media)) => {
                    let media = Arc::new(media);
                    self.player.prepare(media.clone());
                    self.timeline.add(media);
                }
                Event::Imported(Err(e)) => self.show_error(e),
                Event::ImportDone => self.importing -= 1,
                Event::Player(event) => self.handle_player(event),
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

    fn handle_player(&mut self, event: PlayerEvent) {
        match event {
            PlayerEvent::Frame => {
                if let Some((time, image)) = self.player.take_frame() {
                    let hold_playhead = matches!(self.drag, Some(Drag::Scrub { moved: true, .. }));
                    if let Some(time) = time
                        && self.is_playing()
                        && !hold_playhead
                    {
                        let row = |timeline: &Timeline| timeline.current().map(|(i, _)| i);
                        let before = row(&self.timeline);
                        self.timeline.seek(time);
                        self.follow_time();
                        // Otherwise the other rows couldn't be reached while playing.
                        if row(&self.timeline) != before {
                            self.follow_row();
                        }
                    }
                    self.frame = Some(image);
                }
            }
            PlayerEvent::Ended(rev) => {
                if self.is_playing() && self.player.generation() == rev {
                    self.playing = false;
                    self.timeline.seek(f64::MAX);
                }
            }
        }
    }
}
