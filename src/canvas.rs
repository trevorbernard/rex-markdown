use std::ops::Range;

pub type Rgb = [u8; 3];
pub type Rgba = [u8; 4];

pub fn opaque(c: Rgb) -> Rgba {
    [c[0], c[1], c[2], 255]
}

/// A horizontal strip of the document, `y0` pixels from its top, in straight
/// (non-premultiplied) RGBA. Transparent where nothing is drawn unless `bg` is set.
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub y0: i32,
    pub data: Vec<u8>,
}

impl Canvas {
    pub fn new(w: u32, h: u32, y0: i32, bg: Option<Rgb>) -> Self {
        let px = bg.map_or([0; 4], opaque);
        let data = px.repeat(w as usize * h as usize);
        Canvas {
            w: w as i32,
            h: h as i32,
            y0,
            data,
        }
    }

    /// Composites `c` with opacity `a` (0..=255) over the pixel at document coordinates.
    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, c: Rgb, a: u8) {
        let y = y - self.y0;
        if a == 0 || x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let i = ((y * self.w + x) * 4) as usize;
        over(&mut self.data[i..i + 4], c, a);
    }

    fn fill(&mut self, y: i32, x0: i32, x1: i32, c: Rgba) {
        if c[3] == 0 || x1 <= x0 {
            return;
        }
        let row = ((y - self.y0) * self.w * 4) as usize;
        let span = &mut self.data[row + x0 as usize * 4..row + x1 as usize * 4];
        for px in span.chunks_exact_mut(4) {
            over(px, [c[0], c[1], c[2]], c[3]);
        }
    }

    #[inline]
    fn cover(&mut self, x: i32, y: i32, c: Rgba, cov: f32) {
        self.blend(x, y, [c[0], c[1], c[2]], (cov * c[3] as f32) as u8);
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        self.round_rect(x, y, w, h, 0.0, c);
    }

    /// Anti-aliased rounded rectangle, clipped to the strip.
    pub fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        self.rounded(x, y, w, h, r, c, None);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn round_rect_around(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        c: Rgba,
        hole: Hole,
    ) {
        self.rounded(x, y, w, h, r, c, Some(hole));
    }

    #[allow(clippy::too_many_arguments)]
    fn rounded(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba, hole: Option<Hole>) {
        let Some((xs, ys)) = self.clip(x, y, w, h) else {
            return;
        };
        let core = solid_core(x, y, w, h, r);
        for py in ys {
            let (left, right) = match hole {
                Some(o) if (o.y0..o.y1).contains(&py) && o.x0 < o.x1 => {
                    (o.x0.clamp(xs.start, xs.end), o.x1.clamp(xs.start, xs.end))
                }
                _ => (xs.end, xs.end),
            };
            let solid = (core.y0..core.y1).contains(&py) && core.x0 < core.x1;
            for (lo, hi) in [(xs.start, left), (right, xs.end)] {
                let (s0, s1) = if solid && lo < hi {
                    (core.x0.clamp(lo, hi), core.x1.clamp(lo, hi))
                } else {
                    (hi, hi)
                };
                for px in (lo..s0).chain(s1..hi) {
                    let cov = rr_cov(px as f32 + 0.5, py as f32 + 0.5, x, y, w, h, r);
                    self.cover(px, py, c, cov);
                }
                self.fill(py, s0, s1, c);
            }
        }
    }

    fn clip(&self, x: f32, y: f32, w: f32, h: f32) -> Option<(Range<i32>, Range<i32>)> {
        let y_lo = (y.floor() as i32).max(self.y0);
        let y_hi = ((y + h).ceil() as i32).min(self.y0 + self.h);
        let x_lo = (x.floor() as i32).max(0);
        let x_hi = ((x + w).ceil() as i32).min(self.w);
        (x_lo < x_hi && y_lo < y_hi).then_some((x_lo..x_hi, y_lo..y_hi))
    }

    /// Outline of a rounded square of side `s`, `t` pixels thick, drawn inside its bounds.
    pub fn square_stroke(&mut self, x: f32, y: f32, s: f32, r: f32, t: f32, c: Rgba) {
        let (i, is, ir) = (t, s - 2.0 * t, (r - t).max(0.0));
        let cov = |px, py| {
            rr_cov(px, py, x, y, s, s, r) * (1.0 - rr_cov(px, py, x + i, y + i, is, is, ir))
        };
        self.shape(x, y, s, s, cov, c);
    }

    fn shape(&mut self, x: f32, y: f32, w: f32, h: f32, cov: impl Fn(f32, f32) -> f32, c: Rgba) {
        let Some((xs, ys)) = self.clip(x, y, w, h) else {
            return;
        };
        for py in ys {
            for px in xs.clone() {
                self.cover(px, py, c, cov(px as f32 + 0.5, py as f32 + 0.5));
            }
        }
    }

    /// Anti-aliased line segment of thickness `t` with round caps.
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, t: f32, c: Rgba) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let half = t / 2.0;
        let (bx, by) = (x0.min(x1) - half, y0.min(y1) - half);
        let (bw, bh) = ((x1 - x0).abs() + t, (y1 - y0).abs() + t);
        let cov = |cx: f32, cy: f32| {
            let s = (((cx - x0) * dx + (cy - y0) * dy) / len2).clamp(0.0, 1.0);
            let (ex, ey) = (cx - (x0 + s * dx), cy - (y0 + s * dy));
            edge(half - (ex * ex + ey * ey).sqrt())
        };
        self.shape(bx, by, bw, bh, cov, c);
    }

    /// Draws a straight RGBA image with its top-left at (x, y).
    pub fn image(&mut self, x: i32, y: i32, img: &image::RgbaImage) {
        let (w, h) = (img.width() as i32, img.height() as i32);
        let y_lo = y.max(self.y0);
        let y_hi = (y + h).min(self.y0 + self.h);
        for py in y_lo..y_hi {
            for ix in 0..w {
                let p = img.get_pixel(ix as u32, (py - y) as u32).0;
                self.blend(x + ix, py, [p[0], p[1], p[2]], p[3]);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hole {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

pub fn solid_core(x: f32, y: f32, w: f32, h: f32, r: f32) -> Hole {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    Hole {
        x0: x.ceil() as i32,
        y0: (y + r).ceil() as i32,
        x1: (x + w).floor() as i32,
        y1: (y + h - r).floor() as i32,
    }
}

#[inline]
fn over(px: &mut [u8], c: Rgb, a: u8) {
    let (sa, da) = (a as u32, px[3] as u32);
    if sa == 255 || da == 0 {
        px.copy_from_slice(&[c[0], c[1], c[2], a]);
        return;
    }
    if da == 255 {
        for k in 0..3 {
            px[k] = ((c[k] as u32 * sa + px[k] as u32 * (255 - sa) + 127) / 255) as u8;
        }
        return;
    }
    // General "over": out_a = sa + da(1 - sa), colours weighted by contribution.
    let dw = da * (255 - sa) / 255;
    let oa = sa + dw;
    for k in 0..3 {
        px[k] = ((c[k] as u32 * sa + px[k] as u32 * dw + oa / 2) / oa) as u8;
    }
    px[3] = oa as u8;
}

#[inline]
fn edge(d: f32) -> f32 {
    (d + 0.5).clamp(0.0, 1.0)
}

/// Coverage of the pixel centred at (cx, cy) by a rounded rectangle.
#[inline]
fn rr_cov(cx: f32, cy: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    if w <= 0.0 || h <= 0.0 {
        return 0.0;
    }
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let mut cov = edge(cx - x) * edge(x + w - cx) * edge(cy - y) * edge(y + h - cy);
    if r > 0.0 {
        let dx = (x + r - cx).max(cx - (x + w - r)).max(0.0);
        let dy = (y + r - cy).max(cy - (y + h - r)).max(0.0);
        if dx > 0.0 && dy > 0.0 {
            cov = cov.min(edge(r - (dx * dx + dy * dy).sqrt()));
        }
    }
    cov
}

pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

pub fn luma(c: Rgb) -> f32 {
    (0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32) / 255.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_clips_to_strip() {
        let mut c = Canvas::new(4, 2, 10, Some([0, 0, 0]));
        c.fill_rect(0.0, 0.0, 4.0, 11.0, [255, 0, 0, 255]);
        assert_eq!(&c.data[0..4], &[255, 0, 0, 255]);
        assert_eq!(&c.data[16..20], &[0, 0, 0, 255]);
    }

    #[test]
    fn blend_over_opaque() {
        let mut c = Canvas::new(1, 1, 0, Some([0, 0, 0]));
        c.blend(0, 0, [255, 255, 255], 128);
        assert_eq!(c.data, vec![128, 128, 128, 255]);
    }

    #[test]
    fn blend_over_transparent_keeps_colour() {
        let mut c = Canvas::new(1, 1, 0, None);
        c.blend(0, 0, [200, 100, 50], 64);
        assert_eq!(c.data, vec![200, 100, 50, 64]);
        c.blend(0, 0, [200, 100, 50], 64);
        assert_eq!(&c.data[..3], &[200, 100, 50]);
        assert_eq!(c.data[3], 111);
    }

    #[test]
    fn a_round_rect_matches_its_coverage_pixel_by_pixel() {
        let rects = [
            (3.3, 2.7, 40.5, 30.2, 6.0),
            (0.0, 0.0, 64.0, 48.0, 0.0),
            (-5.0, -5.0, 30.0, 100.0, 9.5),
            (10.0, 10.0, 3.0, 2.0, 5.0),
            (70.0, 5.0, 20.0, 20.0, 4.0),
        ];
        for bg in [None, Some([10, 20, 30])] {
            for (x, y, w, h, r) in rects {
                for c in [[200, 100, 50, 255], [200, 100, 50, 90]] {
                    let mut fast = Canvas::new(64, 48, 0, bg);
                    let mut slow = Canvas::new(64, 48, 0, bg);
                    for i in 0..64 {
                        fast.blend(i, i % 48, [1, 2, 3], 77);
                        slow.blend(i, i % 48, [1, 2, 3], 77);
                    }
                    let untouched = slow.data.clone();
                    fast.round_rect(x, y, w, h, r, c);
                    for py in 0..48 {
                        for px in 0..64 {
                            let cov = rr_cov(px as f32 + 0.5, py as f32 + 0.5, x, y, w, h, r);
                            slow.cover(px, py, c, cov);
                        }
                    }
                    assert!(fast.data == slow.data, "{x} {y} {w} {h} {r} {c:?}");
                    assert_eq!(fast.data != untouched, x < 64.0);
                }
            }
        }
    }

    #[test]
    fn layers_around_a_solid_core_composite_the_same() {
        let (m, w, h, r) = (6.0, 40.0, 50.0, 5.0);
        let fill = |c: &mut Canvas| {
            c.round_rect(m + 1.0, m + 1.0, w - 2.0, h - 2.0, r - 1.0, [9, 8, 7, 255])
        };
        let core = solid_core(m + 1.0, m + 1.0, w - 2.0, h - 2.0, r - 1.0);
        let layer = |s: f32| (m - s, m - s + s * 0.4, w + 2.0 * s, h + 2.0 * s, r + s);
        let mut whole = Canvas::new(52, 62, 0, None);
        let mut around = Canvas::new(52, 62, 0, None);
        for s in (1..=6).rev().map(|i| i as f32) {
            let (x, y, w, h, r) = layer(s);
            whole.round_rect(x, y, w, h, r, [0, 0, 0, 12]);
            around.round_rect_around(x, y, w, h, r, [0, 0, 0, 12], core);
        }
        whole.round_rect(m, m, w, h, r, [200, 200, 200, 30]);
        around.round_rect_around(m, m, w, h, r, [200, 200, 200, 30], core);
        let untouched = around.data.chunks(4).filter(|p| p[3] == 0).count();
        assert!(untouched > 38 * 38, "{untouched} pixels skipped");
        assert_eq!(around.data[(31 * 52 + 26) * 4 + 3], 0);
        assert_ne!(whole.data[(31 * 52 + 26) * 4 + 3], 0);
        fill(&mut whole);
        fill(&mut around);
        assert!(whole.data == around.data);
    }

    #[test]
    fn stroke_leaves_centre_empty() {
        let mut c = Canvas::new(10, 10, 0, None);
        c.square_stroke(0.0, 0.0, 10.0, 2.0, 1.0, [255, 255, 255, 255]);
        assert_eq!(c.data[(5 * 10 + 5) * 4 + 3], 0);
        assert_eq!(c.data[(5 * 10) * 4 + 3], 255);
    }
}
