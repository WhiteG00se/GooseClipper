//! Unified in-process preview player: playback, seeking, scrubbing, and frame stepping.

mod audio;
mod av;
mod cache;
#[cfg(test)]
mod tests;
mod video;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use audio::{AudioClock, AudioEngine, ClockPos};
use video::{FetchResult, PreparedClip, VideoPool, prepare_clip_offthread};

use crate::media::{Image, Media};
use crate::timeline::{Clip, Timeline, slice};

/// Cap preview frame presentation rate to match typical displays.
const MAX_PRESENT_FPS: f64 = 60.0;
const PREPARE_NEXT_LEAD: f64 = 1.5;

pub enum PlayerEvent {
    Frame,
    Ended(u64),
}

enum VideoCmd {
    Show { rev: u64, clips: Vec<Clip>, playhead: f64, max_size: (u32, u32), scrubbing: bool },
    Play { rev: u64, clips: Vec<Clip>, playhead: f64, max_size: (u32, u32), speed: f64 },
    Pause,
    Shutdown,
}

#[derive(Default)]
struct VideoMailbox {
    cmd: Option<VideoCmd>,
    prepare: Vec<Arc<Media>>,
    retain: Option<Vec<u64>>,
}

/// Latest frame ready for the window, tagged with its `rev` so stale frames never undo jumps.
type Output = Mutex<Option<(u64, Option<f64>, Arc<Image>)>>;

pub struct Player {
    rev: Arc<AtomicU64>,
    mailbox: Arc<(Mutex<VideoMailbox>, Condvar)>,
    audio: AudioEngine,
    output: Arc<Output>,
}

impl Player {
    pub fn new(notify: impl Fn(PlayerEvent) + Send + 'static) -> Self {
        let rev = Arc::new(AtomicU64::new(1));
        let audio = AudioEngine::new(rev.clone());
        let mailbox = Arc::new((Mutex::new(VideoMailbox::default()), Condvar::new()));
        let output = Arc::new(Mutex::new(None));

        let (r, mb, clk, out) = (rev.clone(), mailbox.clone(), audio.clock.clone(), output.clone());
        std::thread::spawn(move || video_thread(r, &mb, &clk, &out, notify));
        Self { rev, mailbox, audio, output }
    }

    pub fn generation(&self) -> u64 {
        self.rev.load(Ordering::Relaxed)
    }

    /// Pre-opens demuxers/decoders in the background right when a file is imported.
    pub fn prepare(&self, media: Arc<Media>) {
        self.audio.prepare(media.clone());
        self.mailbox.0.lock().unwrap().prepare.push(media);
        self.mailbox.1.notify_one();
    }

    /// Closes open readers for files removed from the timeline.
    pub fn retain_media(&self, clips: &[Clip]) {
        let mut ids: Vec<u64> = clips.iter().map(|c| c.media.id).collect();
        ids.sort_unstable();
        ids.dedup();
        self.audio.retain_media(ids.clone());
        self.mailbox.0.lock().unwrap().retain = Some(ids);
        self.mailbox.1.notify_one();
    }

    /// Shows the frame under the playhead (paused or scrubbing). Does not overwrite the playhead.
    pub fn show(&self, timeline: &Timeline, max_size: (u32, u32), scrubbing: bool) {
        let rev = self.bump_rev();
        self.audio.pause();
        self.send_video(VideoCmd::Show {
            rev,
            clips: timeline.clips.clone(),
            playhead: timeline.playhead,
            max_size,
            scrubbing,
        });
    }

    /// Starts or seeks continuous playback from the current playhead.
    pub fn play(&self, timeline: &Timeline, max_size: (u32, u32), speed: f64) -> u64 {
        let rev = self.bump_rev();
        let (play_clips, _) = slice(&timeline.clips, timeline.playhead, f64::INFINITY);
        self.audio.play(rev, play_clips, speed);
        self.send_video(VideoCmd::Play {
            rev,
            clips: timeline.clips.clone(),
            playhead: timeline.playhead,
            max_size,
            speed,
        });
        rev
    }

    /// Stops playback immediately while keeping open readers and the frame cache warm.
    pub fn pause(&self) {
        let _ = self.bump_rev();
        self.audio.pause();
        self.send_video(VideoCmd::Pause);
    }

    pub fn take_frame(&self) -> Option<(Option<f64>, Arc<Image>)> {
        let current = self.generation();
        let (rev, time, image) = self.output.lock().unwrap().take()?;
        (rev == current).then_some((time, image))
    }

