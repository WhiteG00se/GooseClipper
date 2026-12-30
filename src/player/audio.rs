//! Persistent WASAPI playback clock and open in-process audio reader pool.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioClock, IAudioRenderClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};

use super::av::{AudioRead, AvAudio};
use crate::filters::SAMPLE_RATE;
use crate::media::Media;
use crate::timeline::Clip;

const SAMPLE_BYTES: usize = 8; // Stereo f32
const BUFFER_100NS: i64 = 3_000_000; // 300 ms WASAPI ring
const FORMAT_FLOAT: u16 = 3;
const TICK: Duration = Duration::from_millis(4);
const PREBUFFER_FRAMES: usize = (SAMPLE_RATE as usize) / 5; // 200 ms
const READ_CHUNK_FRAMES: usize = 2048;
const MAX_AUDIO_READERS: usize = 8;

pub fn sample_at(seconds: f64) -> i64 {
    (seconds * SAMPLE_RATE as f64).round() as i64
}

#[derive(Default)]
struct ClockState {
    active_gen: u64,
    video_ready_gen: u64,
    ended_gen: u64,
    playing: bool,
    position: f64,
    at: Option<Instant>,
}

pub enum ClockPos {
    Waiting,
    Playing(f64),
    Ended,
}

/// Shared master playback clock driven by WASAPI (or monotonic time when muted/no device).
pub struct AudioClock {
    rev: Arc<AtomicU64>,
    state: Mutex<ClockState>,
}

impl AudioClock {
    pub fn new(rev: Arc<AtomicU64>) -> Self {
        Self { rev, state: Mutex::default() }
    }

    pub fn mark_video_ready(&self, rev: u64) {
        self.state.lock().unwrap().video_ready_gen = rev;
    }

    pub fn is_video_ready(&self, rev: u64) -> bool {
        self.state.lock().unwrap().video_ready_gen == rev
    }

    pub fn start(&self, rev: u64, from: f64) {
        let mut s = self.state.lock().unwrap();
        s.active_gen = rev;
        s.playing = true;
        s.position = from;
        s.at = Some(Instant::now());
    }

    pub fn set_position(&self, rev: u64, position: f64) {
        let mut s = self.state.lock().unwrap();
        if s.active_gen == rev && s.playing {
            s.position = position;
            s.at = Some(Instant::now());
        }
    }

    pub fn pause(&self) {
        let mut s = self.state.lock().unwrap();
        s.playing = false;
    }

    pub fn finish(&self, rev: u64) {
        let mut s = self.state.lock().unwrap();
        if s.active_gen == rev {
            s.ended_gen = rev;
            s.playing = false;
        }
    }

    pub fn now(&self, rev: u64) -> ClockPos {
        let s = self.state.lock().unwrap();
        if s.ended_gen == rev {
            return ClockPos::Ended;
        }
        if s.active_gen != rev || !s.playing {
            return ClockPos::Waiting;
        }
        let elapsed = s.at.map_or(0.0, |t| t.elapsed().as_secs_f64().min(0.03));
        ClockPos::Playing(s.position + elapsed)
    }

    pub fn is_current(&self, rev: u64) -> bool {
        self.rev.load(Ordering::Relaxed) == rev
    }
}

enum AudioCmd {
    Play { rev: u64, clips: Vec<Clip>, preview_speed: f64 },
    Pause,
    Shutdown,
}

#[derive(Default)]
struct Mailbox {
    cmd: Option<AudioCmd>,
    prepare: Vec<Arc<Media>>,
    retain: Option<Vec<u64>>,
}

pub struct AudioEngine {
    mailbox: Arc<(Mutex<Mailbox>, Condvar)>,
    pub clock: Arc<AudioClock>,
}

impl AudioEngine {
    pub fn new(rev: Arc<AtomicU64>) -> Self {
        let clock = Arc::new(AudioClock::new(rev));
        let mailbox = Arc::new((Mutex::new(Mailbox::default()), Condvar::new()));
        let (mb, clk) = (mailbox.clone(), clock.clone());
        std::thread::spawn(move || audio_thread(&mb, &clk));
        Self { mailbox, clock }
    }

