use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::ffmpeg::{ffmpeg, ffprobe, output};
use crate::media::{Media, TempDir, import};

fn make(dir: &TempDir, name: &str, args: &str) -> Arc<Media> {
    let path = dir.path().join(name);
    let mut cmd = ffmpeg();
    cmd.args(args.split_whitespace()).arg(&path);
    output(&mut cmd).unwrap();
    Arc::new(import(&path, dir.path()).unwrap())
}

fn export(clips: &[Clip], format: Format, size: (u32, u32), fps: Fps, dir: &TempDir) -> PathBuf {
    let target = dir.path().join(format!("out.{}", format.extension()));
    let control = Control { cancel: &AtomicBool::new(false), progress: &|_| {} };
    assert_eq!(export_video(clips, VideoSettings { format, size, fps }, &target, &control), Ok(true));
    target
}

fn probe(path: &Path, entries: &str) -> String {
    let mut cmd = ffprobe();
    cmd.args(["-count_frames", "-show_entries", entries, "-of", "csv=p=0"]).arg(path);
    String::from_utf8(output(&mut cmd).unwrap()).unwrap().replace("\r\n", " ").trim().to_string()
}

/// One hash per decoded frame.
fn hashes(path: &Path) -> Vec<String> {
    let mut cmd = ffmpeg();
    cmd.arg("-i").arg(path).args(["-map", "0:v", "-f", "framemd5", "-"]);
    String::from_utf8(output(&mut cmd).unwrap())
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.rsplit(' ').next().unwrap().to_string())
        .collect()
}

#[test]
fn joins_mixed_clips() {
    let dir = TempDir::new().unwrap();
    let wide = make(&dir, "a.mp4", "-f lavfi -i testsrc2=s=640x360:r=30000/1001:d=4 -f lavfi -i sine=d=4 -c:v libx264 -preset ultrafast");
    let tall = make(&dir, "b.mkv", "-f lavfi -i testsrc=s=202x360:r=50:d=2 -c:v libx264 -preset ultrafast -pix_fmt yuv444p");
    let picture = make(&dir, "c.png", "-f lavfi -i testsrc=s=301x201 -frames:v 1");
    assert!(wide.audio.is_some() && tall.audio.is_none() && picture.is_picture);

    let mut clips = [&wide, &tall, &picture, &wide].map(|m| Clip::new(m.clone()));
    (clips[0].first, clips[0].end, clips[0].speed) = (30, 90, 2.0);
    clips[1].speed = 0.25;
    clips[2].end = 45;
    clips[3].muted = true;
    let seconds: f64 = clips.iter().map(Clip::duration).sum();
    let frames = (seconds * 25.0).round() as u32;
    assert_eq!(original_size(&clips), (640, 360));
    assert_eq!(original_fps(&clips), Fps::new(50, 1));

    let out = export(&clips, Format::H264, (640, 360), Fps::new(25, 1), &dir);
    assert_eq!(probe(&out, "stream=width,height,r_frame_rate,nb_read_frames").split(' ').next().unwrap(), format!("640,360,25/1,{frames}"));
    let audio: f64 = probe(&out, "stream=duration").split(' ').nth(1).unwrap().parse().unwrap();
    assert!((audio - seconds).abs() < 0.03, "{audio} {seconds}");
    for format in [Format::H265, Format::Ffv1] {
        let out = export(&clips, format, (320, 180), Fps::new(25, 1), &dir);
        assert!(probe(&out, "stream=width,height,nb_read_frames").starts_with(&format!("320,180,{frames}")));
    }
}

#[test]
fn lossless_keeps_the_exact_frames() {
    let dir = TempDir::new().unwrap();
    for (name, rate) in [("a.mp4", "30000/1001"), ("b.mkv", "60000/1001"), ("c.mkv", "24000/1001")] {
        let video = make(&dir, name, &format!("-f lavfi -i testsrc2=s=320x180:r={rate}:d=5 -c:v libx264 -g 100 -preset ultrafast -pix_fmt yuv420p"));
        let source = hashes(&video.input);
        let mut clips = [Clip::new(video.clone()), Clip::new(video.clone()), Clip::new(video.clone())];
        (clips[0].first, clips[0].end) = (7, 40);
        (clips[1].first, clips[1].end) = (0, 1);
        clips[2].first = 77;
        let expected = [&source[7..40], &source[..1], &source[77..]].concat();
        let out = export(&clips, Format::Ffv1, (320, 180), video.fps, &dir);
        assert_eq!(hashes(&out), expected, "{name}");
    }
}

#[test]
fn many_short_clips_stay_in_sync() {
    let dir = TempDir::new().unwrap();
    let video = make(&dir, "a.mp4", "-f lavfi -i testsrc2=s=320x180:r=30:d=2 -f lavfi -i sine=d=2 -c:v libx264 -preset ultrafast");
    let clips: Vec<_> = (0..10).map(|i| Clip { first: i * 3, end: i * 3 + 3, ..Clip::new(video.clone()) }).collect();
    let out = export(&clips, Format::Ffv1, (320, 180), Fps::new(24, 1), &dir);
    assert_eq!(probe(&out, "stream=nb_read_frames").split(' ').next(), Some("24"));
    let samples = output(ffmpeg().arg("-i").arg(&out).args(["-f", "s16le", "-ac", "1", "-"])).unwrap().len() / 2;
    assert_eq!(samples, 44100);
}

