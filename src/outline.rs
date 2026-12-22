//! The outline: a rail of dashes at the right edge, one per heading, that
//! opens into a panel of heading titles on hover (or `t`).

use cosmic_text::Weight;
use pulldown_cmark::HeadingLevel;

use crate::canvas::{Canvas, Rgb, Rgba, solid_core};
use crate::kitty::{self, Cell, Encoding, ImageId};
use crate::layout::{self, Fonts, Heading};
use crate::theme::Theme;

/// Deepest heading level shown.
const MAX_LEVEL: HeadingLevel = HeadingLevel::H3;

/// Where the outline can go, in pane pixels.
#[derive(Clone, Copy, PartialEq)]
pub struct Geom {
    pub width: u32,
    pub area_h: u32,
    pub cell: Cell,
    pub base: f32,
    /// Right edge of the text column.
    pub column_right: f32,
}

#[derive(Clone, Copy, PartialEq, Default)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// What an image was drawn from, to skip redrawing it.
#[derive(PartialEq)]
struct Drawn {
    generation: u64,
    current: usize,
    sel: Option<usize>,
    first: usize,
    geom: Geom,
}

struct Uploaded {
    drawn: Drawn,
    at: Option<(u32, u32)>,
}

struct Overlay {
    id: ImageId,
    uploaded: Option<Uploaded>,
}

impl Overlay {
    fn new(id: ImageId) -> Self {
        Overlay { id, uploaded: None }
    }

    fn shows(&self, drawn: &Drawn) -> bool {
        self.uploaded.as_ref().is_some_and(|u| u.drawn == *drawn)
    }

    fn upload(&mut self, out: &mut Vec<u8>, drawn: Drawn, canvas: &Canvas) {
        let size = (canvas.w as u32, canvas.h as u32);
        kitty::transmit(out, self.id, size, &canvas.data, Encoding::Zlib);
        self.uploaded = Some(Uploaded { drawn, at: None });
    }

    fn place(&mut self, out: &mut Vec<u8>, at: (u32, u32), cell: Cell) {
        if let Some(uploaded) = &mut self.uploaded
            && uploaded.at != Some(at)
        {
            kitty::overlay(out, self.id, at.0, at.1, cell);
            uploaded.at = Some(at);
        }
    }