    pub fn prepare(&self, media: Arc<Media>) {
        if media.audio.is_none() || media.is_picture {
            return;
        }
        self.mailbox.0.lock().unwrap().prepare.push(media);
        self.mailbox.1.notify_one();
    }

    pub fn retain_media(&self, ids: Vec<u64>) {
        self.mailbox.0.lock().unwrap().retain = Some(ids);
        self.mailbox.1.notify_one();
    }

    pub fn play(&self, rev: u64, clips: Vec<Clip>, preview_speed: f64) {
        self.clock.pause();
        self.mailbox.0.lock().unwrap().cmd = Some(AudioCmd::Play { rev, clips, preview_speed });
        self.mailbox.1.notify_one();
    }

    pub fn pause(&self) {
        self.clock.pause();
        self.mailbox.0.lock().unwrap().cmd = Some(AudioCmd::Pause);
        self.mailbox.1.notify_one();
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.clock.pause();
        self.mailbox.0.lock().unwrap().cmd = Some(AudioCmd::Shutdown);
        self.mailbox.1.notify_one();
    }
}

struct WasapiOut {
    device_id: String,
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    capacity: u32,
    frequency: f64,
}

fn default_device_id() -> Option<String> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let raw = device.GetId().ok()?;
        let id = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        id
    }
}

impl WasapiOut {
    fn open() -> windows::core::Result<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: FORMAT_FLOAT,
            nChannels: 2,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * SAMPLE_BYTES as u32,
            nBlockAlign: SAMPLE_BYTES as u16,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let raw = device.GetId()?;
            let device_id = raw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(raw.0.cast()));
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
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let frequency = clock.GetFrequency()? as f64;
            Ok(Self { device_id, client, render, clock, capacity, frequency })
        }
    }

    fn stop_and_reset(&self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = self.client.Reset();
        }
    }
}

struct AudioPool(Vec<(u64, AvAudio)>);

impl AudioPool {
    fn open_or_get(&mut self, media: &Media) -> Option<&mut AvAudio> {
        let audio = media.audio.as_ref()?;
        if let Some(i) = self.0.iter().position(|(id, _)| *id == media.id) {
            let item = self.0.remove(i);
            self.0.push(item);
            return self.0.last_mut().map(|(_, r)| r);
        }
        let reader = AvAudio::open(&media.input, audio.index)?;
        while self.0.len() >= MAX_AUDIO_READERS {
            self.0.remove(0);
        }
        self.0.push((media.id, reader));
        self.0.last_mut().map(|(_, r)| r)
    }

    fn prepare(&mut self, media: &Media) {
        if media.audio.is_some() && !self.0.iter().any(|(id, _)| *id == media.id) {
            let _ = self.open_or_get(media);
        }
    }

    fn retain(&mut self, ids: &[u64]) {
        self.0.retain(|(id, _)| ids.contains(id));
    }
}

/// Streams contiguous 48 kHz stereo f32 samples across a sequence of clips with exact sample counts.
struct ClipAudioStream {
    clips: Vec<Clip>,
    preview_speed: f64,
    index: usize,
    real_time: f64,
    samples_left: i64,
    active_audible: bool,
    scratch: Vec<f32>,
}

impl ClipAudioStream {
    fn new(clips: Vec<Clip>, preview_speed: f64) -> Self {
        Self {
            clips,
            preview_speed,
            index: 0,
            real_time: 0.0,
            samples_left: 0,
            active_audible: false,
            scratch: vec![0.0; READ_CHUNK_FRAMES * 2],
        }
    }

    fn total_duration(&self) -> f64 {
        self.clips.iter().map(Clip::duration).sum::<f64>() / self.preview_speed
    }

    fn is_done(&self) -> bool {
        self.index >= self.clips.len() && self.samples_left <= 0
    }

