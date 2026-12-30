//! Small byte-capped LRU cache of decoded CPU video frames.
//! Populated naturally during decoding & seek preroll so +/-1f and +/-5f steps are instant.

use std::collections::VecDeque;

use super::av::AvFrame;

/// ~300 MiB of YUV frames (~95 frames at 1080p).
const MAX_BYTES: usize = 300 << 20;

/// `(media_id, source_frame_index)`
pub type FrameKey = (u64, i64);

struct Entry {
    key: FrameKey,
    rotation: i32,
    frame: AvFrame,
}

#[derive(Default)]
pub struct FrameCache {
    entries: VecDeque<Entry>,
    total_bytes: usize,
}

impl FrameCache {
    pub fn get(&mut self, key: FrameKey) -> Option<(i32, AvFrame)> {
        let index = self.entries.iter().position(|e| e.key == key)?;
        let entry = self.entries.remove(index)?;
        let rotation = entry.rotation;
        let cloned = entry.frame.try_clone()?;
        self.entries.push_back(entry);
        Some((rotation, cloned))
    }

    pub fn insert(&mut self, key: FrameKey, rotation: i32, frame: AvFrame) {
        if let Some(index) = self.entries.iter().position(|e| e.key == key)
            && let Some(old) = self.entries.remove(index)
        {
            self.total_bytes = self.total_bytes.saturating_sub(old.frame.bytes());
        }
        let bytes = frame.bytes();
        if bytes > MAX_BYTES {
            return;
        }
        self.total_bytes += bytes;
        self.entries.push_back(Entry { key, rotation, frame });
        while self.total_bytes > MAX_BYTES && self.entries.len() > 1 {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.frame.bytes());
            }
        }
    }

    pub fn retain_media(&mut self, keep: impl Fn(u64) -> bool) {
        self.entries.retain(|e| keep(e.key.0));
        self.total_bytes = self.entries.iter().map(|e| e.frame.bytes()).sum();
    }
}
