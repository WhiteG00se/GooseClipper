//! Preview: plays the timeline or shows single frames, both decoded by FFmpeg.

mod audio;
mod playback;
mod stills;

pub use playback::Playback;
pub use stills::{StillRequest, Stills};

use std::io::Read;

use crate::ffmpeg::{Process, ffmpeg};
use crate::filters;
use crate::media::{Fps, Image};
use crate::timeline::Clip;

/// Decodes `count` frames of a clip, scaled to an exact size.
struct FrameReader {
    /// Kills FFmpeg when dropped.
    _process: Process,
    pipe: std::process::ChildStdout,
    size: (u32, u32),
}

impl FrameReader {
    fn open(clip: &Clip, from: i64, fps: Fps, count: i64, size: (u32, u32)) -> Result<Self, String> {
        let look = filters::preview(&clip.media, size.0, size.1);
        let mut cmd = ffmpeg();
        filters::add_input(&mut cmd, clip, from);
        cmd.args(["-map", &format!("0:{}", clip.media.video_index)]);
        cmd.args(["-vf", &filters::video(clip, from, fps, count, &look), "-f", "rawvideo", "-"]);
        let mut process = Process::spawn(&mut cmd)?;
        let pipe = process.take_stdout();
        Ok(Self { _process: process, pipe, size })
    }

    fn next(&mut self) -> Option<Image> {
        let (width, height) = self.size;
        let mut data = vec![0; (width * height * 4) as usize];
        self.pipe.read_exact(&mut data).ok()?;
        Some(Image { width, height, data })
    }
}