    fn hide(&mut self, out: &mut Vec<u8>) {
        if let Some(uploaded) = &mut self.uploaded
            && uploaded.at.take().is_some()
        {
            kitty::unplace(out, self.id);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Panel {
    Closed,
    Hovered { sel: Option<usize> },
    Open { sel: Option<usize>, hovered: bool },
}

pub struct Outline {
    rail_image: Overlay,
    panel_image: Overlay,
    state: Panel,
    /// Headings shown, as indices into `Layout::headings`.
    entries: Vec<usize>,
    /// Bumped when the headings change.
    generation: u64,
    /// Shown in the panel header: the document's name.
    title: String,
    rail: Option<Rect>,
    panel: Option<Rect>,
    /// Panel rows: entry index and row rect, in pane pixels.
    rows: Vec<(usize, Rect)>,
}

fn rgba(c: Rgb, a: f32) -> Rgba {
    [c[0], c[1], c[2], (a * 255.0).round() as u8]
}

impl Outline {
    pub fn new(rail: ImageId, panel: ImageId) -> Self {
        Outline {
            rail_image: Overlay::new(rail),
            panel_image: Overlay::new(panel),
            state: Panel::Closed,
            entries: Vec::new(),
            generation: 0,
            title: String::new(),
            rail: None,
            panel: None,
            rows: Vec::new(),
        }
    }

    pub fn relaid(&mut self, title: String, headings: &[Heading]) {
        self.generation += 1;
        self.title = title;
        self.entries = (0..headings.len())
            .filter(|&i| headings[i].level <= MAX_LEVEL)
            .collect();
        self.state = match self.state {
            _ if self.is_empty() => Panel::Closed,
            Panel::Closed => Panel::Closed,
            Panel::Hovered { .. } => Panel::Hovered { sel: None },
            Panel::Open { hovered, .. } => Panel::Open { sel: None, hovered },
        };
    }

    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn is_empty(&self) -> bool {
        self.entries.len() < 2
    }

    /// The entry whose section contains document offset `y`.
    pub fn current(&self, headings: &[Heading], y: f32) -> usize {
        self.entries
            .iter()
            .rposition(|&i| headings[i].y <= y)
            .unwrap_or(0)
    }

    pub fn heading(&self, entry: usize) -> Option<usize> {
        self.entries.get(entry).copied()
    }

    pub fn is_open(&self) -> bool {
        matches!(self.state, Panel::Open { .. })
    }

    fn shown(&self) -> bool {
        self.state != Panel::Closed
    }

    pub fn sel(&self) -> Option<usize> {
        match self.state {
            Panel::Closed => None,
            Panel::Hovered { sel } | Panel::Open { sel, .. } => sel,
        }
    }

    fn hovered(&self) -> bool {
        match self.state {
            Panel::Closed => false,
            Panel::Hovered { .. } => true,
            Panel::Open { hovered, .. } => hovered,
        }
    }

    pub fn open(&mut self, sel: usize) -> bool {
        if self.is_empty() {
            return false;
        }
        self.state = Panel::Open {
            sel: Some(sel.min(self.entries.len() - 1)),
            hovered: self.hovered(),
        };
        true
    }

    pub fn close(&mut self) {
        self.state = if self.hovered() {
            Panel::Hovered { sel: None }
        } else {
            Panel::Closed
        };
    }

    pub fn toggle(&mut self) {
        if self.is_open() {
            self.close();
        } else if !self.is_empty() {
            self.state = Panel::Open {
                sel: self.sel(),
                hovered: self.hovered(),
            };
        }
    }

    pub fn pointer(&mut self, x: f32, y: f32) -> bool {
        let over = self.contains(x, y);
        let row = self.row_at(x, y).or(self.sel());
        let next = match self.state {
            Panel::Open { sel, .. } => Panel::Open {
                sel: if over { row } else { sel },
                hovered: over,
            },
            _ if over => Panel::Hovered { sel: row },
            _ => Panel::Closed,
        };
        let changed = next != self.state;
        self.state = next;
        changed
    }

    pub fn pointer_left(&mut self) {
        self.state = match self.state {
            Panel::Open { sel, .. } => Panel::Open {
                sel,
                hovered: false,
            },
            _ => Panel::Closed,
        };
    }

    /// Whether (x, y) in pane pixels is over the rail (with some slack) or the panel.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let near_rail = self.rail.is_some_and(|r| {
            let slack = r.w.max(12.0);
            Rect {
                x: r.x - slack,
                y: r.y - slack,
                w: r.w + 2.0 * slack,
                h: r.h + 2.0 * slack,
            }
            .contains(x, y)
        });
        near_rail || (self.shown() && self.panel.is_some_and(|p| p.contains(x, y)))
    }