    fn bump_rev(&self) -> u64 {
        let next = self.rev.fetch_add(1, Ordering::Relaxed) + 1;
        // Drop any queued frame from the previous generation before notifying the workers.
        *self.output.lock().unwrap() = None;
        next
    }

    fn send_video(&self, cmd: VideoCmd) {
        self.mailbox.0.lock().unwrap().cmd = Some(cmd);
        self.mailbox.1.notify_one();
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.bump_rev();
        self.audio.pause();
        self.send_video(VideoCmd::Shutdown);
    }
}

fn video_thread(
    rev_atom: Arc<AtomicU64>,
    mailbox: &(Mutex<VideoMailbox>, Condvar),
    clock: &AudioClock,
    output: &Output,
    notify: impl Fn(PlayerEvent),
) {
    let mut pool = VideoPool::new();
    loop {
        let (cmd, prepares, retain) = {
            let mut mb = mailbox.0.lock().unwrap();
            while mb.cmd.is_none() && mb.prepare.is_empty() && mb.retain.is_none() {
                mb = mailbox.1.wait(mb).unwrap();
            }
            (mb.cmd.take(), std::mem::take(&mut mb.prepare), mb.retain.take())
        };
        if let Some(ids) = retain {
            pool.retain_media(&ids);
        }
        // Handle urgent playback/show commands before background import pre-opening.
        match cmd {
            Some(VideoCmd::Shutdown) => return,
            Some(VideoCmd::Pause) => {}
            Some(VideoCmd::Show { rev, clips, playhead, max_size, scrubbing }) => {
                handle_show(&rev_atom, rev, &clips, playhead, max_size, scrubbing, &mut pool, output, &notify);
            }
            Some(VideoCmd::Play { rev, clips, playhead, max_size, speed }) => {
                handle_play(&rev_atom, rev, &clips, playhead, max_size, speed, &mut pool, clock, output, &notify);
            }
            None => {}
        }
        let mut iter = prepares.into_iter();
        while let Some(media) = iter.next() {
            if mailbox.0.lock().unwrap().cmd.is_some() {
                let mut mb = mailbox.0.lock().unwrap();
                let mut rest = vec![media];
                rest.extend(iter);
                rest.extend(std::mem::take(&mut mb.prepare));
                mb.prepare = rest;
                break;
            }
            pool.prepare(&media);
        }
    }
}

fn publish(
    rev_atom: &AtomicU64,
    rev: u64,
    output: &Output,
    time: Option<f64>,
    image: Arc<Image>,
    notify: &impl Fn(PlayerEvent),
) {
    if rev_atom.load(Ordering::Relaxed) != rev {
        return;
    }
    *output.lock().unwrap() = Some((rev, time, image));
    notify(PlayerEvent::Frame);
}

