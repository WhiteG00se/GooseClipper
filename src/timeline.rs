use std::sync::Arc;

use crate::media::Media;

pub const PICTURE_SECONDS: f64 = 5.0;
/// Keeps rounding errors from landing one frame early.
const EPSILON: f64 = 1e-3;

/// A piece of a video, or a picture shown for some time.
/// Cut points are whole source frames, so preview and export always agree.
#[derive(Clone, PartialEq)]
pub struct Clip {
    pub media: Arc<Media>,
    pub first: i64,
    /// Exclusive.
    pub end: i64,
    pub speed: f64,
    pub muted: bool,
}

impl Clip {
    pub fn new(media: Arc<Media>) -> Self {
        let end = if media.is_picture {
            (PICTURE_SECONDS * media.fps.value()).round() as i64
        } else {
            media.frames
        };
        Self { media, first: 0, end, speed: 1.0, muted: false }
    }

    /// Source frames shown per second.
    pub fn frame_rate(&self) -> f64 {
        self.media.fps.value() * self.speed
    }

    pub fn duration(&self) -> f64 {
        (self.end - self.first) as f64 / self.frame_rate()
    }

    /// The source frame shown `offset` seconds into the clip.
    pub fn frame_at(&self, offset: f64) -> i64 {
        let frame = self.first + (offset * self.frame_rate() + EPSILON).floor() as i64;
        frame.clamp(self.first, self.end - 1)
    }

    pub fn offset_of(&self, frame: i64) -> f64 {
        (frame - self.first) as f64 / self.frame_rate()
    }

    pub fn has_sound(&self) -> bool {
        self.media.audio.is_some() && !self.muted
    }
}

/// How far a button moves the playhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Frame,
    FiveFrames,
    Second,
    FiveSeconds,
    /// To the start or end of the row, then of the next one.
    Row,
}

impl Step {
    pub const ALL: [Self; 5] =
        [Self::Frame, Self::FiveFrames, Self::Second, Self::FiveSeconds, Self::Row];

    pub fn label(self) -> &'static str {
        match self {
            Self::Frame => "1 frame",
            Self::FiveFrames => "5 frames",
            Self::Second => "1 second",
            Self::FiveSeconds => "5 seconds",
            Self::Row => "Start / end of row",
        }
    }

    /// For the buttons.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Frame => "1f",
            Self::FiveFrames => "5f",
            Self::Second => "1s",
            Self::FiveSeconds => "5s",
            Self::Row => "row",
        }
    }
}

#[derive(Default)]
pub struct Timeline {
    pub clips: Vec<Clip>,
    /// Seconds. The clip under it is the one the buttons apply to.
    pub playhead: f64,
    undo: Vec<Vec<Clip>>,
    redo: Vec<Vec<Clip>>,
}

impl Timeline {
    pub fn duration(&self) -> f64 {
        self.start_of(self.clips.len())
    }

    pub fn start_of(&self, index: usize) -> f64 {
        self.clips[..index].iter().map(Clip::duration).sum()
    }

    /// The clip at `time` and the seconds into it. The end belongs to the last clip.
    pub fn locate(&self, time: f64) -> Option<(usize, f64)> {
        let mut start = 0.0;
        for (i, clip) in self.clips.iter().enumerate() {
            let offset = time - start;
            if i + 1 == self.clips.len() || offset * clip.frame_rate() + EPSILON < (clip.end - clip.first) as f64 {
                return Some((i, offset.max(0.0)));
            }
            start += clip.duration();
        }
        None
    }

    /// The clip under the playhead and its source frame.
    pub fn current(&self) -> Option<(usize, i64)> {
        self.locate(self.playhead).map(|(i, offset)| (i, self.clips[i].frame_at(offset)))
    }

    pub fn at_end(&self) -> bool {
        self.playhead >= self.duration() - EPSILON
    }

    pub fn seek(&mut self, time: f64) {
        self.playhead = time.clamp(0.0, self.duration());
    }

    pub fn seek_to_frame(&mut self, index: usize, frame: i64) {
        self.playhead = self.start_of(index) + self.clips[index].offset_of(frame);
    }

    pub fn step(&mut self, step: Step, forward: bool) {
        match step {
            Step::Frame => self.step_frame(forward),
            Step::FiveFrames => (0..5).for_each(|_| self.step_frame(forward)),
            Step::Second => self.seek(self.playhead + if forward { 1.0 } else { -1.0 }),
            Step::FiveSeconds => self.seek(self.playhead + if forward { 5.0 } else { -5.0 }),
            Step::Row => self.step_row(forward),
        }
    }

