use super::renderer::{Align, Rgba, TextStyle};
use super::state::App;
use super::widgets::{
    ACCENT, CTRL_ACTIVE_BG, CTRL_ACTIVE_BORDER, CTRL_HOVER, Hit, Painter, Rect,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WINDOW_BG,
};
use crate::timeline::{Clip, Timeline};

pub const RULER_H: f32 = 22.0;
const CLIP_HOVER: Rgba = Rgba::new(255, 255, 255, 0.16);
const HANDLE_W: f32 = 9.0;
const DRAG_THRESHOLD: f32 = 5.0;
const MAX_PIXELS_PER_SECOND: f64 = 2000.0;
const MAX_PICTURE_SECONDS: f64 = 3600.0;

/// The visible part of the timeline.
pub struct View {
    /// 1 shows everything.
    zoom: f64,
    /// Seconds hidden on the left.
    scroll: f64,
}

impl Default for View {
    fn default() -> Self {
        Self { zoom: 1.0, scroll: 0.0 }
    }
}

pub enum Drag {
    Scrub,
    Move { index: usize, from_x: f32, x: f32, moved: bool },
    Trim(Trim),
}

pub struct Trim {
    index: usize,
    at_start: bool,
    from_x: f32,
    before: Vec<Clip>,
    pixels_per_second: f64,
    scroll: f64,
}

impl Trim {
    /// Moves the dragged edge to the mouse. Returns the seconds hidden on the left.
    fn apply(&self, timeline: &mut Timeline, x: f32) -> f64 {
        let original = &self.before[self.index];
        let clip = &mut timeline.clips[self.index];
        let seconds = (x - self.from_x) as f64 / self.pixels_per_second;
        let frames = (seconds * original.frame_rate()).round() as i64;
        let is_picture = clip.media.is_picture;
        if is_picture {
            let max = (MAX_PICTURE_SECONDS * clip.frame_rate()) as i64;
            let change = if self.at_start { -frames } else { frames };
            clip.end = (original.end + change).clamp(1, max);
        } else if self.at_start {
            clip.first = (original.first + frames).clamp(0, original.end - 1);
        } else {
            clip.end = (original.end + frames).clamp(original.first + 1, clip.media.frames);
        }
        let grown = clip.duration() - original.duration();
        let shown = if self.at_start { clip.first } else { clip.end - 1 };
        timeline.seek_to_frame(self.index, shown);
        // Keeps the other edge in place.
        if self.at_start { self.scroll + grown } else { self.scroll }
    }
}

impl App {
    /// The area of the clips, below the ruler.
    fn track(&self) -> Rect {
        let card = self.layout().timeline.inset(10.0, 8.0);
        Rect::new(card.x, card.y + RULER_H, card.w, card.h - RULER_H)
    }

    fn pixels_per_second(&self) -> f64 {
        match &self.drag {
            Some(Drag::Trim(trim)) => trim.pixels_per_second,
            _ => self.track().w as f64 / self.timeline.duration().max(0.01) * self.view.zoom,
        }
    }

    fn x_at(&self, time: f64) -> f32 {
        self.track().x + ((time - self.view.scroll) * self.pixels_per_second()) as f32
    }

    fn time_at(&self, x: f32) -> f64 {
        (x - self.track().x) as f64 / self.pixels_per_second() + self.view.scroll
    }

    fn visible_seconds(&self) -> f64 {
        self.track().w as f64 / self.pixels_per_second()
    }

    /// Keeps the view valid after the length changed.
    pub fn clamp_view(&mut self) {
        if self.drag.is_none() {
            let fit = self.track().w as f64 / self.timeline.duration().max(0.01);
            self.view.zoom = self.view.zoom.clamp(1.0, (MAX_PIXELS_PER_SECOND / fit).max(1.0));
            let max = (self.timeline.duration() - self.visible_seconds()).max(0.0);
            self.view.scroll = self.view.scroll.clamp(0.0, max);
        }
    }

    pub fn follow_playhead(&mut self) {
        let offset = self.timeline.playhead - self.view.scroll;
        if self.drag.is_none() && !(0.0..=self.visible_seconds()).contains(&offset) {
            self.view.scroll = self.timeline.playhead;
            self.clamp_view();
        }
    }

    pub fn wheel(&mut self, x: f32, y: f32, notches: f32, shift: bool) {
        if self.export.open || self.drag.is_some() || !self.layout().timeline.contains(x, y) {
            return;
        }
        if shift {
            self.view.scroll -= notches as f64 * self.visible_seconds() * 0.15;
        } else {
            let time = self.time_at(x);
            self.view.zoom *= 1.25_f64.powf(notches as f64);
            self.clamp_view();
            self.view.scroll = time - (x - self.track().x) as f64 / self.pixels_per_second();
        }
        self.clamp_view();
    }

