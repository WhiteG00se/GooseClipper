//! FFmpeg filters shared by preview and export, so both look and sound the same.

use std::process::Command;

use crate::media::{Fps, Media};
use crate::timeline::Clip;

pub const SAMPLE_RATE: u32 = 48_000;
/// Phone and screen recordings can show a picture for longer than usual.
const MAX_LEAD: f64 = 2.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pixels {
    /// For the preview and pictures.
    Bgra,
    /// The usual format of lossy videos.
    Yuv420,
    /// Loses nothing when mixing clips of different formats.
    Yuv444Deep,
    /// As in the file.
    Untouched,
}

/// Seconds that reading starts before `frame`, to know which picture is still shown then.
fn lead(clip: &Clip, frame: i64) -> f64 {
    MAX_LEAD.min(frame as f64 / clip.media.fps.value())
}

/// Adds the clip's file as an input that starts at `from` and ends at the clip's end.
pub fn add_input(cmd: &mut Command, clip: &Clip, from: i64) {
    if !clip.media.is_picture {
        let fps = clip.media.fps.value();
        let start = from as f64 / fps - lead(clip, from);
        let length = clip.end as f64 / fps - start;
        cmd.args(["-ss", &format!("{start:.6}"), "-t", &format!("{length:.6}")]);
    }
    cmd.arg("-i").arg(&clip.media.input);
}

/// Exactly `frames` frames of a clip added with `add_input`.
pub fn video(clip: &Clip, from: i64, fps: Fps, frames: i64, look: &str) -> String {
    let lead = if clip.media.is_picture { 0.0 } else { lead(clip, from) };
    let speed = clip.speed;
    format!(
        "settb=AVTB,setpts=(PTS-{lead:.6}/TB)/{speed},fps=fps={}:start_time=0,{look},\
         tpad=stop=-1:stop_mode=clone,trim=end_frame={frames},setpts=PTS-STARTPTS",
        fps.arg()
    )
}

/// Exactly `samples` samples of a clip added with `add_input`.
pub fn audio(clip: &Clip, rate: u32, layout: &str, samples: i64) -> String {
    let lead = lead(clip, clip.first);
    let mut tempo = String::new();
    let mut rest = clip.speed;
    // A single atempo only goes down to half speed.
    while rest < 0.5 {
        tempo += "atempo=0.5,";
        rest /= 0.5;
    }
    if rest != 1.0 {
        tempo += &format!("atempo={rest},");
    }
    format!(
        "atrim=start={lead:.6},asetpts=PTS-{lead:.6}/TB,aresample={rate}:async=1:first_pts=0,{tempo}aformat=sample_fmts=flt:channel_layouts={layout},\
         apad,atrim=end_sample={samples},asetpts=N/SR/TB"
    )
}

pub fn silence(rate: u32, layout: &str, samples: i64) -> String {
    format!("anullsrc=r={rate}:cl={layout},aformat=sample_fmts=flt,atrim=end_sample={samples},asetpts=N/SR/TB")
}

/// Scales to exactly `w` x `h` and converts the colors.
pub fn look(media: &Media, w: u32, h: u32, pixels: Pixels, scaler: &str) -> String {
    let color = &media.color;
    if pixels == Pixels::Untouched {
        // Changes nothing if the frames already have this size.
        return format!("scale={w}:{h}:flags={scaler}");
    }
    let mut out = String::new();
    let mut scale = format!("scale={w}:{h}:flags={scaler}");
    if color.is_hdr() {
        // Scaled first, because tone mapping is slow. zscale needs 4:4:4 for odd sizes.
        out += &format!(
            "{scale},format=yuv444p10le,zscale=tin={}:pin=bt2020:min=bt2020nc:t=linear:npl=100,format=gbrpf32le,\
             zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv444p10le,",
            color.transfer
        );
        scale = "scale=flags=bilinear".to_string();
    } else if color.space == "unknown" && media.height.min(media.width) >= 720 && color.pix_fmt.starts_with("yuv") {
        // FFmpeg would assume the standard for old, small videos.
        scale += ":in_color_matrix=bt709";
    }
    let yuv = |format: &str| {
        format!(
            "{scale}:out_color_matrix=bt709:out_range=tv,format={format},\
             setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv"
        )
    };
    out + &match pixels {
        Pixels::Bgra => format!("{scale},format=bgra"),
        Pixels::Yuv420 => yuv("yuv420p"),
        Pixels::Yuv444Deep => yuv("yuv444p10le"),
        Pixels::Untouched => unreachable!(),
    }
}

pub fn preview(media: &Media, w: u32, h: u32) -> String {
    look(media, w, h, Pixels::Bgra, "bilinear")
}