    fn fill(
        &mut self,
        pool: &mut AudioPool,
        queue: &mut VecDeque<f32>,
        want_frames: usize,
        cancel: (&AtomicU64, u64),
    ) -> bool {
        while queue.len() / 2 < want_frames {
            if cancel.0.load(Ordering::Relaxed) != cancel.1 {
                return false;
            }
            if self.samples_left <= 0 {
                if self.index >= self.clips.len() {
                    return true;
                }
                let clip = &self.clips[self.index];
                let start_s = sample_at(self.real_time);
                self.real_time += clip.duration() / self.preview_speed;
                self.samples_left = (sample_at(self.real_time) - start_s).max(0);
                self.active_audible = false;
                if clip.has_sound()
                    && let Some(reader) = pool.open_or_get(&clip.media)
                {
                    let sec = clip.first as f64 / clip.media.fps.value();
                    let speed = clip.speed * self.preview_speed;
                    self.active_audible = reader.seek(sec, speed);
                }
                self.index += 1;
                continue;
            }

            let clip = &self.clips[self.index - 1];
            let need = (self.samples_left as usize).min(READ_CHUNK_FRAMES).min(want_frames - queue.len() / 2);
            if !self.active_audible {
                queue.extend(std::iter::repeat_n(0.0f32, need * 2));
                self.samples_left -= need as i64;
                continue;
            }
            let Some(reader) = pool.open_or_get(&clip.media) else {
                self.active_audible = false;
                continue;
            };
            match reader.read(&mut self.scratch[..need * 2], Some(cancel)) {
                AudioRead::Samples(n) if n > 0 => {
                    queue.extend(&self.scratch[..n * 2]);
                    self.samples_left -= n as i64;
                }
                AudioRead::Canceled => return false,
                _ => self.active_audible = false,
            }
        }
        true
    }
}

fn audio_thread(mailbox: &(Mutex<Mailbox>, Condvar), clock: &AudioClock) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut pool = AudioPool(Vec::new());
    let mut wasapi = WasapiOut::open().ok();

    loop {
        let (cmd, prepares, retain) = {
            let mut mb = mailbox.0.lock().unwrap();
            while mb.cmd.is_none() && mb.prepare.is_empty() && mb.retain.is_none() {
                mb = mailbox.1.wait(mb).unwrap();
            }
            (mb.cmd.take(), std::mem::take(&mut mb.prepare), mb.retain.take())
        };
        if let Some(ids) = retain {
            pool.retain(&ids);
        }
        match cmd {
            Some(AudioCmd::Shutdown) => break,
            Some(AudioCmd::Pause) => {
                if let Some(w) = &wasapi {
                    w.stop_and_reset();
                }
                clock.pause();
            }
            Some(AudioCmd::Play { rev, clips, preview_speed }) => {
                if let Some(w) = &wasapi {
                    w.stop_and_reset();
                }
                if clock.is_current(rev) {
                    run_playback(rev, clips, preview_speed, &mut pool, &mut wasapi, clock);
                }
            }
            None => {}
        }
        let mut iter = prepares.into_iter();
        while let Some(media) = iter.next() {
            if mailbox.0.lock().unwrap().cmd.is_some() {
                let mut mb = mailbox.0.lock().unwrap();
                let mut rest = vec![media];
                rest.extend(iter);
                rest.extend(std::mem::take(&mut mb.prepare));
                mb.prepare = rest;
                break;
            }
            pool.prepare(&media);
        }
    }

    if let Some(w) = &wasapi {
        w.stop_and_reset();
    }
    drop(wasapi);
    unsafe { CoUninitialize() };
}

fn ensure_default_device(wasapi: &mut Option<WasapiOut>) {
    let current = default_device_id();
    let matches = match (wasapi.as_ref(), current.as_deref()) {
        (Some(out), Some(id)) => out.device_id == id,
        _ => false,
    };
    if !matches {
        if let Some(old) = wasapi.take() {
            old.stop_and_reset();
        }
        *wasapi = WasapiOut::open().ok();
    }
}

