//! Open in-process video reader pool, exact-frame seeking, and BGRA scaling.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use super::av::{AvFrame, AvScaler, AvVideo, VideoStep};
use super::cache::FrameCache;
use crate::filters;
use crate::media::{Image, Media, fit};
use crate::timeline::Clip;

const MAX_READERS: usize = 8;
const MAX_PER_MEDIA: usize = 2;
/// Frames before the seek target to keep in the LRU cache for instant backward stepping.
const CACHE_PREROLL: i64 = 60;

pub struct ReaderSlot {
    media_id: u64,
    reader: AvVideo,
    last_slot: Option<i64>,
    last_frame: Option<(i64, AvFrame)>,
    pending: Option<(i64, AvFrame)>,
    nonref: bool,
}

impl ReaderSlot {
    fn open(media: &Media, try_hw: bool) -> Option<Self> {
        let reader = AvVideo::open(&media.input, media.video_index, try_hw)?;
        Some(Self {
            media_id: media.id,
            reader,
            last_slot: None,
            last_frame: None,
            pending: None,
            nonref: false,
        })
    }

    fn reset_position(&mut self) {
        self.last_slot = None;
        self.last_frame = None;
        self.pending = None;
    }

    fn set_nonref(&mut self, nonref: bool) {
        if self.nonref != nonref {
            if self.nonref && !nonref {
                // Returning from non-reference skipping: drop approximate state.
                self.reset_position();
            }
            self.reader.set_discard_nonref(nonref);
            self.nonref = nonref;
        }
    }
}

/// A reader + first frame pre-decoded on a background thread for an upcoming cut.
pub struct PreparedClip {
    media_id: u64,
    target: i64,
    transform: i32,
    first_frame: AvFrame,
    slot: Option<ReaderSlot>,
}

/// Opens and seeks a reader off the presenting thread so cuts never stall playback.
pub fn prepare_clip_offthread(clip: &Clip, cancel: (&AtomicU64, u64)) -> Option<PreparedClip> {
    let media = &clip.media;
    if media.is_picture {
        let mut reader = AvVideo::open(&media.input, media.video_index, false)?;
        let transform = reader.transform();
        if let VideoStep::Frame { frame: Some(first_frame), .. } = reader.next_frame(-1e9, Some(cancel)) {
            return Some(PreparedClip { media_id: media.id, target: 0, transform, first_frame, slot: None });
        }
        return None;
    }
    let mut slot = ReaderSlot::open(media, wants_hw(media))?;
    match decode_slot(&mut slot, media, clip.first, false, None, Some(cancel), false) {
        FetchResult::Exact { transform, frame } => Some(PreparedClip {
            media_id: media.id,
            target: clip.first,
            transform,
            first_frame: frame,
            slot: Some(slot),
        }),
        _ => None,
    }
}

pub enum FetchResult {
    Exact { transform: i32, frame: AvFrame },
    Partial { transform: i32, frame: AvFrame },
    Canceled,
    Empty,
}

pub struct VideoPool {
    readers: Vec<ReaderSlot>,
    cache: FrameCache,
    scaler: Option<AvScaler>,
}

impl VideoPool {
    pub fn new() -> Self {
        Self { readers: Vec::new(), cache: FrameCache::default(), scaler: AvScaler::new() }
    }

    /// Pre-opens a video reader (or decodes a picture once) so the first seek is fast.
    pub fn prepare(&mut self, media: &Media) {
        if media.is_picture {
            let _ = self.fetch_picture(media);
            return;
        }
        if self.readers.iter().any(|r| r.media_id == media.id) {
            return;
        }
        if let Some(slot) = ReaderSlot::open(media, wants_hw(media)) {
            self.push_reader(slot);
        }
    }

    /// Adopts a background-prepared next-clip reader without exceeding `MAX_PER_MEDIA`.
    pub fn adopt_prepared(&mut self, prepared: PreparedClip) {
        self.cache.insert((prepared.media_id, prepared.target), prepared.transform, prepared.first_frame);
        if let Some(slot) = prepared.slot {
            self.push_reader(slot);
        }
    }