    fn step_row(&mut self, forward: bool) {
        let Some((i, frame)) = self.current() else {
            return;
        };
        if forward {
            let at_last = frame == self.clips[i].end - 1;
            let row = (i + usize::from(at_last)).min(self.clips.len() - 1);
            self.seek_to_frame(row, self.clips[row].end - 1);
        } else {
            let at_first = frame == self.clips[i].first;
            self.playhead = self.start_of(i.saturating_sub(usize::from(at_first)));
        }
    }

    fn step_frame(&mut self, forward: bool) {
        let Some((i, frame)) = self.current() else {
            return;
        };
        let clip = &self.clips[i];
        if forward && frame + 1 < clip.end {
            self.seek_to_frame(i, frame + 1);
        } else if forward && i + 1 < self.clips.len() {
            self.playhead = self.start_of(i + 1);
        } else if !forward && frame > clip.first {
            self.seek_to_frame(i, frame - 1);
        } else if !forward && i > 0 {
            self.seek_to_frame(i - 1, self.clips[i - 1].end - 1);
        }
    }

    pub fn add(&mut self, media: Arc<Media>) {
        self.edit(|clips| clips.push(Clip::new(media)));
    }

    /// Cuts before the shown frame.
    pub fn split(&mut self) {
        let Some((i, frame)) = self.current().filter(|&(i, f)| f > self.clips[i].first) else {
            return;
        };
        self.edit(|clips| {
            let mut second = clips[i].clone();
            clips[i].end = frame;
            second.first = frame;
            if second.media.is_picture {
                second.end -= frame;
                second.first = 0;
            }
            clips.insert(i + 1, second);
        });
        self.playhead = self.start_of(i + 1);
    }

    /// Keeps the shown frame if it belongs to another clip.
    pub fn delete(&mut self, index: usize) {
        // Fast clicks can arrive before the removed row is gone from the screen.
        let Some((current, frame)) = self.current().filter(|_| index < self.clips.len()) else {
            return;
        };
        self.edit(|clips| drop(clips.remove(index)));
        if index == current {
            self.playhead = self.start_of(index);
        } else {
            self.seek_to_frame(current - usize::from(index < current), frame);
        }
    }

    /// Moves a clip so that it ends up before the clip that is now at `gap`.
    pub fn move_clip(&mut self, from: usize, gap: usize) {
        let to = if gap > from { gap - 1 } else { gap };
        if to != from {
            self.edit(|clips| {
                let clip = clips.remove(from);
                clips.insert(to, clip);
            });
        }
        self.playhead = self.start_of(to);
    }

    /// Changes a clip, keeping the shown frame if it still exists.
    pub fn change(&mut self, index: usize, change: impl FnOnce(&mut Clip)) {
        if let Some((current, frame)) = self.current().filter(|_| index < self.clips.len()) {
            self.edit(|clips| change(&mut clips[index]));
            let clip = &self.clips[current];
            self.seek_to_frame(current, frame.clamp(clip.first, clip.end - 1));
        }
    }

    pub fn change_current(&mut self, change: impl FnOnce(&mut Clip)) {
        if let Some((index, _)) = self.current() {
            self.change(index, change);
        }
    }

    fn edit(&mut self, change: impl FnOnce(&mut Vec<Clip>)) {
        let before = self.clips.clone();
        change(&mut self.clips);
        self.commit(before);
    }

    /// Makes everything since `before` one undo step.
    pub fn commit(&mut self, before: Vec<Clip>) {
        if before != self.clips {
            self.undo.push(before);
            self.redo.clear();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(clips) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.clips, clips));
            self.seek(self.playhead);
        }
    }

    pub fn redo(&mut self) {
        if let Some(clips) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.clips, clips));
            self.seek(self.playhead);
        }
    }
}

