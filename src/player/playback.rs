use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{FrameReader, audio};
use crate::media::{Fps, Image, fit};
use crate::timeline::{Clip, Timeline};

const MAX_FPS: f64 = 60.0;
const FRAMES_AHEAD: usize = 8;

/// The playback position, driven by the sound card.
pub(super) struct Clock(Mutex<Option<(f64, Instant)>>);

impl Clock {
    /// Seconds since the start, or `None` if not started yet.
    fn now(&self) -> Option<f64> {
        let (position, at) = (*self.0.lock().unwrap())?;
        // Limited, because the sound may have stalled.
        Some(position + at.elapsed().as_secs_f64().min(0.03))
    }

    pub(super) fn set(&self, position: f64) {
        *self.0.lock().unwrap() = Some((position, Instant::now()));
    }
}

/// State shared by the threads of one playback.
pub(super) struct Shared {
    pub stop: AtomicBool,
    /// The first picture is decoded, so the sound can start.
    pub ready: AtomicBool,
    pub clock: Clock,
    frame: Mutex<Option<(f64, Arc<Image>)>>,
}

/// Plays until dropped.
pub struct Playback {
    shared: Arc<Shared>,
}

impl Playback {
    /// Plays from the playhead, with pictures that fit into `max_size`.
    /// `speed` comes on top of the speed of each clip.
    /// `notify(false)` announces a new frame, `notify(true)` the end.
    pub fn start(
        timeline: &Timeline,
        max_size: (u32, u32),
        speed: f64,
        notify: impl Fn(bool) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            clock: Clock(Mutex::new(None)),
            frame: Mutex::new(None),
        });
        // The rest of the current clip, then all following ones
        let mut clips: Vec<Clip> = Vec::new();
        let mut begin = 0.0;
        if let Some((index, frame)) = timeline.current() {
            clips = timeline.clips[index..].to_vec();
            clips[0].first = frame;
            begin = timeline.start_of(index) + timeline.clips[index].offset_of(frame);
        }
        for clip in &mut clips {
            clip.speed *= speed;
        }
        audio::start(clips.clone(), shared.clone());
        let (tx, rx) = sync_channel(FRAMES_AHEAD);
        std::thread::spawn(move || {
            // The next clip is opened early, so there is no gap between clips.
            let mut time = 0.0;
            let mut next = clips.first().map(|c| open(c, max_size));
            for (i, clip) in clips.iter().enumerate() {
                let Some(current) = next.take() else { return };
                next = clips.get(i + 1).map(|c| open(c, max_size));
                if let Ok((mut reader, fps)) = current {
                    let mut n = 0;
                    while let Some(image) = reader.next() {
                        if tx.send((time + n as f64 / fps.value(), image)).is_err() {
                            return;
                        }
                        n += 1;
                    }
                }
                time += clip.duration();
            }
            // Keeps the last frame on screen for its full length.
            let _ = tx.send((time, Image { width: 0, height: 0, data: Vec::new() }));
        });
        let presenter = shared.clone();
        std::thread::spawn(move || present(&presenter, rx, |time| begin + time * speed, notify));
        Self { shared }
    }

    /// The newest frame and its time on the timeline, once.
    pub fn take_frame(&self) -> Option<(f64, Arc<Image>)> {
        self.shared.frame.lock().unwrap().take()
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn open(clip: &Clip, max: (u32, u32)) -> Result<(FrameReader, Fps), String> {
    let mut fps = clip.media.fps;
    // Fast playback would need more frames than any screen can show.
    let factor = clip.speed.min(MAX_FPS / fps.value());
    fps = Fps::new((fps.num as f64 * factor * 100.0).round() as u32, fps.den * 100);
    let count = ((clip.duration() * fps.value()).round() as i64).max(1);
    let size = fit(clip.media.width, clip.media.height, max.0, max.1);
    FrameReader::open(clip, clip.first, fps, count, size).map(|reader| (reader, fps))
}

/// `on_timeline` turns the seconds since the start into a time on the timeline.
fn present(
    shared: &Shared,
    frames: Receiver<(f64, Image)>,
    on_timeline: impl Fn(f64) -> f64,
    notify: impl Fn(bool),
) {
    let mut last_shown = Instant::now();
    for (time, image) in frames {
        shared.ready.store(true, Ordering::Relaxed);
        let late = loop {
            if shared.stop.load(Ordering::Relaxed) {
                return;
            }
            let ahead = shared.clock.now().map(|now| time - now);
            match ahead {
                Some(ahead) if ahead <= 0.0 => break -ahead,
                Some(ahead) => std::thread::sleep(Duration::from_secs_f64(ahead.min(0.01))),
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        };
        if image.data.is_empty() {
            break;
        }
        // Skips frames to catch up, but still shows some.
        if late > 0.05 && last_shown.elapsed() < Duration::from_millis(100) {
            continue;
        }
        last_shown = Instant::now();
        let was_empty = shared.frame.lock().unwrap().replace((on_timeline(time), Arc::new(image))).is_none();
        if was_empty {
            notify(false);
        }
    }
    notify(true);
}