    /// Drops readers and cached frames for media no longer in the timeline.
    pub fn retain_media(&mut self, ids: &[u64]) {
        self.readers.retain(|r| ids.contains(&r.media_id));
        self.cache.retain_media(|id| ids.contains(&id));
    }

    pub fn fetch_frame(
        &mut self,
        media: &Media,
        target: i64,
        nonref: bool,
        cancel: Option<(&AtomicU64, u64)>,
        scrubbing: bool,
    ) -> FetchResult {
        if media.is_picture {
            return match self.fetch_picture(media) {
                Some((transform, frame)) => FetchResult::Exact { transform, frame },
                None => FetchResult::Empty,
            };
        }
        if let Some((transform, frame)) = self.cache.get((media.id, target)) {
            return FetchResult::Exact { transform, frame };
        }
        let Some(idx) = self.pick_reader(media, target) else {
            return FetchResult::Empty;
        };
        let slot = &mut self.readers[idx];
        decode_slot(slot, media, target, nonref, Some(&mut self.cache), cancel, scrubbing)
    }

    pub fn to_image(
        &mut self,
        media: &Media,
        transform: i32,
        frame: &AvFrame,
        max_size: (u32, u32),
    ) -> Option<Arc<Image>> {
        let size = fit(media.width, media.height, max_size.0, max_size.1);
        let filter = filters::preview(media, size.0, size.1);
        let scaler = self.scaler.as_mut()?;
        scaler.convert(frame, transform, &filter, size).map(Arc::new)
    }

    fn fetch_picture(&mut self, media: &Media) -> Option<(i32, AvFrame)> {
        if let Some(hit) = self.cache.get((media.id, 0)) {
            return Some(hit);
        }
        let mut reader = AvVideo::open(&media.input, media.video_index, false)?;
        let transform = reader.transform();
        if let VideoStep::Frame { frame: Some(frame), .. } = reader.next_frame(-1e9, None) {
            if let Some(cloned) = frame.try_clone() {
                self.cache.insert((media.id, 0), transform, cloned);
            }
            return Some((transform, frame));
        }
        None
    }

    fn push_reader(&mut self, slot: ReaderSlot) {
        let per_media = self.readers.iter().filter(|r| r.media_id == slot.media_id).count();
        if per_media >= MAX_PER_MEDIA
            && let Some(oldest) = self.readers.iter().position(|r| r.media_id == slot.media_id)
        {
            self.readers.remove(oldest);
        }
        while self.readers.len() >= MAX_READERS {
            self.readers.remove(0);
        }
        self.readers.push(slot);
    }

    /// Picks the best open reader for `(media, target)`, promoting it to MRU.
    fn pick_reader(&mut self, media: &Media, target: i64) -> Option<usize> {
        let fps = media.fps.value();
        let best = self
            .readers
            .iter()
            .enumerate()
            .filter(|(_, r)| r.media_id == media.id)
            .min_by_key(|(_, r)| match r.last_slot {
                Some(s) if s <= target && target - s <= (fps * 2.5) as i64 => target - s,
                Some(s) => 1_000_000 + (target - s).abs(),
                None => 2_000_000,
            })
            .map(|(i, _)| i);

        match best {
            Some(i) => {
                let slot = self.readers.remove(i);
                self.readers.push(slot);
                Some(self.readers.len() - 1)
            }
            None => {
                let slot = ReaderSlot::open(media, wants_hw(media))?;
                self.push_reader(slot);
                Some(self.readers.len() - 1)
            }
        }
    }
}