    /// The entry under (x, y) in the open panel.
    pub fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.shown() {
            return None;
        }
        self.rows
            .iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(e, _)| *e)
    }

    /// Places the rail and, when shown, the panel; uploads them only when they change.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        out: &mut Vec<u8>,
        fonts: &mut Fonts,
        theme: &Theme,
        headings: &[Heading],
        current: usize,
        geom: Geom,
    ) {
        self.rail = None;
        if self.is_empty() {
            self.rail_image.hide(out);
            self.hide_panel(out);
            return;
        }
        self.draw_rail(out, theme, headings, current, geom);
        if self.shown() {
            self.draw_panel(out, fonts, theme, headings, current, geom);
        } else {
            self.hide_panel(out);
        }
    }

    fn hide_panel(&mut self, out: &mut Vec<u8>) {
        self.panel_image.hide(out);
        self.panel = None;
        self.rows.clear();
    }

    /// The terminal reported image `id` missing: upload it again if it's ours.
    pub fn lost(&mut self, id: ImageId) -> bool {
        let mut ours = [&mut self.rail_image, &mut self.panel_image].into_iter();
        let Some(image) = ours.find(|image| image.id == id) else {
            return false;
        };
        image.uploaded = None;
        true
    }

    pub fn free(&self, out: &mut Vec<u8>) {
        kitty::free(out, self.rail_image.id);
        kitty::free(out, self.panel_image.id);
    }

    fn draw_rail(
        &mut self,
        out: &mut Vec<u8>,
        theme: &Theme,
        headings: &[Heading],
        current: usize,
        geom: Geom,
    ) {
        let b = geom.base;
        let entries = &self.entries;
        let n = entries.len() as f32;
        let thick = (b * 0.1).round().max(2.0);
        let pitch = (geom.area_h as f32 * 0.7 / n)
            .min((b * 0.55).round())
            .max(thick + 2.0)
            .floor();
        let w = (b * 1.0).round();
        let h = pitch * n;
        let x = (geom.width as f32 - w - (b * 0.8).round()).max(0.0);
        let y = ((geom.area_h as f32 - h) / 2.0).max(0.0).round();
        if x < geom.column_right + b * 0.8 || h > geom.area_h as f32 {
            // No room beside the text: the panel still opens with `t`.
            self.rail_image.hide(out);
            return;
        }
        let rect = Rect { x, y, w, h };
        self.rail = Some(rect);
        let drawn = Drawn {
            generation: self.generation,
            current,
            sel: None,
            first: 0,
            geom,
        };
        if !self.rail_image.shows(&drawn) {
            let top = entries
                .iter()
                .map(|&i| headings[i].level)
                .min()
                .unwrap_or(HeadingLevel::H1);
            let mut c = Canvas::new(w as u32, h as u32, 0, None);
            for (k, &i) in entries.iter().enumerate() {
                let depth = (headings[i].level as u8 - top as u8) as f32;
                let len = (w * (1.0 - 0.25 * depth)).max(w * 0.4).round();
                let alpha = if k == current { 0.9 } else { 0.28 };
                let dy = k as f32 * pitch + ((pitch - thick) / 2.0).floor();
                c.round_rect(w - len, dy, len, thick, thick / 2.0, rgba(theme.fg, alpha));
            }
            self.rail_image.upload(out, drawn, &c);
        }
        self.rail_image.place(out, (x as u32, y as u32), geom.cell);
    }

    #[allow(clippy::too_many_arguments)]
    /// The panel: a header (chevron, document name, heading count) over the
    /// headings, with a guide line on the left marking the current section.
    fn draw_panel(
        &mut self,
        out: &mut Vec<u8>,
        fonts: &mut Fonts,
        theme: &Theme,
        headings: &[Heading],
        current: usize,
        geom: Geom,
    ) {
        let b = geom.base;
        let entries = &self.entries;
        let sel = self.sel();
        let size = (b * 0.78).round();
        let row_h = (size * 2.05).round();
        let pad = (b * 0.4).round();
        let r = (b * 0.5).round();
        // Room around the panel for its shadow.
        let m = (b * 0.5).round();
        let chev = size * 0.3;
        let title_x = (pad * 1.2 + chev * 2.0 + pad * 0.6).round();
        let guide_x = title_x;
        let text_x = (guide_x + pad * 0.9).round();
        let indent = (pad * 0.9).round();
        let levels: Vec<HeadingLevel> = entries.iter().map(|&i| headings[i].level).collect();
        let top = levels.iter().copied().min().unwrap_or(HeadingLevel::H1);
        // A lone top-level heading is the document's title: it sits with the
        // sections rather than above them.
        let top = match levels.iter().filter(|&&l| l == top).count() {
            1 => levels
                .iter()
                .copied()
                .filter(|&l| l > top)
                .min()
                .unwrap_or(top),
            _ => top,
        };
        let max_w = (geom.width as f32 * 0.5).min(b * 22.0).max(b * 8.0);
        let labels: Vec<_> = entries
            .iter()
            .map(|&i| {
                let depth = (headings[i].level as u8).saturating_sub(top as u8) as f32;
                let room = max_w - text_x - pad - depth * indent;
                let buf = layout::label(fonts, &headings[i].text, size, Weight::NORMAL, room);
                (depth, buf)
            })
            .collect();
        let count = layout::label(
            fonts,
            &entries.len().to_string(),
            size,
            Weight::NORMAL,
            max_w,
        );
        let count_w = layout::buf_width(&count);
        let title_room = max_w - title_x - count_w - pad * 2.5;
        let title = layout::label(fonts, &self.title, size, Weight::NORMAL, title_room);
        let text_w = labels
            .iter()
            .map(|(d, buf)| text_x + d * indent + layout::buf_width(buf) + pad * 1.5)
            .chain([title_x + layout::buf_width(&title) + count_w + pad * 2.5])
            .fold(0.0, f32::max);
        let w = text_w.clamp(b * 8.0, max_w).round();
        let head_h = row_h;
        let list_top = (pad * 0.5 + head_h + pad * 0.4).round();
        let chrome = list_top + pad * 0.6;
        let fit = ((geom.area_h as f32 * 0.85 - chrome) / row_h)
            .floor()
            .max(1.0) as usize;
        let visible = entries.len().min(fit);
        let focus = sel.unwrap_or(current);
        let first = focus
            .saturating_sub(visible / 2)
            .min(entries.len() - visible);
        let h = (chrome + visible as f32 * row_h).round();
        let right = geom.width as f32 - (b * 0.4).round();
        let x = (right - w).max(m).round();
        let mid = self
            .rail
            .map_or(geom.area_h as f32 / 2.0, |r| r.y + r.h / 2.0);
        let y = (mid - h / 2.0)
            .clamp(m, (geom.area_h as f32 - h - m).max(m))
            .round();
        self.panel = Some(Rect { x, y, w, h });
        self.rows = (first..first + visible)
            .map(|e| {
                let ry = y + list_top + (e - first) as f32 * row_h;
                (
                    e,
                    Rect {
                        x,
                        y: ry,
                        w,
                        h: row_h,
                    },
                )
            })
            .collect();
        let drawn = Drawn {
            generation: self.generation,
            current,
            sel,
            first,
            geom,
        };
        if !self.panel_image.shows(&drawn) {
            let (cw, ch) = (w + 2.0 * m, h + 2.0 * m);
            let mut c = Canvas::new(cw as u32, ch as u32, 0, None);
            let dark = crate::canvas::luma(theme.page) < 0.5;
            let shadow = if dark { 0.05 } else { 0.025 };
            let core = solid_core(m + 1.0, m + 1.0, w - 2.0, h - 2.0, r - 1.0);
            for i in (1..=m as i32).rev() {
                let s = i as f32;
                c.round_rect_around(
                    m - s,
                    m - s + s * 0.4,
                    w + 2.0 * s,
                    h + 2.0 * s,
                    r + s,
                    [0, 0, 0, (shadow * 255.0) as u8],
                    core,
                );
            }
            c.round_rect_around(m, m, w, h, r, rgba(theme.fg, 0.12), core);
            c.round_rect(
                m + 1.0,
                m + 1.0,
                w - 2.0,
                h - 2.0,
                r - 1.0,
                rgba(theme.page, 1.0),
            );
            let (ox, oy) = (m, m);
            let hy = oy + pad * 0.5;
            c.round_rect(
                ox + pad * 0.5,
                hy,
                w - pad,
                head_h,
                r * 0.6,
                rgba(theme.fg, 0.07),
            );
            let (cx, cy) = (ox + pad * 1.2 + chev, hy + head_h / 2.0);
            let ct = (b * 0.07).max(1.2);
            let chev_c = rgba(theme.muted, 1.0);
            c.line(
                cx - chev,
                cy - chev * 0.45,
                cx,
                cy + chev * 0.45,
                ct,
                chev_c,
            );
            c.line(
                cx,
                cy + chev * 0.45,
                cx + chev,
                cy - chev * 0.45,
                ct,
                chev_c,
            );
            let ty = |buf| hy + ((head_h - layout::buf_height(buf)) / 2.0).round();
            layout::draw_text(
                fonts,
                &mut c,
                ox + title_x,
                ty(&title),
                &title,
                theme.heading,
            );
            let count_x = ox + w - pad * 1.2 - count_w;
            layout::draw_text(fonts, &mut c, count_x, ty(&count), &count, theme.muted);
            let ly = oy + list_top;
            let gx = ox + guide_x;
            c.fill_rect(gx, ly, 1.0, visible as f32 * row_h, rgba(theme.fg, 0.14));
            for (k, (depth, buf)) in labels[first..first + visible].iter().enumerate() {
                let e = first + k;
                let ry = ly + k as f32 * row_h;
                if Some(e) == sel {
                    let hx = gx + pad * 0.4;
                    let hl = rgba(theme.fg, 0.07);
                    c.round_rect(
                        hx,
                        ry + 2.0,
                        ox + w - pad * 0.5 - hx,
                        row_h - 4.0,
                        r * 0.5,
                        hl,
                    );
                }
                let color = if e == current {
                    c.fill_rect(
                        gx - 0.5,
                        ry + row_h * 0.22,
                        2.0,
                        row_h * 0.56,
                        rgba(theme.heading, 0.9),
                    );
                    theme.heading
                } else {
                    theme.muted
                };
                let ty = ry + ((row_h - layout::buf_height(buf)) / 2.0).round();
                layout::draw_text(fonts, &mut c, ox + text_x + depth * indent, ty, buf, color);
            }
            self.panel_image.upload(out, drawn, &c);
        }
        let at = ((x - m) as u32, (y - m) as u32);
        self.panel_image.place(out, at, geom.cell);
    }
}
