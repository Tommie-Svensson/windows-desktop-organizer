//! Scroll position and scrollbar-thumb math for scrollable panel bodies (sticky notes).
//! Pure arithmetic so it can be unit tested; drawing and input live in `render` / `panel`.

/// Content and view sizes of a scrollable area plus its scrollbar track (client px).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Extent {
    pub content: f32,
    pub view: f32,
    pub track_top: f32,
    pub track_len: f32,
}

impl Extent {
    pub fn max(&self) -> f32 {
        (self.content - self.view).max(0.0)
    }

    pub fn overflows(&self) -> bool {
        self.content > self.view + 0.5
    }
}

/// Scroll state of one area.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Scroll {
    pub offset: f32,
    /// Thumb grabbed at this distance from its top (dragging).
    pub grab: Option<f32>,
    pub hover: bool,
    /// `TrackMouseEvent` is armed (to get `WM_MOUSELEAVE`).
    pub tracking: bool,
}

/// Smallest thumb height (px).
const MIN_THUMB: f32 = 28.0;

impl Scroll {
    pub fn clamp(&mut self, e: &Extent) {
        self.offset = self.offset.clamp(0.0, e.max());
    }

    /// Scroll by wheel `delta` (120 per notch), `step` px per notch. True if it moved.
    pub fn wheel(&mut self, delta: i32, step: f32, e: &Extent) -> bool {
        let before = self.offset;
        self.offset -= delta as f32 / 120.0 * step;
        self.clamp(e);
        before != self.offset
    }

    /// Thumb `(top, height)` when the content is taller than the view.
    pub fn thumb(&self, e: &Extent) -> Option<(f32, f32)> {
        e.overflows().then(|| {
            let th = (e.track_len * e.view / e.content).max(MIN_THUMB).min(e.track_len);
            (e.track_top + (e.track_len - th) * self.offset / e.max(), th)
        })
    }

    /// Press on the scrollbar at client `y`: grab the thumb (true) or page towards `y` (false).
    pub fn press(&mut self, y: f32, e: &Extent) -> bool {
        let Some((top, th)) = self.thumb(e) else { return false };
        if y >= top && y < top + th {
            self.grab = Some(y - top);
            return true;
        }
        let page = (e.view * 0.9).max(1.0);
        self.offset += if y < top { -page } else { page };
        self.clamp(e);
        false
    }

    /// Thumb dragged so that the cursor is at client `y`. True if it moved.
    pub fn drag_to(&mut self, y: f32, e: &Extent) -> bool {
        let (Some(grab), Some((_, th))) = (self.grab, self.thumb(e)) else { return false };
        let span = (e.track_len - th).max(1.0);
        let frac = ((y - grab - e.track_top) / span).clamp(0.0, 1.0);
        let before = self.offset;
        self.offset = (frac * e.max()).round();
        before != self.offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: Extent = Extent { content: 1000.0, view: 200.0, track_top: 34.0, track_len: 200.0 };

    #[test]
    fn no_thumb_when_everything_fits() {
        let e = Extent { content: 150.0, ..E };
        let mut s = Scroll::default();
        assert_eq!(s.thumb(&e), None);
        assert!(!s.wheel(-120, 60.0, &e));
        assert!(!s.press(100.0, &e));
        assert_eq!(s.offset, 0.0);
    }

    #[test]
    fn wheel_scrolls_and_clamps() {
        let mut s = Scroll::default();
        assert!(s.wheel(-120, 60.0, &E));
        assert_eq!(s.offset, 60.0);
        assert!(!s.wheel(120 * 5, 60.0, &E) || s.offset == 0.0);
        assert_eq!(s.offset, 0.0);
        s.wheel(-120 * 100, 60.0, &E);
        assert_eq!(s.offset, 800.0);
    }

    #[test]
    fn thumb_spans_the_track() {
        let mut s = Scroll::default();
        let (top, th) = s.thumb(&E).unwrap();
        assert_eq!((top, th), (34.0, 40.0));
        s.offset = E.max();
        let (top, th) = s.thumb(&E).unwrap();
        assert_eq!(top + th, E.track_top + E.track_len);
    }

    #[test]
    fn press_pages_or_grabs_and_drag_follows() {
        let mut s = Scroll::default();
        assert!(!s.press(200.0, &E), "below the thumb: page down");
        assert_eq!(s.offset, 180.0);
        let (top, _) = s.thumb(&E).unwrap();
        assert!(s.press(top + 5.0, &E), "on the thumb: grab");
        assert!(s.drag_to(E.track_top + E.track_len + 50.0, &E));
        assert_eq!(s.offset, E.max());
        assert!(s.drag_to(0.0, &E));
        assert_eq!(s.offset, 0.0);
    }

    #[test]
    fn shrinking_content_clamps_the_offset() {
        let mut s = Scroll { offset: 700.0, ..Default::default() };
        s.clamp(&Extent { content: 400.0, ..E });
        assert_eq!(s.offset, 200.0);
    }
}
