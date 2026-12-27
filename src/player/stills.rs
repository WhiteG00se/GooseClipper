use std::sync::{Arc, Condvar, Mutex};

use super::FrameReader;
use crate::media::Image;
use crate::timeline::Clip;

/// Memory for decoded frames around the playhead.
const CACHE_BYTES: usize = 200 << 20;
/// Frames decoded along with the wanted one, so stepping is instant.
const FRAMES_AROUND: i64 = 12;

#[derive(Clone, PartialEq)]
pub struct StillRequest {
    pub clip: Clip,
    pub frame: i64,
    pub size: (u32, u32),
}

struct Slot {
    request: Option<StillRequest>,
    closed: bool,
}

/// Decodes single frames on its own thread. Newer requests replace waiting ones.
pub struct Stills {
    slot: Arc<(Mutex<Slot>, Condvar)>,
}

impl Stills {
    /// `show` is called with every frame that was asked for, or `None` if there is none.
    pub fn new(show: impl Fn(StillRequest, Option<Arc<Image>>) + Send + 'static) -> Self {
        let slot = Arc::new((Mutex::new(Slot { request: None, closed: false }), Condvar::new()));
        let shared = slot.clone();
        std::thread::spawn(move || run(&shared, show));
        Self { slot }
    }

    pub fn request(&self, request: StillRequest) {
        self.slot.0.lock().unwrap().request = Some(request);
        self.slot.1.notify_one();
    }
}

impl Drop for Stills {
    fn drop(&mut self) {
        self.slot.0.lock().unwrap().closed = true;
        self.slot.1.notify_one();
    }
}

#[derive(Default)]
struct Cache {
    /// Media and size of the cached frames.
    key: Option<(u64, (u32, u32))>,
    frames: Vec<(i64, Arc<Image>)>,
}

impl Cache {
    fn get(&self, frame: i64) -> Option<Arc<Image>> {
        self.frames.iter().find(|(f, _)| *f == frame).map(|(_, image)| image.clone())
    }

    fn add(&mut self, frame: i64, image: Arc<Image>) {
        self.frames.retain(|(f, _)| *f != frame);
        let max = (CACHE_BYTES / image.data.len()).max(1);
        if self.frames.len() >= max {
            self.frames.remove(0);
        }
        self.frames.push((frame, image));
    }
}

fn run(slot: &(Mutex<Slot>, Condvar), show: impl Fn(StillRequest, Option<Arc<Image>>)) {
    let mut cache = Cache::default();
    let mut previous = 0;
    loop {
        let request = {
            let mut guard = slot.0.lock().unwrap();
            loop {
                if guard.closed {
                    return;
                }
                if let Some(request) = guard.request.take() {
                    break request;
                }
                guard = slot.1.wait(guard).unwrap();
            }
        };
        let key = Some((request.clip.media.id, request.size));
        if cache.key != key {
            cache = Cache { key, frames: Vec::new() };
        }
        let frame = request.frame;
        let backwards = (1..=2).contains(&(previous - frame));
        previous = frame;
        if let Some(image) = cache.get(frame) {
            show(request, Some(image));
            continue;
        }

        let is_waiting = || {
            let guard = slot.0.lock().unwrap();
            guard.closed || guard.request.is_some()
        };
        if !decode(&request, backwards, &mut cache, &show, is_waiting) {
            show(request, None);
        }
    }
}

/// Returns false if the frame doesn't exist.
fn decode(
    request: &StillRequest,
    backwards: bool,
    cache: &mut Cache,
    show: &impl Fn(StillRequest, Option<Arc<Image>>),
    is_waiting: impl Fn() -> bool,
) -> bool {
    // The whole file at normal speed, so frames can be reused for every clip made from it.
    let mut source = Clip { speed: 1.0, ..Clip::new(request.clip.media.clone()) };
    source.end = source.end.max(request.frame + 1);
    let is_picture = source.media.is_picture;
    let frame = if is_picture { 0 } else { request.frame };
    let from = if backwards { (frame - FRAMES_AROUND).max(0) } else { frame };
    let count = if is_picture { 1 } else { (frame + FRAMES_AROUND).min(source.end) - from };
    let Ok(mut reader) = FrameReader::open(&source, from, source.media.fps, count, request.size) else {
        return false;
    };
    let mut found = false;
    for current in from..from + count {
        let Some(image) = reader.next().map(Arc::new) else {
            break;
        };
        cache.add(if is_picture { request.frame } else { current }, image.clone());
        if current == frame {
            found = true;
            show(request.clone(), Some(image));
        }
        if found && is_waiting() {
            break;
        }
    }
    found
}