/// The picture shown at a frame must not depend on where reading starts.
#[test]
fn variable_frame_rate_is_consistent() {
    let dir = TempDir::new().unwrap();
    let video = make(&dir, "a.mkv", "-f lavfi -i testsrc2=s=320x180:r=30:d=4 -vf select='gt(n,59)+not(mod(n,20))' -fps_mode vfr -c:v libx264 -preset ultrafast");
    let whole = Clip::new(video.clone());
    let expected = hashes(&export(&[whole.clone()], Format::Ffv1, (320, 180), video.fps, &dir));
    for frame in [1, 10, 30, 47, 60] {
        let cut = Clip { first: frame, end: frame + 1, ..whole.clone() };
        let out = export(&[cut], Format::Ffv1, (320, 180), video.fps, &dir);
        assert_eq!(hashes(&out)[0], expected[frame as usize], "{frame}");
    }
}

#[test]
fn keeps_the_shape_of_wide_pixels_and_tiny_clips() {
    let dir = TempDir::new().unwrap();
    let video = make(&dir, "a.mkv", "-f lavfi -i testsrc2=s=720x576:r=60:d=1 -vf setsar=16/15 -c:v libx264 -preset ultrafast");
    let mut clip = Clip::new(video);
    clip.end = 1;
    clip.speed = 4.0;
    let size = original_size(std::slice::from_ref(&clip));
    let out = export(&[clip], Format::Ffv1, size, Fps::new(24, 1), &dir);
    assert_eq!(probe(&out, "stream=width,height,nb_read_frames"), "768,576,1");
}

#[test]
fn saves_pictures_in_every_format() {
    let dir = TempDir::new().unwrap();
    let video = make(&dir, "a.mp4", "-f lavfi -i color=red:s=321x201:r=25:d=2 -vf format=yuv444p,drawbox=t=fill:c=blue:enable='gte(n,30)' -c:v libx264");
    let clip = Clip::new(video);
    for format in PICTURE_FORMATS {
        for (frame, size) in [(29, (321, 201)), (30, (160, 100))] {
            let target = dir.path().join(format!("shot{frame}.{}", format.extension()));
            export_picture(&clip, frame, format, size, &target).unwrap();
            let size = if format == Format::Heic { even(size) } else { size };
            let media = import(&target, dir.path()).unwrap();
            assert_eq!((media.width, media.height), size, "{format:?}");
            let thumbnail = media.thumbnail.unwrap();
            let middle = thumbnail.data.len() / 2 + thumbnail.width as usize * 2;
            let pixel = &thumbnail.data[middle / 4 * 4..][..3];
            let (strong, weak) = if frame == 29 { (2, 0) } else { (0, 2) };
            assert!(pixel[strong] > 235 && pixel[weak] < 20, "{format:?} {frame} {pixel:?}");
        }
    }
}

#[test]
fn shows_hdr_in_odd_sizes() {
    let dir = TempDir::new().unwrap();
    let video = make(&dir, "a.mkv", "-f lavfi -i testsrc2=s=640x360:r=25:d=1 -vf format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc -c:v ffv1");
    assert!(video.color.is_hdr());
    let target = dir.path().join("shot.png");
    export_picture(&Clip::new(video), 5, Format::Png, (321, 181), &target).unwrap();
    assert_eq!(import(&target, dir.path()).unwrap().width, 321);
}

#[test]
fn never_overwrites_sources_or_leaves_parts() {
    let dir = TempDir::new().unwrap();
    let video = make(&dir, "a.mp4", "-f lavfi -i testsrc2=s=320x180:r=25:d=1 -c:v libx264");
    let mut timeline = Timeline::default();
    timeline.add(video.clone());
    assert!(check_target(&timeline, &video.source).is_err());
    assert!(check_target(&timeline, &dir.path().join("new.mp4")).is_ok());

    let target = dir.path().join("canceled.mp4");
    let control = Control { cancel: &AtomicBool::new(true), progress: &|_| {} };
    let settings = VideoSettings { format: Format::H264, size: (320, 180), fps: video.fps };
    assert_eq!(export_video(&timeline.clips, settings, &target, &control), Ok(false));
    assert!(std::fs::read_dir(dir.path()).unwrap().all(|f| !f.unwrap().file_name().to_string_lossy().contains("canceled")));
}

#[test]
fn offers_only_smaller_sizes() {
    let labels: Vec<_> = sizes((1080, 1920)).into_iter().map(|(_, size)| size).collect();
    assert_eq!(labels, [(1080, 1920), (720, 1280), (480, 854), (360, 640)]);
    assert_eq!(frame_rates(Fps::new(60, 1)).len(), 5);
}
