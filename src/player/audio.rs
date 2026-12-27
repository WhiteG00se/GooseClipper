use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioClock, IAudioRenderClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

use super::playback::Shared;
use crate::ffmpeg::{Process, ffmpeg};
use crate::filters::{self, SAMPLE_RATE};
use crate::timeline::Clip;

/// Stereo 32-bit float
const FRAME_BYTES: usize = 8;
const CHUNK_BYTES: usize = 4096 * FRAME_BYTES;
const CHUNKS_AHEAD: usize = 16;
/// 0.3 seconds, so a busy PC does not interrupt the sound
const BUFFER_100NS: i64 = 3_000_000;
const FORMAT_FLOAT: u16 = 3;
const TICK: Duration = Duration::from_millis(4);

/// Plays the sound of the clips and drives the clock, even if there is nothing to hear.
pub fn start(clips: Vec<Clip>, shared: Arc<Shared>) {
    let (tx, rx) = sync_channel(CHUNKS_AHEAD);
    std::thread::spawn(move || decode(&clips, &tx));
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut position = 0.0;
        if play(&rx, &shared, &mut position).is_err() {
            // No sound device, or it was unplugged
            drop(rx);
            run_silent(&shared, position);
        }
        unsafe { CoUninitialize() };
    });
}

fn decode(clips: &[Clip], tx: &SyncSender<Vec<u8>>) {
    let mut time = 0.0;
    let mut next = clips.first().map(|c| open(c, time));
    for (i, clip) in clips.iter().enumerate() {
        let (process, samples) = next.take().unwrap_or((None, 0));
        time += clip.duration();
        next = clips.get(i + 1).map(|c| open(c, time));

        let mut left = samples as usize * FRAME_BYTES;
        let mut source = process;
        let mut pipe = source.as_mut().map(Process::take_stdout);
        while left > 0 {
            let mut chunk = vec![0; left.min(CHUNK_BYTES)];
            if let Some(reader) = &mut pipe
                && reader.read_exact(&mut chunk).is_err()
            {
                pipe = None;
                chunk.fill(0);
            }
            left -= chunk.len();
            if tx.send(chunk).is_err() {
                return;
            }
        }
    }
}

/// Starts decoding a clip that begins at `time`. Without a process it's silent.
fn open(clip: &Clip, time: f64) -> (Option<Process>, i64) {
    let sample = |t: f64| (t * SAMPLE_RATE as f64).round() as i64;
    let samples = sample(time + clip.duration()) - sample(time);
    let audio = clip.media.audio.as_ref().filter(|_| !clip.muted);
    let process = audio.and_then(|audio| {
        let mut cmd = ffmpeg();
        filters::add_input(&mut cmd, clip, clip.first);
        cmd.args(["-map", &format!("0:{}", audio.index)]);
        cmd.args(["-af", &filters::audio(clip, SAMPLE_RATE, "stereo", samples)]);
        cmd.args(["-f", "f32le", "-"]);
        Process::spawn(&mut cmd).ok()
    });
    (process, samples)
}

fn play(rx: &Receiver<Vec<u8>>, shared: &Shared, position: &mut f64) -> windows::core::Result<()> {
    let format = WAVEFORMATEX {
        wFormatTag: FORMAT_FLOAT,
        nChannels: 2,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * FRAME_BYTES as u32,
        nBlockAlign: FRAME_BYTES as u16,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER_100NS,
            0,
            &format,
            None,
        )?;
        let capacity = client.GetBufferSize()?;
        let output: IAudioRenderClient = client.GetService()?;
        let clock: IAudioClock = client.GetService()?;
        let frequency = clock.GetFrequency()? as f64;

        let mut pending: Vec<u8> = Vec::new();
        let mut ended = false;
        let mut started = false;
        while !shared.stop.load(Ordering::Relaxed) {
            let free = (capacity - client.GetCurrentPadding()?) as usize * FRAME_BYTES;
            while pending.len() < free && !ended {
                match rx.try_recv() {
                    Ok(chunk) => pending.extend(chunk),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => ended = true,
                }
            }
            if ended && pending.len() < free {
                pending.resize(free, 0);
            }
            let count = pending.len().min(free) / FRAME_BYTES;
            if count > 0 {
                let target = output.GetBuffer(count as u32)?;
                std::ptr::copy_nonoverlapping(pending.as_ptr(), target, count * FRAME_BYTES);
                output.ReleaseBuffer(count as u32, 0)?;
                pending.drain(..count * FRAME_BYTES);
            }
            if started {
                let mut device_position = 0;
                clock.GetPosition(&mut device_position, None)?;
                *position = device_position as f64 / frequency;
                shared.clock.set(*position);
            } else if shared.ready.load(Ordering::Relaxed) && client.GetCurrentPadding()? > 0 {
                client.Start()?;
                started = true;
            }
            std::thread::sleep(TICK);
        }
        let _ = client.Stop();
    }
    Ok(())
}

fn run_silent(shared: &Shared, from: f64) {
    while !shared.ready.load(Ordering::Relaxed) && !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(TICK);
    }
    let start = Instant::now();
    while !shared.stop.load(Ordering::Relaxed) {
        shared.clock.set(from + start.elapsed().as_secs_f64());
        std::thread::sleep(TICK);
    }
}
