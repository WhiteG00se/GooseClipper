use std::path::Path;

use super::{Format, even, heic, write_safely};
use crate::ffmpeg::{ffmpeg, output};
use crate::filters::{self, Pixels};
use crate::media::TempDir;
use crate::timeline::Clip;

/// Saves one source frame of a clip.
pub fn export_picture(
    clip: &Clip,
    frame: i64,
    format: Format,
    size: (u32, u32),
    target: &Path,
) -> Result<(), String> {
    write_safely(target, |part| {
        if format != Format::Heic {
            return write_frame(clip, frame, format, size, part);
        }
        let temp = TempDir::new()?;
        let mp4 = temp.path().join("frame.mp4");
        write_frame(clip, frame, format, size, &mp4)?;
        let bytes = std::fs::read(&mp4).map_err(|e| e.to_string())?;
        let picture = heic::from_mp4(&bytes, even(size))?;
        std::fs::write(part, picture).map_err(|e| format!("Can't save the picture: {e}"))
    })
}

fn write_frame(clip: &Clip, frame: i64, format: Format, size: (u32, u32), target: &Path) -> Result<(), String> {
    let (w, h) = if format == Format::Heic { even(size) } else { size };
    let pixels = if format == Format::Heic { Pixels::Yuv420 } else { Pixels::Bgra };
    let look = filters::look(&clip.media, w, h, pixels, "lanczos+accurate_rnd+full_chroma_int");
    let encoder: &[&str] = match format {
        Format::Jpg => &["-c:v", "mjpeg", "-q:v", "2", "-f", "image2", "-update", "1"],
        Format::Webp => &["-c:v", "libwebp", "-quality", "90", "-f", "webp"],
        Format::WebpLossless => &["-c:v", "libwebp", "-lossless", "1", "-f", "webp"],
        Format::Heic => &["-c:v", "libx265", "-crf", "18", "-x265-params", "log-level=error:info=0", "-tag:v", "hvc1", "-f", "mp4"],
        _ => &["-c:v", "png", "-f", "image2", "-update", "1"],
    };
    let look = look + match format {
        Format::Jpg => ",scale=out_color_matrix=bt601:out_range=pc,format=yuv444p,setsar=1",
        Format::Png => ",format=rgb24,setsar=1",
        _ => ",setsar=1",
    };
    let mut cmd = ffmpeg();
    filters::add_input(&mut cmd, clip, frame);
    cmd.args(["-map", &format!("0:{}", clip.media.video_index), "-an", "-frames:v", "1"]);
    cmd.args(["-map_metadata", "-1", "-vf", &filters::video(clip, frame, clip.media.fps, 1, &look)]);
    cmd.args(encoder).arg(target);
    output(&mut cmd)?;
    if !target.is_file() {
        return Err("There is no picture at this position".to_string());
    }
    Ok(())
}