fn run_playback(
    rev: u64,
    clips: Vec<Clip>,
    preview_speed: f64,
    pool: &mut AudioPool,
    wasapi: &mut Option<WasapiOut>,
    clock: &AudioClock,
) {
    let mut stream = ClipAudioStream::new(clips, preview_speed);
    let total = stream.total_duration();
    let cancel = (&*clock.rev, rev);
    let mut queue = VecDeque::with_capacity(PREBUFFER_FRAMES * 2);

    // Pre-decode ~200 ms of audio right away while video is seeking.
    if !stream.fill(pool, &mut queue, PREBUFFER_FRAMES, cancel) {
        return;
    }

    // Wait for video's exact first frame so sound and picture start together.
    while !clock.is_video_ready(rev) {
        if !clock.is_current(rev) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    ensure_default_device(wasapi);
    let mut pos = 0.0;
    for attempt in 0..2 {
        let Some(out) = wasapi.as_ref() else {
            break;
        };
        let mut started = false;
        if play_wasapi(out, rev, total, &mut stream, &mut queue, pool, clock, &mut pos, &mut started).is_ok() {
            return;
        }
        out.stop_and_reset();
        *wasapi = None;
        // Retry once if the cached endpoint was invalidated while idle.
        if !started && attempt == 0 {
            *wasapi = WasapiOut::open().ok();
        } else {
            break;
        }
    }
    if clock.is_current(rev) && pos < total {
        run_silent(rev, pos, total, clock);
    }
}

#[allow(clippy::too_many_arguments)]
fn play_wasapi(
    out: &WasapiOut,
    rev: u64,
    total: f64,
    stream: &mut ClipAudioStream,
    queue: &mut VecDeque<f32>,
    pool: &mut AudioPool,
    clock: &AudioClock,
    pos: &mut f64,
    started: &mut bool,
) -> windows::core::Result<()> {
    let cancel = (&*clock.rev, rev);

    while clock.is_current(rev) {
        let _ = stream.fill(pool, queue, PREBUFFER_FRAMES, cancel);
        if !clock.is_current(rev) {
            break;
        }
        let padding = unsafe { out.client.GetCurrentPadding()? };
        let free = (out.capacity.saturating_sub(padding)) as usize;
        if stream.is_done() && queue.is_empty() && free > 0 {
            let pad = free.min(READ_CHUNK_FRAMES);
            queue.extend(std::iter::repeat_n(0.0f32, pad * 2));
        }
        let available = queue.len() / 2;
        let count = free.min(available);
        if count > 0 {
            unsafe {
                let dst = out.render.GetBuffer(count as u32)?.cast::<f32>();
                for i in 0..count * 2 {
                    *dst.add(i) = queue[i];
                }
                out.render.ReleaseBuffer(count as u32, 0)?;
            }
        }
        if !*started {
            if unsafe { out.client.GetCurrentPadding()? } > 0 || total <= 0.0 {
                unsafe { out.client.Start()? };
                *started = true;
                clock.start(rev, 0.0);
            }
        } else {
            let mut dev_pos = 0u64;
            unsafe { out.clock.GetPosition(&mut dev_pos, None)? };
            *pos = dev_pos as f64 / out.frequency;
            clock.set_position(rev, *pos);
            if *pos >= total {
                clock.finish(rev);
                break;
            }
        }
        // Drain only after WASAPI accepted the samples (and started on first write) so startup retry keeps them.
        if count > 0 {
            queue.drain(..count * 2);
        }
        std::thread::sleep(TICK);
    }
    out.stop_and_reset();
    if clock.is_current(rev) {
        clock.pause();
    }
    Ok(())
}

fn run_silent(rev: u64, from: f64, total: f64, clock: &AudioClock) {
    let start = Instant::now();
    clock.start(rev, from);
    while clock.is_current(rev) {
        let pos = from + start.elapsed().as_secs_f64();
        clock.set_position(rev, pos);
        if pos >= total {
            clock.finish(rev);
            break;
        }
        std::thread::sleep(TICK);
    }
    if clock.is_current(rev) {
        clock.pause();
    }
}