fn decode_slot(
    slot: &mut ReaderSlot,
    media: &Media,
    target: i64,
    nonref: bool,
    mut cache: Option<&mut FrameCache>,
    cancel: Option<(&AtomicU64, u64)>,
    scrubbing: bool,
) -> FetchResult {
    let fps = media.fps.value();
    let target_sec = target as f64 / fps;
    slot.set_nonref(nonref);

    if let Some(hit) = check_positioned(slot, media.id, target, cache.as_deref_mut()) {
        return hit;
    }

    let mut retried_sw = false;
    let mut backoff_step = 0u32;
    let mut seek_sec = target_sec;
    let mut force_seek = false;
    let mut byte_zero = false;

    'decode: loop {
        let transform = slot.reader.transform();
        let forward_limit = if slot.reader.is_hw() {
            (fps * 0.5).max(15.0) as i64
        } else {
            (fps * 2.5).max(60.0) as i64
        };
        let need_seek = std::mem::take(&mut force_seek)
            || match slot.last_slot {
                Some(cur) if cur <= target && target - cur <= forward_limit => false,
                _ => true,
            };
        if need_seek {
            slot.reset_position();
            if !slot.reader.seek(seek_sec, byte_zero) {
                if !byte_zero && advance_seek_backoff(&mut seek_sec, &mut backoff_step, &mut byte_zero) {
                    force_seek = true;
                    continue 'decode;
                }
                return FetchResult::Empty;
            }
        }

        let mut decoded_this_call = false;
        loop {
            let min_transfer = if slot.reader.is_hw() && (!scrubbing || decoded_this_call) {
                target_sec - 0.25
            } else {
                -1e9
            };
            match slot.reader.next_frame(min_transfer, cancel) {
                VideoStep::Frame { pts, frame } => {
                    let first_after_seek = need_seek && !decoded_this_call;
                    decoded_this_call = true;
                    let f_slot = (pts * fps).round() as i64;
                    slot.last_slot = Some(f_slot);

                    // Some demuxers (e.g. MPEG-TS) can land past the requested timestamp.
                    if first_after_seek && f_slot > target && !byte_zero {
                        if advance_seek_backoff(&mut seek_sec, &mut backoff_step, &mut byte_zero) {
                            force_seek = true;
                            continue 'decode;
                        }
                    }

                    if f_slot == target {
                        if let Some(f) = frame {
                            return finish_exact(slot, media.id, f_slot, transform, f, cache.as_deref_mut());
                        }
                        return FetchResult::Empty;
                    } else if f_slot < target {
                        if let Some(f) = frame {
                            if target - f_slot <= CACHE_PREROLL
                                && let Some(c) = f.try_clone()
                                && let Some(cache) = cache.as_deref_mut()
                            {
                                cache.insert((media.id, f_slot), transform, c);
                            }
                            slot.last_frame = Some((f_slot, f));
                        }
                    } else {
                        // Passed `target`: prefer any newer skipped HW frame over an older `last_frame`.
                        match slot.reader.take_held() {
                            Ok(Some((held_pts, held_f))) => {
                                let held_slot = (held_pts * fps).round() as i64;
                                if let Some(c) = held_f.try_clone()
                                    && let Some(cache) = cache.as_deref_mut()
                                {
                                    cache.insert((media.id, held_slot), transform, c);
                                }
                                if let Some(c) = held_f.try_clone() {
                                    slot.last_frame = Some((held_slot, c));
                                }
                                stash_pending(slot, media.id, f_slot, transform, frame, cache.as_deref_mut());
                                return FetchResult::Exact { transform, frame: held_f };
                            }
                            Err(()) => {
                                if slot.reader.is_hw() && !retried_sw {
                                    retried_sw = true;
                                    if let Some(mut sw) = ReaderSlot::open(media, false) {
                                        sw.set_nonref(nonref);
                                        *slot = sw;
                                        force_seek = true;
                                        continue 'decode;
                                    }
                                }
                                return FetchResult::Empty;
                            }
                            Ok(None) => {}
                        }
                        if let Some((_, prev)) = &slot.last_frame
                            && let Some(out) = prev.try_clone()
                        {
                            stash_pending(slot, media.id, f_slot, transform, frame, cache.as_deref_mut());
                            return FetchResult::Exact { transform, frame: out };
                        }
                        if let Some(f) = frame {
                            return finish_exact(slot, media.id, f_slot, transform, f, cache.as_deref_mut());
                        }
                        return FetchResult::Empty;
                    }
                }
                VideoStep::Eof => {
                    if need_seek && !decoded_this_call && !byte_zero {
                        if advance_seek_backoff(&mut seek_sec, &mut backoff_step, &mut byte_zero) {
                            force_seek = true;
                            continue 'decode;
                        }
                    }
                    match slot.reader.take_held() {
                        Ok(Some((_, held_f))) => return FetchResult::Exact { transform, frame: held_f },
                        Err(()) if slot.reader.is_hw() && !retried_sw => {
                            retried_sw = true;
                            if let Some(mut sw) = ReaderSlot::open(media, false) {
                                sw.set_nonref(nonref);
                                *slot = sw;
                                force_seek = true;
                                continue 'decode;
                            }
                        }
                        _ => {}
                    }
                    if let Some((_, last)) = &slot.last_frame
                        && let Some(out) = last.try_clone()
                    {
                        return FetchResult::Exact { transform, frame: out };
                    }
                    return FetchResult::Empty;
                }
                VideoStep::Canceled => {
                    if scrubbing
                        && decoded_this_call
                        && let Some((_, last)) = &slot.last_frame
                        && let Some(out) = last.try_clone()
                    {
                        return FetchResult::Partial { transform, frame: out };
                    }
                    return FetchResult::Canceled;
                }
                VideoStep::Error => {
                    if slot.reader.is_hw() && !retried_sw {
                        retried_sw = true;
                        if let Some(mut sw) = ReaderSlot::open(media, false) {
                            sw.set_nonref(nonref);
                            *slot = sw;
                            force_seek = true;
                            continue 'decode;
                        }
                    }
                    return FetchResult::Empty;
                }
            }
        }
    }
}