    pub fn start_drag(&mut self, hit: Hit, x: f32) {
        self.pause();
        let trim = |index, at_start| {
            Drag::Trim(Trim {
                index,
                at_start,
                from_x: x,
                before: self.timeline.clips.clone(),
                pixels_per_second: self.pixels_per_second(),
                scroll: self.view.scroll,
            })
        };
        self.drag = match hit {
            Hit::TrimStart(index) => Some(trim(index, true)),
            Hit::TrimEnd(index) => Some(trim(index, false)),
            Hit::Clip(index) => {
                self.timeline.seek(self.time_at(x));
                Some(Drag::Move { index, from_x: x, x, moved: false })
            }
            _ => {
                self.timeline.seek(self.time_at(x));
                Some(Drag::Scrub)
            }
        };
    }

    pub fn drag_to(&mut self, new_x: f32) {
        let time = self.time_at(new_x);
        match &mut self.drag {
            Some(Drag::Scrub) => self.timeline.seek(time),
            Some(Drag::Move { from_x, x, moved, .. }) => {
                *x = new_x;
                *moved |= (new_x - *from_x).abs() > DRAG_THRESHOLD;
            }
            Some(Drag::Trim(trim)) => self.view.scroll = trim.apply(&mut self.timeline, new_x),
            None => {}
        }
    }

    pub fn end_drag(&mut self) {
        match self.drag.take() {
            Some(Drag::Move { index, x, moved: true, .. }) => {
                let gap = self.gap_at(x);
                self.timeline.move_clip(index, gap);
            }
            Some(Drag::Trim(trim)) => self.timeline.commit(trim.before),
            _ => {}
        }
        self.clamp_view();
    }

    /// Where a clip dropped at `x` would go.
    fn gap_at(&self, x: f32) -> usize {
        let time = self.time_at(x);
        let mut start = 0.0;
        self.timeline
            .clips
            .iter()
            .take_while(|clip| {
                let middle = start + clip.duration() * 0.5;
                start += clip.duration();
                middle < time
            })
            .count()
    }

    pub fn paint_timeline(&self, p: &mut Painter) {
        let card = self.layout().timeline;
        p.card(card);
        let track = self.track();
        let ruler = Rect::new(track.x, track.y - RULER_H, track.w, RULER_H);
        if self.timeline.clips.is_empty() {
            return;
        }
        p.r.push_clip(card.inset(6.0, 2.0));
        self.paint_ruler(p, ruler);
        let current = self.timeline.current().map(|(i, _)| i);
        let mut time = 0.0;
        for (i, clip) in self.timeline.clips.iter().enumerate() {
            let x = self.x_at(time);
            time += clip.duration();
            let rect = Rect::new(x, track.y, (self.x_at(time) - x).max(2.0), track.h);
            if rect.right() > card.x && rect.x < card.right() {
                paint_clip(p, clip, i, rect, card, current == Some(i));
            }
        }
        if let Some(Drag::Move { index, x, moved: true, .. }) = self.drag {
            let gap = self.gap_at(x);
            let line = self.x_at(self.timeline.start_of(gap));
            p.r.fill_round_rect(Rect::new(line - 1.5, track.y - 4.0, 3.0, track.h + 8.0), 1.5, TEXT_PRIMARY);
            let ghost = Rect::new(x - 60.0, track.y + 10.0, 120.0, track.h - 20.0);
            p.r.fill_round_rect(ghost, 8.0, Rgba::new(40, 60, 80, 0.95));
            p.r.stroke_round_rect(ghost, 8.0, 1.0, CTRL_ACTIVE_BORDER);
            let name = &self.timeline.clips[index].media.name;
            p.text(name, ghost.inset(8.0, 0.0), TextStyle::Small, Align::Left, TEXT_PRIMARY);
        } else {
            let x = self.x_at(self.timeline.playhead);
            p.r.fill_rect(Rect::new(x - 1.0, ruler.y + 8.0, 2.0, track.bottom() - ruler.y - 8.0), ACCENT);
            p.r.fill_circle(x, ruler.y + 7.0, 5.0, ACCENT);
        }
        p.r.pop_clip();
    }

    fn paint_ruler(&self, p: &mut Painter, ruler: Rect) {
        const STEPS: [f64; 14] =
            [0.1, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0];
        let pps = self.pixels_per_second();
        let step = STEPS.into_iter().find(|s| s * pps >= 70.0).unwrap_or(7200.0);
        let mut n = (self.view.scroll / step).floor().max(0.0);
        while self.x_at(n * step) < ruler.right() && n * step <= self.timeline.duration() + 1e-6 {
            let x = self.x_at(n * step);
            p.r.draw_line(x, ruler.y + 12.0, x, ruler.bottom() - 3.0, 1.0, TEXT_MUTED);
            let label = Rect::new(x + 5.0, ruler.y, 64.0, ruler.h - 2.0);
            let mut text = format_time(n * step);
            if step >= 1.0 {
                text.truncate(text.len() - 3);
            }
            p.text(&text, label, TextStyle::Caption, Align::Left, TEXT_MUTED);
            n += 1.0;
        }
        p.zone(Hit::Ruler, ruler);
    }
}

