//! The one CPU drawing surface for shapes: a pixel slice, its stride and height,
//! and a clip rectangle. Every primitive is bounded by the clip, which is itself
//! bounded by the buffer, so no caller can write outside either. Text and glyph
//! drawing live in `font`; only the pixel blend they share is here.

use super::Rect;

/// Blends `fg` over `bg` with `a` as the 0..=255 opacity of `fg`.
pub(crate) fn blend(bg: u32, fg: u32, a: u8) -> u32 {
    let a = a as u32;
    let ch = |s: u32| {
        let (b, f) = ((bg >> s) & 0xff, (fg >> s) & 0xff);
        ((b * (255 - a) + f * a) / 255) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// Coverage (0..=1) of the pixel centre `(px, py)` inside `r` with corner `radius`.
fn rounded_coverage(px: f32, py: f32, r: Rect, radius: usize) -> f32 {
    let rad = (radius.min(r.w / 2).min(r.h / 2)) as f32;
    let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
    let (dx, dy) = ((px - cx).abs() - (r.w as f32 / 2.0 - rad), (py - cy).abs() - (r.h as f32 / 2.0 - rad));
    let outside = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - rad;
    (0.5 - outside).clamp(0.0, 1.0)
}

pub(crate) struct Canvas<'a> {
    pixels: &'a mut [u32],
    stride: usize,
    /// Always inside `0..stride` by `0..height`.
    clip: Rect,
}

impl<'a> Canvas<'a> {
    /// The whole buffer is drawable.
    pub(crate) fn new(pixels: &'a mut [u32], stride: usize) -> Self {
        let height = pixels.len() / stride.max(1);
        Self { pixels, stride, clip: Rect { x: 0, y: 0, w: stride, h: height } }
    }

    /// Only `clip` (further bounded by the buffer) is drawable.
    pub(crate) fn with_clip(pixels: &'a mut [u32], stride: usize, clip: Rect) -> Self {
        let mut canvas = Self::new(pixels, stride);
        let x = clip.x.max(canvas.clip.x);
        let y = clip.y.max(canvas.clip.y);
        let right = clip.x.saturating_add(clip.w).min(canvas.clip.w);
        let bottom = clip.y.saturating_add(clip.h).min(canvas.clip.h);
        canvas.clip = Rect { x, y, w: right.saturating_sub(x), h: bottom.saturating_sub(y) };
        canvas
    }

    /// Half-open pixel ranges `(x0..x1, y0..y1)` of the clip.
    fn span(&self) -> (usize, usize, usize, usize) {
        (self.clip.x, self.clip.x + self.clip.w, self.clip.y, self.clip.y + self.clip.h)
    }

    /// Restricts `x0..x1` and `y0..y1` to the clip.
    fn bounded(&self, x0: usize, x1: usize, y0: usize, y1: usize) -> (usize, usize, usize, usize) {
        let (cx0, cx1, cy0, cy1) = self.span();
        (x0.max(cx0), x1.min(cx1), y0.max(cy0), y1.min(cy1))
    }

    fn blend_at(&mut self, x: usize, y: usize, color: u32, coverage: f32) {
        if coverage > 0.0 {
            let dst = &mut self.pixels[y * self.stride + x];
            *dst = blend(*dst, color, (coverage * 255.0) as u8);
        }
    }

    /// One pixel at signed coordinates; ignored outside the clip.
    pub(crate) fn pixel(&mut self, x: i64, y: i64, color: u32) {
        let (x0, x1, y0, y1) = self.span();
        if x >= x0 as i64 && y >= y0 as i64 && x < x1 as i64 && y < y1 as i64 {
            self.pixels[y as usize * self.stride + x as usize] = color;
        }
    }

    pub(crate) fn fill(&mut self, r: Rect, color: u32) {
        let (x0, x1, y0, y1) = self.bounded(r.x, r.x.saturating_add(r.w), r.y, r.y.saturating_add(r.h));
        if x0 >= x1 {
            return;
        }
        for y in y0..y1 {
            self.pixels[y * self.stride + x0..y * self.stride + x1].fill(color);
        }
    }

    /// Like `fill` for a rectangle placed at signed coordinates (scrolled content).
    pub(crate) fn fill_signed(&mut self, x: i64, y: i64, w: usize, h: usize, color: u32) {
        let (x0, x1, y0, y1) = self.span();
        let left = x.max(x0 as i64);
        let top = y.max(y0 as i64);
        let right = (x + w as i64).min(x1 as i64);
        let bottom = (y + h as i64).min(y1 as i64);
        if left < right && top < bottom {
            self.fill(
                Rect { x: left as usize, y: top as usize, w: (right - left) as usize, h: (bottom - top) as usize },
                color,
            );
        }
    }

    /// Solid rectangle with anti-aliased rounded corners.
    pub(crate) fn round_rect(&mut self, r: Rect, radius: usize, color: u32) {
        let radius = radius.min(r.w / 2).min(r.h / 2);
        if radius == 0 {
            self.fill(r, color);
            return;
        }
        let rad = radius as f32;
        let (cx0, cy0, cx1, cy1) =
            (r.x as f32 + rad, r.y as f32 + rad, (r.x + r.w) as f32 - rad, (r.y + r.h) as f32 - rad);
        let (x0, x1, y0, y1) = self.bounded(r.x, r.x + r.w, r.y, r.y + r.h);
        if x0 >= x1 {
            return;
        }
        for y in y0..y1 {
            let row = y * self.stride;
            if y >= r.y + radius && y < r.y + r.h - radius {
                self.pixels[row + x0..row + x1].fill(color);
                continue;
            }
            for x in x0..x1 {
                if x >= r.x + radius && x < r.x + r.w - radius {
                    self.pixels[row + x] = color;
                    continue;
                }
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let (dx, dy) = (px.clamp(cx0, cx1) - px, py.clamp(cy0, cy1) - py);
                self.blend_at(x, y, color, (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0));
            }
        }
    }

    /// Rounded rectangle without anti-aliasing: a pixel is painted whole or not at
    /// all. It never blends with what is under it, so repainting the same
    /// rectangle gives the same pixels; popups use it for their outer edge.
    pub(crate) fn round_rect_hard(&mut self, r: Rect, radius: usize, color: u32) {
        let radius = radius.min(r.w / 2).min(r.h / 2);
        let (x0, x1, y0, y1) = self.bounded(r.x, r.x + r.w, r.y, r.y + r.h);
        if x0 >= x1 {
            return;
        }
        for y in y0..y1 {
            let row = y * self.stride;
            if y >= r.y + radius && y < r.y + r.h - radius {
                self.pixels[row + x0..row + x1].fill(color);
                continue;
            }
            for x in x0..x1 {
                let inside = (x >= r.x + radius && x < r.x + r.w - radius)
                    || rounded_coverage(x as f32 + 0.5, y as f32 + 0.5, r, radius) >= 0.5;
                if inside {
                    self.pixels[row + x] = color;
                }
            }
        }
    }

    /// Filled rectangle with anti-aliased top corners only. Stays inside `r`.
    pub(crate) fn top_rounded(&mut self, r: Rect, radius: usize, color: u32) {
        let radius = radius.min(r.w / 2).min(r.h / 2);
        if radius == 0 {
            self.fill(r, color);
            return;
        }
        // Rounded cap of twice the radius, then the square remainder over its
        // lower corners; every pixel written lies inside `r`.
        self.round_rect(Rect { h: 2 * radius, ..r }, radius, color);
        self.fill(Rect { y: r.y + radius, h: r.h - radius, ..r }, color);
    }

    /// Hollow rounded outline of `thickness` pixels drawn inside `r`, anti-aliased
    /// on both edges and blended over what is there. Nothing leaves `r`.
    pub(crate) fn ring(&mut self, r: Rect, radius: usize, thickness: usize, color: u32) {
        let t = thickness.min(r.w / 2).min(r.h / 2);
        if t == 0 {
            return;
        }
        let inner = Rect { x: r.x + t, y: r.y + t, w: r.w - 2 * t, h: r.h - 2 * t };
        let (x0, x1, y0, y1) = self.bounded(r.x, r.x + r.w, r.y, r.y + r.h);
        for y in y0..y1 {
            for x in x0..x1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let outer = rounded_coverage(px, py, r, radius);
                let hole = if inner.w == 0 || inner.h == 0 {
                    0.0
                } else {
                    rounded_coverage(px, py, inner, radius.saturating_sub(t))
                };
                self.blend_at(x, y, color, outer * (1.0 - hole));
            }
        }
    }

    /// Anti-aliased line segment of `width` pixels.
    #[cfg(test)]
    pub(crate) fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: u32) {
        let half = width / 2.0 + 1.0;
        let (left, right) = ((a.0.min(b.0) - half).max(0.0) as usize, (a.0.max(b.0) + half).ceil() as usize);
        let (top, bottom) = ((a.1.min(b.1) - half).max(0.0) as usize, (a.1.max(b.1) + half).ceil() as usize);
        let (vx, vy) = (b.0 - a.0, b.1 - a.1);
        let length = (vx * vx + vy * vy).max(f32::EPSILON);
        let (x0, x1, y0, y1) = self.bounded(left, right, top, bottom);
        for y in y0..y1 {
            for x in x0..x1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = (((px - a.0) * vx + (py - a.1) * vy) / length).clamp(0.0, 1.0);
                let (dx, dy) = (px - (a.0 + t * vx), py - (a.1 + t * vy));
                self.blend_at(x, y, color, (width / 2.0 + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0));
            }
        }
    }

    /// Anti-aliased filled circle.
    pub(crate) fn disc(&mut self, center: (f32, f32), radius: f32, color: u32) {
        let (left, top) = ((center.0 - radius - 1.0).max(0.0) as usize, (center.1 - radius - 1.0).max(0.0) as usize);
        let (right, bottom) = ((center.0 + radius + 1.0).ceil() as usize, (center.1 + radius + 1.0).ceil() as usize);
        let (x0, x1, y0, y1) = self.bounded(left, right, top, bottom);
        for y in y0..y1 {
            for x in x0..x1 {
                let (dx, dy) = (x as f32 + 0.5 - center.0, y as f32 + 0.5 - center.1);
                self.blend_at(x, y, color, (radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0));
            }
        }
    }

    /// Axis-aligned line of `thickness` pixels at signed coordinates, optionally
    /// dashed (5 on, 5 off from the lower end). Traversal is bounded by the clip,
    /// so scrolling past a million-pixel virtual path does not walk that path.
    /// Diagonal segments are not drawn.
    pub(crate) fn axis_line(&mut self, a: (i64, i64), b: (i64, i64), color: u32, dashed: bool, thickness: usize) {
        let (x0, x1, y0, y1) = self.span();
        let thick = thickness as i64;
        if a.0 == b.0 {
            if a.0 >= x1 as i64 || a.0 + thick <= x0 as i64 {
                return;
            }
            let lo = a.1.min(b.1).max(y0 as i64);
            let hi = a.1.max(b.1).min(y1 as i64 - 1);
            for y in lo..=hi {
                if !dashed || (y - a.1.min(b.1)) / 5 % 2 == 0 {
                    for dx in 0..thick {
                        self.pixel(a.0 + dx, y, color);
                    }
                }
            }
        } else if a.1 == b.1 {
            if a.1 >= y1 as i64 || a.1 + thick <= y0 as i64 {
                return;
            }
            let lo = a.0.min(b.0).max(x0 as i64);
            let hi = a.0.max(b.0).min(x1 as i64 - 1);
            for x in lo..=hi {
                if !dashed || (x - a.0.min(b.0)) / 5 % 2 == 0 {
                    for dy in 0..thick {
                        self.pixel(x, a.1 + dy, color);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: u32 = 0xffffff;
    const WIDTH: usize = 20;
    const HEIGHT: usize = 12;
    const CLIP: Rect = Rect { x: 5, y: 3, w: 8, h: 6 };

    fn outside_is_untouched(pixels: &[u32]) {
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                if !CLIP.contains((x, y)) {
                    assert_eq!(pixels[y * WIDTH + x], 0, "painted outside the clip at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn primitives_leave_pixels_outside_the_clip_untouched() {
        let everything = Rect { x: 0, y: 0, w: WIDTH, h: HEIGHT };
        let mut pixels = vec![0; WIDTH * HEIGHT];
        Canvas::with_clip(&mut pixels, WIDTH, CLIP).fill(everything, INK);
        assert_eq!(pixels[3 * WIDTH + 5], INK, "inside the clip is painted");
        assert_eq!(pixels[8 * WIDTH + 12], INK, "the clip's last pixel is painted");
        outside_is_untouched(&pixels);

        let mut pixels = vec![0; WIDTH * HEIGHT];
        let mut canvas = Canvas::with_clip(&mut pixels, WIDTH, CLIP);
        canvas.round_rect(everything, 4, INK);
        canvas.round_rect_hard(everything, 4, INK);
        canvas.ring(everything, 4, 2, INK);
        canvas.line((-5.0, -5.0), (40.0, 30.0), 3.0, INK);
        canvas.disc((9.0, 6.0), 30.0, INK);
        canvas.axis_line((-50, 5), (80, 5), INK, true, 2);
        canvas.fill_signed(-4, -4, 100, 100, INK);
        outside_is_untouched(&pixels);
        assert_ne!(pixels[6 * WIDTH + 9], 0, "the clip itself is drawn");
    }

    #[test]
    fn the_clip_cannot_exceed_the_buffer() {
        let mut pixels = vec![0; WIDTH * HEIGHT];
        let mut canvas = Canvas::with_clip(&mut pixels, WIDTH, Rect { x: 15, y: 8, w: 100, h: 100 });
        canvas.fill(Rect { x: 0, y: 0, w: 1000, h: 1000 }, INK);
        canvas.pixel(WIDTH as i64, 0, INK);
        assert_eq!(pixels.iter().filter(|&&p| p == INK).count(), (WIDTH - 15) * (HEIGHT - 8));
    }
}