fn check_positioned(
    slot: &mut ReaderSlot,
    media_id: u64,
    target: i64,
    cache: Option<&mut FrameCache>,
) -> Option<FetchResult> {
    let transform = slot.reader.transform();
    if let Some((ls, lf)) = &slot.last_frame {
        if *ls == target
            && let Some(c) = lf.try_clone()
        {
            return Some(FetchResult::Exact { transform, frame: c });
        }
        if *ls < target
            && let Some((ps, _)) = &slot.pending
            && *ps > target
            && let Some(c) = lf.try_clone()
        {
            return Some(FetchResult::Exact { transform, frame: c });
        }
    }
    if let Some((ps, pf)) = slot.pending.take() {
        if ps == target {
            return Some(finish_exact(slot, media_id, ps, transform, pf, cache));
        } else if ps < target {
            slot.last_slot = Some(ps);
            slot.last_frame = Some((ps, pf));
        } else {
            slot.pending = Some((ps, pf));
        }
    }
    None
}

fn finish_exact(
    slot: &mut ReaderSlot,
    media_id: u64,
    frame_slot: i64,
    transform: i32,
    frame: AvFrame,
    cache: Option<&mut FrameCache>,
) -> FetchResult {
    if let Some(c) = frame.try_clone()
        && let Some(cache) = cache
    {
        cache.insert((media_id, frame_slot), transform, c);
    }
    let out = frame.try_clone();
    slot.last_slot = Some(frame_slot);
    slot.last_frame = Some((frame_slot, frame));
    match out {
        Some(frame) => FetchResult::Exact { transform, frame },
        None => FetchResult::Empty,
    }
}

fn stash_pending(
    slot: &mut ReaderSlot,
    media_id: u64,
    f_slot: i64,
    transform: i32,
    frame: Option<AvFrame>,
    cache: Option<&mut FrameCache>,
) {
    if let Some(f) = frame {
        if let Some(c) = f.try_clone()
            && let Some(cache) = cache
        {
            cache.insert((media_id, f_slot), transform, c);
        }
        slot.pending = Some((f_slot, f));
    }
}

fn advance_seek_backoff(seek_sec: &mut f64, step: &mut u32, byte_zero: &mut bool) -> bool {
    const DELTAS: [f64; 3] = [2.0, 6.0, 18.0];
    if *seek_sec > 0.0 {
        let delta = DELTAS.get(*step as usize).copied().unwrap_or(*seek_sec);
        *seek_sec = (*seek_sec - delta).max(0.0);
        *step += 1;
        true
    } else if !*byte_zero {
        *byte_zero = true;
        true
    } else {
        false
    }
}

fn wants_hw(media: &Media) -> bool {
    !media.is_picture && media.width.max(media.height) > 1440
}
