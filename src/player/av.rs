//! Safe Rust wrappers around the in-process libav C shims (`av_video.c`, `av_audio.c`).

use std::ffi::{CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::AtomicU64;

use crate::media::Image;

const SHIM_EOF: c_int = 0;
const SHIM_FRAME: c_int = 1;
const SHIM_CANCELED: c_int = 2;
const SHIM_AUDIO_CANCELED: c_int = -2;

unsafe extern "C" {
    fn av_shim_frame_free(frame: *mut c_void);
    fn av_shim_frame_clone(frame: *const c_void) -> *mut c_void;
    fn av_shim_frame_bytes(frame: *const c_void) -> usize;

    fn av_shim_video_open(path: *const c_char, stream_idx: c_int, try_hw: c_int) -> *mut c_void;
    fn av_shim_video_free(v: *mut c_void);
    fn av_shim_video_transform(v: *const c_void) -> c_int;
    fn av_shim_video_is_hw(v: *const c_void) -> c_int;
    fn av_shim_video_set_discard(v: *mut c_void, nonref: c_int);
    fn av_shim_video_seek(v: *mut c_void, sec: f64, byte_zero: c_int) -> c_int;
    fn av_shim_video_take_held(v: *mut c_void, out_pts: *mut f64, out_frame: *mut *mut c_void) -> c_int;
    fn av_shim_video_next(
        v: *mut c_void,
        min_transfer_pts: f64,
        gen_ptr: *const AtomicU64,
        expected_gen: u64,
        out_pts: *mut f64,
        out_frame: *mut *mut c_void,
    ) -> c_int;

    fn av_shim_scaler_new() -> *mut c_void;
    fn av_shim_scaler_free(s: *mut c_void);
    fn av_shim_scaler_convert(
        s: *mut c_void,
        frame: *const c_void,
        rotation: c_int,
        filter_str: *const c_char,
        out_bgra: *mut u8,
        out_w: c_int,
        out_h: c_int,
    ) -> c_int;

    fn av_shim_audio_open(path: *const c_char, stream_idx: c_int) -> *mut c_void;
    fn av_shim_audio_free(a: *mut c_void);
    fn av_shim_audio_seek(a: *mut c_void, sec: f64, speed: f64) -> c_int;
    fn av_shim_audio_read(
        a: *mut c_void,
        out_stereo: *mut f32,
        max_frames: c_int,
        gen_ptr: *const AtomicU64,
        expected_gen: u64,
    ) -> c_int;
}

/// Owned refcounted CPU `AVFrame`.
pub struct AvFrame {
    ptr: NonNull<c_void>,
    bytes: usize,
}

unsafe impl Send for AvFrame {}
unsafe impl Sync for AvFrame {}

impl AvFrame {
    /// Takes ownership of a raw `AVFrame*` returned by the C shim.
    unsafe fn from_raw(ptr: *mut c_void) -> Option<Self> {
        let ptr = NonNull::new(ptr)?;
        let bytes = unsafe { av_shim_frame_bytes(ptr.as_ptr()) };
        Some(Self { ptr, bytes })
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn try_clone(&self) -> Option<Self> {
        let cloned = unsafe { av_shim_frame_clone(self.ptr.as_ptr()) };
        unsafe { Self::from_raw(cloned) }
    }
}

impl Drop for AvFrame {
    fn drop(&mut self) {
        unsafe { av_shim_frame_free(self.ptr.as_ptr()) };
    }
}

pub enum VideoStep {
    Frame { pts: f64, frame: Option<AvFrame> },
    Eof,
    Canceled,
    Error,
}

/// Open in-process video demuxer & decoder.
pub struct AvVideo {
    ptr: NonNull<c_void>,
    transform: i32,
    use_hw: bool,
}

unsafe impl Send for AvVideo {}

impl AvVideo {
    pub fn open(path: &Path, stream_idx: u32, try_hw: bool) -> Option<Self> {
        let cpath = path_to_cstring(path)?;
        let raw = unsafe { av_shim_video_open(cpath.as_ptr(), stream_idx as c_int, c_int::from(try_hw)) };
        let ptr = NonNull::new(raw)?;
        let transform = unsafe { av_shim_video_transform(ptr.as_ptr()) };
        let use_hw = unsafe { av_shim_video_is_hw(ptr.as_ptr()) != 0 };
        Some(Self { ptr, transform, use_hw })
    }

    pub fn transform(&self) -> i32 {
        self.transform
    }

    pub fn is_hw(&self) -> bool {
        self.use_hw
    }

    pub fn set_discard_nonref(&mut self, nonref: bool) {
        unsafe { av_shim_video_set_discard(self.ptr.as_ptr(), c_int::from(nonref)) };
    }

    pub fn seek(&mut self, sec: f64, byte_zero: bool) -> bool {
        unsafe { av_shim_video_seek(self.ptr.as_ptr(), sec.max(0.0), c_int::from(byte_zero)) == 0 }
    }

    /// Transfers the last skipped hardware frame (if any) to CPU memory.
    /// Returns `Ok(None)` if nothing is held, `Err(())` if GPU->CPU transfer failed.
    pub fn take_held(&mut self) -> Result<Option<(f64, AvFrame)>, ()> {
        let mut pts = 0.0;
        let mut raw: *mut c_void = std::ptr::null_mut();
        let ret = unsafe { av_shim_video_take_held(self.ptr.as_ptr(), &mut pts, &mut raw) };
        match ret {
            0 => Ok(None),
            1 => unsafe { AvFrame::from_raw(raw) }.map(|frame| Some((pts, frame))).ok_or(()),
            _ => Err(()),
        }
    }

    pub fn next_frame(
        &mut self,
        min_transfer_pts: f64,
        cancel: Option<(&AtomicU64, u64)>,
    ) -> VideoStep {
        let (gen_ptr, expected) = match cancel {
            Some((atom, exp)) => (atom as *const AtomicU64, exp),
            None => (std::ptr::null(), 0),
        };
        let mut pts = 0.0;
        let mut raw_frame: *mut c_void = std::ptr::null_mut();
        let ret = unsafe {
            av_shim_video_next(
                self.ptr.as_ptr(),
                min_transfer_pts,
                gen_ptr,
                expected,
                &mut pts,
                &mut raw_frame,
            )
        };
        match ret {
            SHIM_FRAME => VideoStep::Frame { pts, frame: unsafe { AvFrame::from_raw(raw_frame) } },
            SHIM_EOF => VideoStep::Eof,
            SHIM_CANCELED => VideoStep::Canceled,
            _ => VideoStep::Error,
        }
    }
}

impl Drop for AvVideo {
    fn drop(&mut self) {
        unsafe { av_shim_video_free(self.ptr.as_ptr()) };
    }
}

/// Reusable `avfilter` graph converting decoded `AvFrame`s to BGRA `Image`s.
pub struct AvScaler {
    ptr: NonNull<c_void>,
}

unsafe impl Send for AvScaler {}

impl AvScaler {
    pub fn new() -> Option<Self> {
        NonNull::new(unsafe { av_shim_scaler_new() }).map(|ptr| Self { ptr })
    }

    pub fn convert(&mut self, frame: &AvFrame, rotation: i32, filter: &str, size: (u32, u32)) -> Option<Image> {
        let cfilter = CString::new(filter).ok()?;
        let (w, h) = size;
        let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
        let ret = unsafe {
            av_shim_scaler_convert(
                self.ptr.as_ptr(),
                frame.ptr.as_ptr(),
                rotation as c_int,
                cfilter.as_ptr(),
                data.as_mut_ptr(),
                w as c_int,
                h as c_int,
            )
        };
        (ret == 0).then_some(Image { width: w, height: h, data })
    }
}

impl Drop for AvScaler {
    fn drop(&mut self) {
        unsafe { av_shim_scaler_free(self.ptr.as_ptr()) };
    }
}

pub enum AudioRead {
    Samples(usize),
    Eof,
    Canceled,
    Error,
}

/// Open in-process audio demuxer, decoder, and tempo/resample filter graph.
pub struct AvAudio {
    ptr: NonNull<c_void>,
}

unsafe impl Send for AvAudio {}

impl AvAudio {
    pub fn open(path: &Path, stream_idx: u32) -> Option<Self> {
        let cpath = path_to_cstring(path)?;
        let raw = unsafe { av_shim_audio_open(cpath.as_ptr(), stream_idx as c_int) };
        NonNull::new(raw).map(|ptr| Self { ptr })
    }

    pub fn seek(&mut self, sec: f64, speed: f64) -> bool {
        unsafe { av_shim_audio_seek(self.ptr.as_ptr(), sec.max(0.0), speed) == 0 }
    }

    /// Reads up to `out_stereo.len() / 2` stereo 48 kHz float frames.
    pub fn read(&mut self, out_stereo: &mut [f32], cancel: Option<(&AtomicU64, u64)>) -> AudioRead {
        let max_frames = (out_stereo.len() / 2) as c_int;
        if max_frames <= 0 {
            return AudioRead::Samples(0);
        }
        let (gen_ptr, expected) = match cancel {
            Some((atom, exp)) => (atom as *const AtomicU64, exp),
            None => (std::ptr::null(), 0),
        };
        let ret = unsafe {
            av_shim_audio_read(
                self.ptr.as_ptr(),
                out_stereo.as_mut_ptr(),
                max_frames,
                gen_ptr,
                expected,
            )
        };
        if ret > 0 {
            AudioRead::Samples(ret as usize)
        } else if ret == SHIM_EOF {
            AudioRead::Eof
        } else if ret == SHIM_AUDIO_CANCELED {
            AudioRead::Canceled
        } else {
            AudioRead::Error
        }
    }
}

impl Drop for AvAudio {
    fn drop(&mut self) {
        unsafe { av_shim_audio_free(self.ptr.as_ptr()) };
    }
}

fn path_to_cstring(path: &Path) -> Option<CString> {
    CString::new(path.to_str()?).ok()
}
