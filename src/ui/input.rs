use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DELETE, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_M, VK_O, VK_RIGHT, VK_S,
    VK_SPACE, VK_Y, VK_Z,
};

use super::paint::SPEEDS;
use super::state::{Action, App, Popup};
use super::widgets::Hit;
use crate::timeline::{Step, Timeline};

const PICTURE_STEP: f64 = 0.5;

impl App {
    pub fn hit_test(&self, x: f32, y: f32) -> Option<Hit> {
        self.zones.iter().rev().find(|z| z.rect.contains(x, y)).map(|z| z.id)
    }

    pub fn click(&mut self, x: f32, y: f32) -> Action {
        self.message = None;
        let hit = self.hit_test(x, y);
        let popup = self.popup.take();
        if let (Some(Hit::PopupItem(index)), Some(kind)) = (hit, popup) {
            match kind {
                Popup::PlaybackSpeed => self.set_playback_speed(SPEEDS[index]),
                Popup::ClipSpeed(row) => self.timeline.change(row, |clip| clip.speed = SPEEDS[index]),
                Popup::Step { big, .. } => self.steps[usize::from(big)] = Step::ALL[index],
                Popup::ExportSize | Popup::ExportFps => self.choose_export_option(kind, index),
            }
            return Action::None;
        }
        let Some(hit) = hit else {
            return Action::None;
        };
        // A click on the button of an open list only closes it.
        let toggle = |kind: Popup| (popup != Some(kind)).then_some(kind);
        match hit {
            Hit::Minimize => return Action::Minimize,
            Hit::Maximize => return Action::Maximize,
            Hit::Close => return Action::Close,
            Hit::AddFiles => return Action::AddFiles,
            Hit::StartExport => return Action::SaveAs,
            Hit::PlaybackSpeed => self.popup = toggle(Popup::PlaybackSpeed),
            Hit::ClipSpeed(index) => {
                self.pause();
                self.popup = toggle(Popup::ClipSpeed(index));
            }
            Hit::ExportSize => self.popup = toggle(Popup::ExportSize),
            Hit::ExportFps => self.popup = toggle(Popup::ExportFps),
            Hit::PlayPause => self.toggle_playback(),
            Hit::Step { big, forward } => self.step(big, forward),
            Hit::Ruler | Hit::Clip(_) | Hit::TrimStart(_) | Hit::TrimEnd(_) => self.start_drag(hit, x, y),
            Hit::OpenExport => self.open_export(),
            Hit::CloseExport => self.export.open = false,
            Hit::ExportVideoTab => self.export.show_tab(true),
            Hit::ExportPictureTab => self.export.show_tab(false),
            Hit::ExportFormat(format) => self.export.choose_format(format),
            Hit::CancelExport => self.export.cancel(),
            Hit::PopupItem(_) | Hit::Blocker => {}
            _ => self.edit(hit),
        }
        Action::None
    }

    /// Opens the choice of steps.
    pub fn right_click(&mut self, x: f32, y: f32) {
        let popup = self.popup.take();
        if let Some(Hit::Step { big, forward }) = self.hit_test(x, y) {
            let kind = Popup::Step { big, forward };
            self.popup = (popup != Some(kind)).then_some(kind);
        }
    }

    /// Changes that need the playback to stop first.
    fn edit(&mut self, hit: Hit) {
        self.pause();
        match hit {
            Hit::Undo => {
                self.timeline.undo();
                self.sync_open_media();
            }
            Hit::Redo => {
                self.timeline.redo();
                self.sync_open_media();
            }
            Hit::Split => self.timeline.split(),
            Hit::Delete(index) => {
                let is_current = self.timeline.current().is_some_and(|(i, _)| i == index);
                self.timeline.delete(index);
                self.sync_open_media();
                if !is_current {
                    // The rows stay where they are, to remove more of them.
                    return;
                }
            }
            Hit::Mute => self.timeline.change_current(|clip| clip.muted = !clip.muted && clip.media.audio.is_some()),
            Hit::Shorter => self.change_picture_length(-1.0),
            Hit::Longer => self.change_picture_length(1.0),
            _ => return,
        }
        self.follow_playhead();
    }

    fn change_picture_length(&mut self, steps: f64) {
        self.timeline.change_current(|clip| {
            // To the next multiple of the step
            let now = clip.duration() / PICTURE_STEP;
            let next = if steps > 0.0 { (now + 0.01).floor() + 1.0 } else { (now - 0.01).ceil() - 1.0 };
            clip.end = ((next.max(1.0) * PICTURE_STEP) * clip.frame_rate()).round() as i64;
        });
    }

    pub fn key(&mut self, key: u16, ctrl: bool) -> Action {
        if self.drag.is_some() {
            return Action::None;
        }
        let key = VIRTUAL_KEY(key);
        if key == VK_ESCAPE && self.popup.take().is_some() {
            return Action::None;
        }
        if self.export.open {
            if key == VK_ESCAPE && !self.export.is_running() {
                self.export.open = false;
            }
            return Action::None;
        }
        self.popup = None;
        match (key, ctrl) {
            (VK_O, true) => return Action::AddFiles,
            (VK_Z, true) => self.edit(Hit::Undo),
            (VK_Y, true) => self.edit(Hit::Redo),
            (VK_SPACE, false) => self.toggle_playback(),
            (VK_LEFT, big) => self.step(big, false),
            (VK_RIGHT, big) => self.step(big, true),
            (VK_S, false) => self.edit(Hit::Split),
            (VK_M, false) => self.edit(Hit::Mute),
            (VK_DELETE, false) => {
                if let Some((index, _)) = self.timeline.current() {
                    self.edit(Hit::Delete(index));
                }
            }
            (VK_HOME, false) => self.move_playhead(|timeline| timeline.seek(0.0)),
            (VK_END, false) => self.move_playhead(|timeline| timeline.seek(f64::MAX)),
            _ => {}
        }
        Action::None
    }

    fn step(&mut self, big: bool, forward: bool) {
        let step = self.steps[usize::from(big)];
        self.move_playhead(|timeline| timeline.step(step, forward));
    }

    /// Goes on playing from the new position if it was playing before.
    fn move_playhead(&mut self, change: impl FnOnce(&mut Timeline)) {
        change(&mut self.timeline);
        self.follow_playhead();
        if self.timeline.at_end() {
            self.pause();
        } else if self.is_playing() {
            self.play_from_playhead();
        }
    }
}