/// The part of the clips between two times, cut before the frames shown then, and its start.
pub fn slice(clips: &[Clip], from: f64, to: f64) -> (Vec<Clip>, f64) {
    let mut out = Vec::new();
    let mut begin = 0.0;
    let mut start = 0.0;
    for clip in clips {
        let rate = clip.frame_rate();
        let frames = (clip.end - clip.first) as f64;
        let cut = |time: f64| ((time - start) * rate + EPSILON).floor().clamp(0.0, frames) as i64;
        let (first, end) = (cut(from), cut(to));
        if first < end {
            if out.is_empty() {
                begin = start + first as f64 / rate;
            }
            out.push(Clip { first: clip.first + first, end: clip.first + end, ..clip.clone() });
        }
        start += clip.duration();
    }
    (out, begin)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::media::{ColorInfo, Fps};

    pub fn media(id: u64, frames: i64, is_picture: bool) -> Arc<Media> {
        let unknown = || "unknown".to_string();
        Arc::new(Media {
            id,
            name: format!("{id}"),
            source: format!("{id}.mp4").into(),
            input: format!("{id}.mp4").into(),
            is_picture,
            video_index: 0,
            width: 1920,
            height: 1080,
            fps: Fps::DEFAULT,
            frames,
            color: ColorInfo {
                pix_fmt: "yuv420p".into(),
                range: unknown(),
                space: unknown(),
                transfer: unknown(),
                primaries: unknown(),
            },
            audio: None,
            thumbnail: None,
        })
    }

    fn ranges(t: &Timeline) -> Vec<(u64, i64, i64)> {
        t.clips.iter().map(|c| (c.media.id, c.first, c.end)).collect()
    }

    #[test]
    fn split_delete_move_undo() {
        let mut t = Timeline::default();
        t.add(media(1, 300, false));
        t.add(media(2, i64::MAX, true));
        assert_eq!(t.duration(), 15.0);

        t.seek(4.0);
        t.split();
        assert_eq!(ranges(&t), [(1, 0, 120), (1, 120, 300), (2, 0, 150)]);
        assert_eq!(t.current(), Some((1, 120)));
        t.split(); // Nothing left of the cut
        assert_eq!(t.clips.len(), 3);

        t.seek(11.0);
        t.split();
        assert_eq!(ranges(&t)[2..], [(2, 0, 30), (2, 0, 120)]);
        t.undo();

        t.move_clip(0, 3);
        assert_eq!(ranges(&t), [(1, 120, 300), (2, 0, 150), (1, 0, 120)]);
        t.seek(7.0);
        assert_eq!(t.current(), Some((1, 30)));
        t.delete(3); // No such clip
        t.delete(0);
        assert_eq!(t.current(), Some((0, 30)));
        assert_eq!(ranges(&t), [(2, 0, 150), (1, 0, 120)]);
        t.undo();
        t.undo();
        assert_eq!(ranges(&t), [(1, 0, 120), (1, 120, 300), (2, 0, 150)]);
        t.redo();
        assert_eq!(ranges(&t), [(1, 120, 300), (2, 0, 150), (1, 0, 120)]);
        assert!(t.can_redo());
    }

    #[test]
    fn steps_through_every_frame() {
        let mut t = Timeline::default();
        t.add(media(1, 7, false));
        t.add(media(2, 5, false));
        t.change_current(|c| c.speed = 0.75);
        t.seek(0.0);
        t.change_current(|c| c.speed = 1.5);
        let mut seen = vec![t.current().unwrap()];
        for _ in 0..11 {
            t.step(Step::Frame, true);
            seen.push(t.current().unwrap());
        }
        let all: Vec<_> = (0..7).map(|f| (0, f)).chain((0..5).map(|f| (1, f))).collect();
        assert_eq!(seen, all);
        t.step(Step::Frame, true);
        assert_eq!(t.current(), Some((1, 4)));
        for expected in all.iter().rev().skip(1) {
            t.step(Step::Frame, false);
            assert_eq!(t.current(), Some(*expected));
        }
    }

    #[test]
    fn takes_larger_steps() {
        let mut t = Timeline::default();
        t.add(media(1, 100, false));
        t.add(media(2, 50, false));
        for (step, forward, expected) in [
            (Step::FiveFrames, true, (0, 5)),
            (Step::Second, true, (0, 35)),
            (Step::Row, true, (0, 99)),
            (Step::FiveFrames, true, (1, 4)),
            (Step::Second, false, (0, 74)),
            (Step::Row, true, (0, 99)),
            (Step::Row, true, (1, 49)),
            (Step::Row, true, (1, 49)),
            (Step::Row, false, (1, 0)),
            (Step::Row, false, (0, 0)),
            (Step::Second, false, (0, 0)),
        ] {
            t.step(step, forward);
            assert_eq!(t.current(), Some(expected), "{step:?} {forward}");
        }
    }

    #[test]
    fn slices_at_whole_frames() {
        let mut t = Timeline::default();
        t.add(media(1, 100, false));
        t.add(media(2, 60, false));
        t.change(1, |c| (c.first, c.speed) = (20, 2.0));
        let cut = |from, to| {
            let (clips, begin) = slice(&t.clips, from, to);
            let ranges: Vec<_> = clips.iter().map(|c| (c.media.id, c.first, c.end)).collect();
            (ranges, (begin * 30.0).round())
        };
        assert_eq!(cut(1.01, f64::INFINITY), (vec![(1, 30, 100), (2, 20, 60)], 30.0));
        assert_eq!(cut(0.0, 1.0), (vec![(1, 0, 30)], 0.0));
        assert_eq!(cut(100.0 / 30.0, 110.0 / 30.0), (vec![(2, 20, 40)], 100.0));
    }

    #[test]
    fn changing_another_clip_keeps_the_shown_frame() {
        let mut t = Timeline::default();
        t.add(media(1, 100, false));
        t.add(media(2, 50, false));
        t.seek_to_frame(1, 20);
        t.change(0, |c| c.speed = 4.0);
        assert_eq!((t.clips[0].speed, t.current()), (4.0, Some((1, 20))));
    }
}
