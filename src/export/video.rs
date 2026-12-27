use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use super::{Control, Format, even, write_safely};
use crate::ffmpeg::{Process, ffmpeg};
use crate::filters::{self, Pixels, SAMPLE_RATE};
use crate::media::{Fps, TempDir, fit};
use crate::timeline::Clip;

#[derive(Clone, Copy)]
pub struct VideoSettings {
    pub format: Format,
    pub size: (u32, u32),
    pub fps: Fps,
}

/// Returns `Ok(false)` if canceled.
pub fn export_video(
    clips: &[Clip],
    settings: VideoSettings,
    target: &Path,
    control: &Control,
) -> Result<bool, String> {
    let temp = TempDir::new()?;
    let script = temp.path().join("filters.txt");
    let mut cmd = ffmpeg();
    let (graph, has_audio) = build_graph(&mut cmd, clips, settings);
    std::fs::write(&script, graph).map_err(|e| e.to_string())?;
    cmd.arg("-/filter_complex").arg(&script).args(["-map", "[v]"]);
    if has_audio {
        cmd.args(["-map", "[a]"]);
    }
    cmd.args(["-map_metadata", "-1", "-r", &settings.fps.arg(), "-progress", "-"]);
    cmd.args(encoder_args(settings.format));

    let seconds: f64 = clips.iter().map(Clip::duration).sum();
    let result = write_safely(target, |part| run(cmd.arg(part), seconds, control));
    if control.cancel.load(Ordering::Relaxed) && result.is_err() {
        return Ok(false);
    }
    result.map(|()| true)
}

fn run(cmd: &mut Command, seconds: f64, control: &Control) -> Result<(), String> {
    let mut process = Process::spawn(cmd)?;
    let (tx, lines) = channel();
    let output = BufReader::new(process.take_stdout());
    std::thread::spawn(move || output.lines().map_while(Result::ok).try_for_each(|line| tx.send(line)));
    // Doesn't wait for FFmpeg's next line, so canceling always works right away.
    loop {
        if control.cancel.load(Ordering::Relaxed) {
            return Err("Canceled".to_string());
        }
        match lines.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                let time = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok());
                if let Some(us) = time {
                    (control.progress)((us / 1e6 / seconds).clamp(0.0, 1.0) as f32);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return process.finish(),
        }
    }
}

fn encoder_args(format: Format) -> &'static [&'static str] {
    match format {
        Format::H265 => &[
            "-c:v", "libx265", "-crf", "20", "-preset", "medium", "-tag:v", "hvc1", "-x265-params",
            "log-level=error", "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart", "-f", "mp4",
        ],
        Format::Ffv1 => &[
            "-c:v", "ffv1", "-level", "3", "-g", "1", "-slices", "16", "-slicecrc", "1", "-c:a",
            "flac", "-f", "matroska",
        ],
        _ => &[
            "-c:v", "libx264", "-crf", "18", "-preset", "medium", "-c:a", "aac", "-b:a", "192k",
            "-movflags", "+faststart", "-f", "mp4",
        ],
    }
}

/// Adds the inputs and joins all clips to `[v]` and, if any clip has sound, `[a]`.
fn build_graph(cmd: &mut Command, clips: &[Clip], settings: VideoSettings) -> (String, bool) {
    let lossless = settings.format.is_lossless();
    let pixels = match lossless {
        true if same_colors(clips) => Pixels::Untouched,
        true => Pixels::Yuv444Deep,
        false => Pixels::Yuv420,
    };
    let (w, h) = if pixels == Pixels::Yuv420 { even(settings.size) } else { settings.size };
    let has_audio = clips.iter().any(Clip::has_sound);
    let (rate, layout) = if lossless { common_audio(clips) } else { None }
        .unwrap_or((SAMPLE_RATE, "stereo"));

    let mut graph = String::new();
    let mut videos = String::new();
    let mut sounds = String::new();
    let mut time = 0.0;
    let seconds: f64 = clips.iter().map(Clip::duration).sum();
    let is_tiny = (seconds * settings.fps.value()).round() < 1.0;
    for (i, clip) in clips.iter().enumerate() {
        filters::add_input(cmd, clip, clip.first);
        // Rounding the cut points instead of the lengths keeps picture and sound in sync.
        let end = time + clip.duration();
        let count = |per_second: f64| {
            (end * per_second).round() as i64 - (time * per_second).round() as i64
        };
        let media = &clip.media;
        let (cw, ch) = fit(media.width, media.height, w, h);
        let mut look = filters::look(media, cw, ch, pixels, "lanczos+accurate_rnd+full_chroma_int");
        if (cw, ch) != (w, h) {
            look += &format!(",pad={w}:{h}:(ow-iw)/2:(oh-ih)/2");
        }
        look += ",setsar=1";
        // Even the shortest video needs one frame.
        let frames = if is_tiny && i == 0 { 1 } else { count(settings.fps.value()) };
        if frames > 0 {
            let chain = filters::video(clip, clip.first, settings.fps, frames, &look);
            graph += &format!("[{i}:{}]{chain}[v{i}];\n", media.video_index);
            videos += &format!("[v{i}]");
        }
        if has_audio {
            let samples = count(rate as f64);
            let chain = match &media.audio {
                Some(audio) if !clip.muted => {
                    format!("[{i}:{}]{}", audio.index, filters::audio(clip, rate, layout, samples))
                }
                _ => filters::silence(rate, layout, samples),
            };
            graph += &format!("{chain}[a{i}];\n");
            sounds += &format!("[a{i}]");
        }
        time = end;
    }
    // Joined separately, because FFmpeg would pad every clip to its longer part.
    graph += &format!("{videos}concat=n={}[v]", videos.matches('[').count());
    if has_audio {
        graph += &format!(";\n{sounds}concat=n={}:v=0:a=1[a]", clips.len());
    }
    (graph, has_audio)
}

fn same_colors(clips: &[Clip]) -> bool {
    clips.windows(2).all(|pair| pair[0].media.color == pair[1].media.color)
}

/// The rate and layout all audible clips share, if they do.
fn common_audio(clips: &[Clip]) -> Option<(u32, &str)> {
    let mut all = clips
        .iter()
        .filter(|c| c.has_sound())
        .filter_map(|c| c.media.audio.as_ref())
        .map(|a| (a.rate, a.layout.as_str()));
    let first = all.next().filter(|(_, layout)| !layout.is_empty())?;
    all.all(|other| other == first).then_some(first)
}
