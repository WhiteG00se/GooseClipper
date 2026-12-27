mod formats;
mod heic;
mod picture;
mod video;

pub use formats::{Format, PICTURE_FORMATS, VIDEO_FORMATS};
pub use picture::export_picture;
pub use video::{VideoSettings, export_video};

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::media::Fps;
use crate::timeline::{Clip, Timeline};

/// Pictures alone don't need videos larger than 4K.
const MAX_PICTURE_SIDE: u32 = 3840;
const HEIGHTS: [u32; 6] = [2160, 1440, 1080, 720, 480, 360];

/// Shared with the export thread.
pub struct Control<'a> {
    pub cancel: &'a AtomicBool,
    /// From 0 to 1.
    pub progress: &'a dyn Fn(f32),
}

/// The size "Original" means for a video: the largest video, or the largest picture without one.
pub fn original_size(clips: &[Clip]) -> (u32, u32) {
    let largest = |pictures: bool| {
        clips
            .iter()
            .filter(|c| c.media.is_picture == pictures)
            .map(|c| (c.media.width, c.media.height))
            .reduce(|a, b| if b.0 as u64 * b.1 as u64 > a.0 as u64 * a.1 as u64 { b } else { a })
    };
    largest(false)
        .or_else(|| {
            largest(true).map(|(w, h)| {
                let max = MAX_PICTURE_SIDE;
                if w.max(h) > max { crate::media::fit(w, h, max, max) } else { (w, h) }
            })
        })
        .unwrap_or((1920, 1080))
}

/// The frame rate "Original" means: the highest of all videos.
pub fn original_fps(clips: &[Clip]) -> Fps {
    clips
        .iter()
        .filter(|c| !c.media.is_picture)
        .map(|c| c.media.fps)
        .max_by(|a, b| a.value().total_cmp(&b.value()))
        .unwrap_or(Fps::DEFAULT)
}

/// The original size first, then the common smaller ones with the same shape.
pub fn sizes(original: (u32, u32)) -> Vec<(String, (u32, u32))> {
    let (w, h) = original;
    let short = w.min(h);
    let mut out = vec![(format!("Original ({w} \u{00D7} {h})"), original)];
    for height in HEIGHTS.into_iter().filter(|&height| height < short) {
        let scale = |side: u32| (side as f64 * height as f64 / short as f64 / 2.0).round() as u32 * 2;
        let size = (scale(w), scale(h));
        out.push((format!("{height}p ({} \u{00D7} {})", size.0, size.1), size));
    }
    out
}

pub fn frame_rates(original: Fps) -> Vec<(String, Fps)> {
    let mut out = vec![(format!("Original ({})", original.label()), original)];
    let common = [60, 50, 30, 25, 24].map(|n| Fps::new(n, 1));
    out.extend(common.into_iter().filter(|&f| f != original).map(|f| (f.label(), f)));
    out
}

/// Refuses to overwrite a file that is still being used.
pub fn check_target(timeline: &Timeline, target: &Path) -> Result<(), String> {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let Some(path) = real(target) else {
        return Ok(());
    };
    if timeline.clips.iter().any(|c| real(&c.media.source).as_ref() == Some(&path)) {
        return Err("This file is part of your video. Please pick another name.".to_string());
    }
    Ok(())
}

/// Writes to a temporary name first, so a failed export never leaves a broken file.
fn write_safely(target: &Path, write: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    name.push(format!(".{unique}.part"));
    let part: PathBuf = target.with_file_name(name);
    let result = write(&part).and_then(|()| {
        std::fs::rename(&part, target).map_err(|e| format!("Can't save {}: {e}", target.display()))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

fn even((w, h): (u32, u32)) -> (u32, u32) {
    ((w & !1).max(2), (h & !1).max(2))
}

#[cfg(test)]
mod tests;
