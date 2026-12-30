use std::path::Path;

use super::av::{AudioRead, AvAudio};
use super::video::{FetchResult, VideoPool};
use crate::ffmpeg::{ffmpeg, output};
use crate::filters;
use crate::media::{Image, Media, TempDir, fit, import};
use crate::timeline::Clip;

fn run_ff(args: &[&str], out: &Path) {
    let mut cmd = ffmpeg();
    cmd.args(args).arg(out);
    output(&mut cmd).expect("ffmpeg fixture generation failed");
}

fn cli_frame(media: &Media, frame: i64, max: (u32, u32)) -> Image {
    let size = fit(media.width, media.height, max.0, max.1);
    let clip = Clip::new(std::sync::Arc::new(Media {
        id: media.id,
        name: media.name.clone(),
        source: media.source.clone(),
        input: media.input.clone(),
        is_picture: media.is_picture,
        video_index: media.video_index,
        width: media.width,
        height: media.height,
        fps: media.fps,
        frames: media.frames,
        color: media.color.clone(),
        audio: media.audio.clone(),
        thumbnail: None,
    }));
    let look = filters::preview(media, size.0, size.1);
    let mut cmd = ffmpeg();
    filters::add_input(&mut cmd, &clip, frame);
    cmd.args(["-map", &format!("0:{}", media.video_index)]);
    cmd.args([
        "-vf",
        &filters::video(&clip, frame, media.fps, 1, &look),
        "-f",
        "rawvideo",
        "-",
    ]);
    let data = output(&mut cmd).expect("cli preview frame");
    assert_eq!(data.len(), (size.0 * size.1 * 4) as usize);
    Image { width: size.0, height: size.1, data }
}

fn mean_abs_diff(a: &Image, b: &Image) -> f64 {
    assert_eq!((a.width, a.height, a.data.len()), (b.width, b.height, b.data.len()));
    let sum: u64 = a.data.iter().zip(&b.data).map(|(&x, &y)| x.abs_diff(y) as u64).sum();
    sum as f64 / a.data.len() as f64
}

fn decode_preview(pool: &mut VideoPool, media: &Media, frame: i64, max: (u32, u32)) -> Image {
    match pool.fetch_frame(media, frame, false, None, false) {
        FetchResult::Exact { transform, frame: f } => {
            let img = pool.to_image(media, transform, &f, max).expect("to_image");
            Image { width: img.width, height: img.height, data: img.data.clone() }
        }
        _ => panic!("expected exact frame for {frame}"),
    }
}

#[test]
fn matches_cli_for_h264_rotated_hdr_and_picture() {
    let dir = TempDir::new().unwrap();
    let mut pool = VideoPool::new();

    // 1. Standard H.264 with distinct per-frame motion (testsrc2) + audio
    let h264 = dir.path().join("h264.mp4");
    run_ff(
        &[
            "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30:duration=2",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=2",
            "-c:v", "libx264", "-g", "15", "-pix_fmt", "yuv420p", "-c:a", "aac",
        ],
        &h264,
    );
    let media = import(&h264, dir.path()).unwrap();
    for target in [0, 1, 25, 24, 20, 50, 10] {
        let ours = decode_preview(&mut pool, &media, target, (200, 120));
        let ref_img = cli_frame(&media, target, (200, 120));
        let diff = mean_abs_diff(&ours, &ref_img);
        assert!(diff < 2.0, "h264 frame {target} diff too high: {diff:.2}");
    }

    // 2. Rotated video (90 degrees clockwise via displaymatrix)
    let rot = dir.path().join("rot.mp4");
    let h264_str = h264.to_str().unwrap();
    run_ff(
        &["-display_rotation", "-90", "-i", h264_str, "-map", "0:v", "-c", "copy"],
        &rot,
    );
    let rot_media = import(&rot, dir.path()).unwrap();
    assert_eq!((rot_media.width, rot_media.height), (180, 320));
    let ours = decode_preview(&mut pool, &rot_media, 10, (120, 200));
    let ref_img = cli_frame(&rot_media, 10, (120, 200));
    let diff = mean_abs_diff(&ours, &ref_img);
    assert!(diff < 2.0, "rotated frame diff too high: {diff:.2}");

    // 3. HDR PQ video at odd preview size
    let hdr = dir.path().join("hdr.mkv");
    run_ff(
        &[
            "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30:duration=1",
            "-vf", "format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc",
            "-c:v", "ffv1",
        ],
        &hdr,
    );
    let hdr_media = import(&hdr, dir.path()).unwrap();
    assert!(hdr_media.color.is_hdr());
    let ours = decode_preview(&mut pool, &hdr_media, 5, (127, 71));
    let ref_img = cli_frame(&hdr_media, 5, (127, 71));
    let diff = mean_abs_diff(&ours, &ref_img);
    assert!(diff < 3.0, "hdr odd-size frame diff too high: {diff:.2}");

    // 4. Picture (PNG)
    let png = dir.path().join("pic.png");
    run_ff(&["-f", "lavfi", "-i", "testsrc2=size=200x120:duration=0.1", "-frames:v", "1"], &png);
    let pic_media = import(&png, dir.path()).unwrap();
    let ours = decode_preview(&mut pool, &pic_media, 0, (160, 96));
    let ref_img = cli_frame(&pic_media, 0, (160, 96));
    let diff = mean_abs_diff(&ours, &ref_img);
    assert!(diff < 1.5, "picture diff too high: {diff:.2}");
}

