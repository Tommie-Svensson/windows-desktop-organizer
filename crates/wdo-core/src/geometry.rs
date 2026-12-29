use serde::{Deserialize, Serialize};

/// A point in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// A size in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Size {
    pub w: i32,
    pub h: i32,
}

impl Size {
    pub const fn new(w: i32, h: i32) -> Self {
        Self { w, h }
    }
}

/// Axis-aligned rectangle (`x`,`y` = top-left) in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub const fn right(&self) -> i32 {
        self.x + self.w
    }
    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub const fn origin(&self) -> Point {
        Point::new(self.x, self.y)
    }
    pub const fn size(&self) -> Size {
        Size::new(self.w, self.h)
    }
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }
    /// `o` lies completely inside `self`.
    pub fn contains_rect(&self, o: &Rect) -> bool {
        o.x >= self.x && o.y >= self.y && o.right() <= self.right() && o.bottom() <= self.bottom()
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    pub const fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
    /// Scale a rectangle expressed relative to a `from` area into a `to` area.
    pub fn scale_between(&self, from: Size, to: Size) -> Rect {
        if from == to || from.w <= 0 || from.h <= 0 {
            return *self;
        }
        let sx = to.w as f64 / from.w as f64;
        let sy = to.h as f64 / from.h as f64;
        Rect::new(
            (self.x as f64 * sx).round() as i32,
            (self.y as f64 * sy).round() as i32,
            (self.w as f64 * sx).round() as i32,
            (self.h as f64 * sy).round() as i32,
        )
    }
    /// Move (and if necessary shrink) the rectangle so it lies fully inside `bounds`.
    pub fn clamp_into(&self, bounds: &Rect) -> Rect {
        let w = self.w.min(bounds.w).max(0);
        let h = self.h.min(bounds.h).max(0);
        let x = self.x.clamp(bounds.x, bounds.right() - w);
        let y = self.y.clamp(bounds.y, bounds.bottom() - h);
        Rect::new(x, y, w, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_between_sizes() {
        let r = Rect::new(100, 50, 200, 100);
        let s = r.scale_between(Size::new(1000, 500), Size::new(2000, 1000));
        assert_eq!(s, Rect::new(200, 100, 400, 200));
    }

    #[test]
    fn clamp_moves_inside() {
        let b = Rect::new(0, 0, 1920, 1080);
        assert_eq!(Rect::new(1800, 1000, 300, 200).clamp_into(&b), Rect::new(1620, 880, 300, 200));
        assert_eq!(Rect::new(-50, -5, 3000, 10).clamp_into(&b), Rect::new(0, 0, 1920, 10));
    }
}