#[allow(clippy::too_many_arguments)]
fn handle_show(
    rev_atom: &AtomicU64,
    rev: u64,
    clips: &[Clip],
    playhead: f64,
    max_size: (u32, u32),
    scrubbing: bool,
    pool: &mut VideoPool,
    output: &Output,
    notify: &impl Fn(PlayerEvent),
) {
    if rev_atom.load(Ordering::Relaxed) != rev {
        return;
    }
    let Some((index, offset)) = locate(clips, playhead) else {
        return;
    };
    let clip = &clips[index];
    let target = clip.frame_at(offset);
    match pool.fetch_frame(&clip.media, target, false, Some((rev_atom, rev)), scrubbing) {
        FetchResult::Exact { transform, frame } | FetchResult::Partial { transform, frame } => {
            if let Some(image) = pool.to_image(&clip.media, transform, &frame, max_size) {
                publish(rev_atom, rev, output, None, image, notify);
            }
        }
        FetchResult::Canceled | FetchResult::Empty => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_play(
    rev_atom: &Arc<AtomicU64>,
    rev: u64,
    clips: &[Clip],
    playhead: f64,
    max_size: (u32, u32),
    speed: f64,
    pool: &mut VideoPool,
    clock: &AudioClock,
    output: &Output,
    notify: &impl Fn(PlayerEvent),
) {
    let (play_clips, begin) = slice(clips, playhead, f64::INFINITY);
    if play_clips.is_empty() {
        if rev_atom.load(Ordering::Relaxed) == rev {
            notify(PlayerEvent::Ended(rev));
        }
        return;
    }
    let total_timeline: f64 = play_clips.iter().map(Clip::duration).sum();
    let total_real = total_timeline / speed;

    let first_clip = &play_clips[0];
    let first_frame = first_clip.first;
    match pool.fetch_frame(&first_clip.media, first_frame, false, Some((rev_atom, rev)), false) {
        FetchResult::Exact { transform, frame } => {
            if rev_atom.load(Ordering::Relaxed) != rev {
                return;
            }
            if let Some(image) = pool.to_image(&first_clip.media, transform, &frame, max_size) {
                publish(rev_atom, rev, output, Some(begin), image, notify);
            }
        }
        FetchResult::Canceled => return,
        FetchResult::Partial { .. } | FetchResult::Empty => {}
    }
    if rev_atom.load(Ordering::Relaxed) != rev {
        return;
    }
    clock.mark_video_ready(rev);

    let mut last_shown = Some((0usize, first_frame));
    let mut last_present = Instant::now();
    let min_interval = Duration::from_secs_f64(1.0 / MAX_PRESENT_FPS);
    let mut prepared_clip: Option<usize> = None;
    let prepared_slot: Arc<Mutex<Option<PreparedClip>>> = Arc::new(Mutex::new(None));
    let prepare_busy = Arc::new(AtomicBool::new(false));

    while rev_atom.load(Ordering::Relaxed) == rev {
        if let Some(ready) = prepared_slot.lock().unwrap().take() {
            pool.adopt_prepared(ready);
        }
        let elapsed_real = match clock.now(rev) {
            ClockPos::Waiting => {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            ClockPos::Ended => {
                if rev_atom.load(Ordering::Relaxed) == rev {
                    notify(PlayerEvent::Ended(rev));
                }
                return;
            }
            ClockPos::Playing(t) => t,
        };
        if elapsed_real >= total_real {
            if rev_atom.load(Ordering::Relaxed) == rev {
                notify(PlayerEvent::Ended(rev));
            }
            return;
        }
        let elapsed_timeline = (elapsed_real * speed).min(total_timeline);
        let Some((clip_idx, offset)) = locate(&play_clips, elapsed_timeline) else {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        };
        let clip = &play_clips[clip_idx];
        let target = clip.frame_at(offset);

        // Pre-position the next clip on a background thread (at most one in flight).
        let remaining_real = (clip.duration() - offset) / speed;
        if clip_idx + 1 < play_clips.len()
            && remaining_real <= PREPARE_NEXT_LEAD
            && prepared_clip != Some(clip_idx + 1)
            && !prepare_busy.load(Ordering::Relaxed)
        {
            let next = play_clips[clip_idx + 1].clone();
            let contiguous = next.media.id == clip.media.id && next.first == clip.end;
            if !contiguous && !prepare_busy.swap(true, Ordering::Acquire) {
                let bg_rev = rev_atom.clone();
                let bg_slot = prepared_slot.clone();
                let bg_busy = prepare_busy.clone();
                std::thread::spawn(move || {
                    if let Some(ready) = prepare_clip_offthread(&next, (&bg_rev, rev))
                        && bg_rev.load(Ordering::Relaxed) == rev
                    {
                        *bg_slot.lock().unwrap() = Some(ready);
                    }
                    bg_busy.store(false, Ordering::Release);
                });
            }
            prepared_clip = Some(clip_idx + 1);
        }

        let throttled = clip.frame_rate() * speed > MAX_PRESENT_FPS + 2.0
            && last_present.elapsed() < min_interval;
        if last_shown == Some((clip_idx, target)) || throttled {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }

        let nonref = clip.media.width.max(clip.media.height) > 1440 && clip.speed * speed > 2.0;
        match pool.fetch_frame(&clip.media, target, nonref, Some((rev_atom, rev)), false) {
            FetchResult::Exact { transform, frame } => {
                if rev_atom.load(Ordering::Relaxed) != rev {
                    return;
                }
                if let Some(image) = pool.to_image(&clip.media, transform, &frame, max_size) {
                    publish(rev_atom, rev, output, Some(begin + elapsed_timeline), image, notify);
                    last_shown = Some((clip_idx, target));
                    last_present = Instant::now();
                }
            }
            FetchResult::Canceled => return,
            FetchResult::Partial { .. } | FetchResult::Empty => {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

fn locate(clips: &[Clip], time: f64) -> Option<(usize, f64)> {
    let mut start = 0.0;
    for (i, clip) in clips.iter().enumerate() {
        let offset = time - start;
        if i + 1 == clips.len() || offset * clip.frame_rate() + 1e-3 < (clip.end - clip.first) as f64 {
            return Some((i, offset.max(0.0)));
        }
        start += clip.duration();
    }
    None
}