#[test]
fn matches_cli_for_vfr() {
    let dir = TempDir::new().unwrap();
    let vfr = dir.path().join("vfr.mkv");
    run_ff(
        &[
            "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=4",
            "-vf", "select='gt(n,59)+not(mod(n,20))'",
            "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "ultrafast",
        ],
        &vfr,
    );
    let media = import(&vfr, dir.path()).unwrap();
    let mut pool = VideoPool::new();
    for target in [0, 1, 10, 30, 47, 60] {
        let ours = decode_preview(&mut pool, &media, target, (160, 90));
        let ref_img = cli_frame(&media, target, (160, 90));
        let diff = mean_abs_diff(&ours, &ref_img);
        assert!(diff < 2.0, "vfr frame {target} diff too high: {diff:.2}");
    }
}

#[test]
fn audio_seeks_and_applies_chained_tempo() {
    let dir = TempDir::new().unwrap();
    let clip = dir.path().join("tone.mp4");
    run_ff(
        &[
            "-f", "lavfi", "-i", "color=black:size=64x64:rate=30:duration=3",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=3",
            "-c:v", "libx264", "-c:a", "aac",
        ],
        &clip,
    );
    let media = import(&clip, dir.path()).unwrap();
    let audio_idx = media.audio.as_ref().expect("audio stream").index;
    let mut reader = AvAudio::open(&media.input, audio_idx).expect("open audio");
    let mut buf = vec![0.0f32; 4800 * 2];

    for speed in [0.25, 1.0, 4.0, 16.0] {
        assert!(reader.seek(0.8, speed), "seek failed at speed {speed}");
        let mut total = 0;
        let mut energy = 0.0f64;
        while total < 4800 {
            match reader.read(&mut buf, None) {
                AudioRead::Samples(n) if n > 0 => {
                    total += n;
                    energy += buf[..n * 2].iter().map(|&s| (s as f64).abs()).sum::<f64>();
                }
                AudioRead::Eof => break,
                _ => panic!("unexpected audio read error at speed {speed}"),
            }
        }
        assert!(total > 1000, "too few audio samples at speed {speed}: {total}");
        assert!(energy > 10.0, "silent audio at speed {speed}");
    }
}

#[test]
fn seeks_mpegts_and_4k_vfr_and_hw_fallback_accurately() {
    let dir = TempDir::new().unwrap();
    let mut pool = VideoPool::new();

    // 1. MPEG-TS with GOP 60: must match CLI at frame 0, mid-GOP, and near end.
    let ts = dir.path().join("clip.ts");
    run_ff(
        &[
            "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30:duration=5",
            "-c:v", "libx264", "-g", "60", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
        ],
        &ts,
    );
    let ts_media = import(&ts, dir.path()).unwrap();
    for target in [0, 37, 70, 100, 130] {
        let ours = decode_preview(&mut pool, &ts_media, target, (160, 90));
        let ref_img = cli_frame(&ts_media, target, (160, 90));
        let diff = mean_abs_diff(&ours, &ref_img);
        assert!(diff < 2.5, "ts frame {target} diff too high: {diff:.2}");
    }

    // 2. >1440p VFR (exercises D3D11VA held hardware frame path across >0.25s gaps)
    let vfr4k = dir.path().join("vfr4k.mkv");
    run_ff(
        &[
            "-f", "lavfi", "-i", "testsrc2=size=2560x1456:rate=30:duration=3.5",
            "-vf", "select='eq(n,0)+eq(n,40)+eq(n,80)+eq(n,85)'",
            "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
        ],
        &vfr4k,
    );
    let vfr4k_media = import(&vfr4k, dir.path()).unwrap();
    for target in [0, 25, 50, 85] {
        let ours = decode_preview(&mut pool, &vfr4k_media, target, (320, 182));
        let ref_img = cli_frame(&vfr4k_media, target, (320, 182));
        let diff = mean_abs_diff(&ours, &ref_img);
        assert!(diff < 2.5, "4k vfr frame {target} diff too high: {diff:.2}");
    }

    // 3. >1440p 4:4:4 (rejected by D3D11VA; must automatically fall back to software decode)
    let y444 = dir.path().join("hi444.mkv");
    run_ff(
        &[
            "-f", "lavfi", "-i", "testsrc2=size=2560x1456:rate=30:duration=0.5",
            "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv444p",
        ],
        &y444,
    );
    let y444_media = import(&y444, dir.path()).unwrap();
    let ours = decode_preview(&mut pool, &y444_media, 5, (320, 182));
    let ref_img = cli_frame(&y444_media, 5, (320, 182));
    let diff = mean_abs_diff(&ours, &ref_img);
    assert!(diff < 2.5, "4k 4:4:4 fallback diff too high: {diff:.2}");
}

#[test]
fn player_drops_stale_frames_after_jump() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    use super::{Player, PlayerEvent};
    use crate::timeline::Timeline;

    let dir = TempDir::new().unwrap();
    let clip = dir.path().join("jump.mp4");
    run_ff(
        &[
            "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30:duration=6",
            "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
        ],
        &clip,
    );
    let media = std::sync::Arc::new(import(&clip, dir.path()).unwrap());
    let mut tl = Timeline::default();
    tl.add(media);

    let (tx, rx) = channel();
    let player = Player::new(move |ev| { let _ = tx.send(ev); });
    tl.seek(0.2);
    player.play(&tl, (160, 90), 1.0);
    std::thread::sleep(Duration::from_millis(120));

    for target in [4.0, 1.5, 5.0, 2.5, 4.5] {
        tl.seek(target);
        player.play(&tl, (160, 90), 1.0);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut got = None;
        while std::time::Instant::now() < deadline {
            if let Ok(PlayerEvent::Frame) = rx.recv_timeout(Duration::from_millis(50))
                && let Some((Some(t), _)) = player.take_frame()
            {
                got = Some(t);
                break;
            }
        }
        let t = got.expect("expected frame after jump");
        assert!(
            (t - target).abs() < 0.25,
            "stale frame leaked after jump to {target}: got {t}"
        );
    }
    player.pause();
}