fn paint_clip(p: &mut Painter, clip: &Clip, index: usize, rect: Rect, card: Rect, is_current: bool) {
    let body = Rect { w: (rect.w - 2.0).max(1.5), ..rect };
    let hovered = matches!(p.hovered, Some(Hit::Clip(i) | Hit::TrimStart(i) | Hit::TrimEnd(i)) if i == index);
    p.r.fill_round_rect(body, 8.0, WINDOW_BG);
    p.r.fill_round_rect(body, 8.0, match () {
        _ if is_current => CTRL_ACTIVE_BG,
        _ if hovered => CLIP_HOVER,
        _ => CTRL_HOVER,
    });

    let handle = HANDLE_W.min(body.w * 0.25);
    let content = body.inset(HANDLE_W + 3.0, 6.0);
    if content.w > 4.0 {
        p.r.push_clip(content);
        let mut text_x = content.x;
        if let Some(thumb) = &clip.media.thumbnail {
            let w = content.h * thumb.width as f32 / thumb.height as f32;
            p.r.draw_thumbnail(&clip.media, Rect::new(content.x, content.y, w, content.h));
            text_x += w + 10.0;
        }
        let text = Rect::new(text_x, content.y + 2.0, (content.right() - text_x).max(0.0), content.h * 0.5 - 2.0);
        if text.w > 20.0 {
            p.text(&clip.media.name, text, TextStyle::Small, Align::Left, TEXT_PRIMARY);
            let mut info = format_time(clip.duration());
            if clip.speed != 1.0 {
                info += &format!("  \u{00B7}  {}\u{00D7}", clip.speed);
            }
            if clip.muted {
                info += "  \u{00B7}  Muted";
            }
            let below = Rect { y: text.bottom(), ..text };
            p.text(&info, below, TextStyle::Caption, Align::Left, TEXT_SECONDARY);
        }
        p.r.pop_clip();
    }
    if is_current {
        p.r.stroke_round_rect(body, 8.0, 1.0, CTRL_ACTIVE_BORDER);
    }

    let visible = |zone: Rect| {
        let left = zone.x.max(card.x);
        Rect { x: left, w: (zone.right().min(card.right()) - left).max(0.0), ..zone }
    };
    p.zone(Hit::Clip(index), visible(rect));
    let start = Rect { w: handle, ..body };
    let end = Rect { x: body.right() - handle, w: handle, ..body };
    for (id, zone) in [(Hit::TrimStart(index), start), (Hit::TrimEnd(index), end)] {
        if (is_current || hovered) && handle > 4.0 {
            let color = if p.hovered == Some(id) { TEXT_PRIMARY } else { TEXT_MUTED };
            let grip = Rect::new(zone.x + zone.w * 0.5 - 1.0, zone.y + zone.h * 0.3, 2.5, zone.h * 0.4);
            p.r.fill_round_rect(grip, 1.2, color);
        }
        p.zone(id, visible(zone));
    }
}

/// `1:02:03.45` or `02:03.45`
pub fn format_time(seconds: f64) -> String {
    let hundredths = (seconds * 100.0 + 1e-3) as u64;
    let (s, rest) = (hundredths / 100, hundredths % 100);
    let short = format!("{:02}:{:02}.{rest:02}", s / 60 % 60, s % 60);
    if s >= 3600 { format!("{}:{short}", s / 3600) } else { short }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::tests::media;

    #[test]
    fn formats_time() {
        assert_eq!(format_time(0.0), "00:00.00");
        assert_eq!(format_time(63.456), "01:03.45");
        assert_eq!(format_time(7325.5), "2:02:05.50");
    }

    #[test]
    fn trims_within_the_video() {
        let mut t = Timeline::default();
        t.add(media(1, 300, false));
        t.add(media(2, i64::MAX, true));
        let trim = |index, at_start, before: &Timeline| Trim {
            index,
            at_start,
            from_x: 100.0,
            before: before.clips.clone(),
            pixels_per_second: 10.0,
            scroll: 0.0,
        };
        let start = trim(0, true, &t);
        assert!((start.apply(&mut t, 120.0) + 2.0).abs() < 1e-9);
        assert_eq!((t.clips[0].first, t.current()), (60, Some((0, 60))));
        start.apply(&mut t, 0.0);
        assert_eq!(t.clips[0].first, 0);
        start.apply(&mut t, 900.0);
        assert_eq!(t.clips[0].first, 299);

        let end = trim(1, false, &t);
        end.apply(&mut t, 150.0);
        assert_eq!((t.clips[1].first, t.clips[1].end), (0, 300));
        assert_eq!(t.current(), Some((1, 299)));
    }
}
