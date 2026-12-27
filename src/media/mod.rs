mod fps;
mod probe;

pub use fps::Fps;
pub use probe::{TempDir, import};

use std::path::PathBuf;

/// Pixels as BGRA, without padding between rows.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInfo {
    /// Stream index in the file.
    pub index: u32,
    pub rate: u32,
    pub layout: String,
}

/// Color properties as named by FFmpeg, `unknown` if the file doesn't tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorInfo {
    pub pix_fmt: String,
    pub range: String,
    pub space: String,
    pub transfer: String,
    pub primaries: String,
}

impl ColorInfo {
    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer.as_str(), "smpte2084" | "arib-std-b67")
    }
}

/// An opened video or picture.
pub struct Media {
    pub id: u64,
    pub name: String,
    /// The file the user picked.
    pub source: PathBuf,
    /// The file FFmpeg reads. For pictures it's an upright, opaque PNG copy.
    pub input: PathBuf,
    pub is_picture: bool,
    pub video_index: u32,
    /// Size as displayed, after rotation.
    pub width: u32,
    pub height: u32,
    pub fps: Fps,
    /// Length in frames. Pictures can be shown for any length.
    pub frames: i64,
    pub color: ColorInfo,
    pub audio: Option<AudioInfo>,
    pub thumbnail: Option<Image>,
}

impl PartialEq for Media {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// Largest size with the aspect ratio of `w` x `h` that fits into the box.
pub fn fit(w: u32, h: u32, box_w: u32, box_h: u32) -> (u32, u32) {
    let scale = (box_w as f64 / w as f64).min(box_h as f64 / h as f64);
    let side = |v: u32, max: u32| ((v as f64 * scale).round() as u32).clamp(1, max.max(1));
    (side(w, box_w), side(h, box_h))
}
