use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{AudioInfo, ColorInfo, Fps, Image, Media, fit};
use crate::ffmpeg::{ffmpeg, ffprobe, output};
use crate::filters;

const PICTURE_EXTENSIONS: [&str; 13] = [
    "jpg", "jpeg", "jfif", "png", "webp", "bmp", "tif", "tiff", "heic", "heif", "hif", "avif", "jxl",
];
const THUMB_W: u32 = 160;
const THUMB_H: u32 = 90;

/// This app run's temp folder, deleted when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join("GooseClipper").join(name);
        std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create a temp folder: {e}"))?;
        Ok(Self(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Reads everything the app needs to know about a video or picture.
pub fn import(source: &Path, temp: &Path) -> Result<Media, String> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let name = source.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let extension = source.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let is_picture = PICTURE_EXTENSIONS.contains(&extension.as_str());

    let input = if is_picture {
        let png = temp.join(format!("{id}.png"));
        convert_picture(source, &png).map_err(|e| format!("Can't open {name}: {e}"))?;
        png
    } else {
        source.to_path_buf()
    };
    let probe = Probe::run(&input).map_err(|e| format!("Can't open {name}: {e}"))?;
    let video = probe
        .streams("video")
        .find(|&i| probe.stream(i, "disposition.attached_pic") != "1")
        .ok_or_else(|| format!("{name} has no picture"))?;

    let (width, height) = probe.display_size(video);
    if width == 0 || height == 0 {
        return Err(format!("Can't read the size of {name}"));
    }
    let fps = ["avg_frame_rate", "r_frame_rate"]
        .iter()
        .filter(|_| !is_picture)
        .find_map(|key| Fps::parse(probe.stream(video, key)))
        .unwrap_or(Fps::DEFAULT);
    let frames = if is_picture {
        i64::MAX
    } else {
        let seconds = probe
            .duration(video)
            .or_else(|| measure_duration(&input, video))
            .ok_or_else(|| format!("Can't read the length of {name}"))?;
        ((seconds * fps.value()).round() as i64).max(1)
    };
    let text = |key: &str| probe.stream(video, key).to_string();
    let mut media = Media {
        id,
        name,
        source: source.to_path_buf(),
        input,
        is_picture,
        video_index: video,
        width,
        height,
        fps,
        frames,
        color: ColorInfo {
            pix_fmt: text("pix_fmt"),
            range: text("color_range"),
            space: text("color_space"),
            transfer: text("color_transfer"),
            primaries: text("color_primaries"),
        },
        audio: probe.audio(),
        thumbnail: None,
    };
    media.thumbnail = thumbnail(&media);
    Ok(media)
}

/// Applies the rotation, joins HEIC tiles and puts transparent pictures on black.
fn convert_picture(source: &Path, png: &Path) -> Result<(), String> {
    let mut cmd = ffmpeg();
    cmd.arg("-i").arg(source);
    cmd.args(["-frames:v", "1", "-vf", "format=rgba,premultiply=inplace=1,format=rgb24"]);
    cmd.args(["-compression_level", "1", "-update", "1"]).arg(png);
    output(&mut cmd).map(drop)
}

fn thumbnail(media: &Media) -> Option<Image> {
    let (width, height) = fit(media.width, media.height, THUMB_W, THUMB_H);
    let mut cmd = ffmpeg();
    cmd.arg("-i").arg(&media.input);
    cmd.args(["-map", &format!("0:{}", media.video_index), "-frames:v", "1"]);
    cmd.args(["-vf", &filters::preview(media, width, height), "-f", "rawvideo", "-"]);
    let data = output(&mut cmd).ok()?;
    (data.len() == (width * height * 4) as usize).then_some(Image { width, height, data })
}

/// Reads through files that don't store their length, e.g. browser recordings.
fn measure_duration(input: &Path, video: u32) -> Option<f64> {
    let mut cmd = ffmpeg();
    cmd.arg("-i").arg(input).args(["-map", &format!("0:{video}"), "-c", "copy"]);
    cmd.args(["-progress", "-", "-f", "null", "NUL"]);
    let text = String::from_utf8(output(&mut cmd).ok()?).ok()?;
    let micros = text.lines().rev().find_map(|l| l.strip_prefix("out_time_us="))?;
    micros.parse::<f64>().ok().map(|us| us / 1e6).filter(|s| *s > 0.0)
}

struct Probe(HashMap<String, String>);

impl Probe {
    fn run(input: &Path) -> Result<Self, String> {
        let mut cmd = ffprobe();
        cmd.args(["-show_entries", "format=duration,start_time:stream", "-of", "flat"]).arg(input);
        let out = output(&mut cmd)?;
        Ok(Self::parse(&String::from_utf8_lossy(&out)))
    }

    fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.to_string(), v.trim_matches('"').to_string()))
                .collect(),
        )
    }

    fn get(&self, key: &str) -> &str {
        self.0.get(key).map_or("", String::as_str)
    }

    fn stream(&self, index: u32, key: &str) -> &str {
        self.get(&format!("streams.stream.{index}.{key}"))
    }

    fn streams(&self, kind: &str) -> impl Iterator<Item = u32> {
        (0..).take_while(|&i| !self.stream(i, "index").is_empty()).filter(move |&i| {
            self.stream(i, "codec_type") == kind
        })
    }

    fn seconds(&self, key: &str) -> Option<f64> {
        self.get(key).parse().ok()
    }

    /// End of the video stream, counted from the start of the file.
    fn duration(&self, video: u32) -> Option<f64> {
        let stream = |key: &str| self.stream(video, key).parse::<f64>().ok();
        let file_start = self.seconds("format.start_time").unwrap_or(0.0);
        let stream_start = stream("start_time").unwrap_or(file_start);
        stream("duration")
            .map(|d| d + stream_start - file_start)
            .or_else(|| self.seconds("format.duration"))
            .filter(|d| *d > 0.0)
    }

    fn display_size(&self, video: u32) -> (u32, u32) {
        let number = |key: &str| self.stream(video, key).parse::<u32>().unwrap_or(0);
        let (mut w, h) = (number("width"), number("height"));
        if let Some((num, den)) = self.stream(video, "sample_aspect_ratio").split_once(':')
            && let (Ok(num), Ok(den)) = (num.parse::<f64>(), den.parse::<f64>())
            && num > 0.0
            && den > 0.0
        {
            w = (w as f64 * num / den).round() as u32;
        }
        let sideways = (0..8)
            .filter_map(|i| {
                let key = format!("side_data_list.side_data.{i}.rotation");
                self.stream(video, &key).parse::<f64>().ok()
            })
            .any(|degrees| (degrees.abs() % 180.0 - 90.0).abs() < 45.0);
        if sideways { (h, w) } else { (w, h) }
    }

    fn audio(&self) -> Option<AudioInfo> {
        let index = self
            .streams("audio")
            .find(|&i| self.stream(i, "disposition.default") == "1")
            .or_else(|| self.streams("audio").next())?;
        Some(AudioInfo {
            index,
            rate: self.stream(index, "sample_rate").parse().ok()?,
            layout: self.stream(index, "channel_layout").to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rotated_anamorphic_video() {
        let probe = Probe::parse(
            "streams.stream.0.index=0\nstreams.stream.0.codec_type=\"video\"\n\
             streams.stream.0.width=720\nstreams.stream.0.height=576\n\
             streams.stream.0.sample_aspect_ratio=\"16:15\"\n\
             streams.stream.0.side_data_list.side_data.0.rotation=-90\n\
             streams.stream.0.start_time=\"1.5\"\nstreams.stream.0.duration=\"4.0\"\n\
             format.start_time=\"1.0\"\nformat.duration=\"9.0\"",
        );
        assert_eq!(probe.streams("video").collect::<Vec<_>>(), [0]);
        assert_eq!(probe.display_size(0), (576, 768));
        assert_eq!(probe.duration(0), Some(4.5));
        assert_eq!(probe.audio(), None);
    }
}
