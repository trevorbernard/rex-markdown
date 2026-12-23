//! The outline: a rail of dashes at the right edge, one per heading, that
//! opens into a panel of heading titles on hover (or `t`).

use std::collections::BTreeMap;
use std::ops::Range;

use cosmic_text::Weight;
use pulldown_cmark::HeadingLevel;

use crate::canvas::{Canvas, Rgb, Rgba, solid_core};
use crate::kitty::{self, Cell, Encoding, ImageId, Layer, Placement};
use crate::layout::{self, Fonts, Heading};
use crate::text::Text;
use crate::theme::Theme;
use crate::tiles::Ids;

/// Deepest heading level shown.
const MAX_LEVEL: HeadingLevel = HeadingLevel::H3;
const GROUP: usize = 8;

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
#[derive(Clone, Copy, PartialEq)]
struct Drawn {
    generation: u64,
    current: Option<usize>,
    geom: Geom,
}

#[derive(Clone, Copy, PartialEq)]
struct Spot {
    x: u32,
    y: u32,
    src: [u32; 4],
}

struct Uploaded {
    drawn: Drawn,
    at: Option<Spot>,
}

struct Overlay {
    id: ImageId,
    layer: Layer,
    uploaded: Option<Uploaded>,
}

impl Overlay {
    fn new(id: ImageId, layer: Layer) -> Self {
        Overlay {
            id,
            layer,
            uploaded: None,
        }
    }

    fn update(&mut self, out: &mut Vec<u8>, drawn: Drawn, draw: impl FnOnce() -> Canvas) {
        if self.uploaded.as_ref().is_some_and(|u| u.drawn == drawn) {
            return;
        }
        let canvas = draw();
        let size = (canvas.w as u32, canvas.h as u32);
        kitty::transmit(out, self.id, size, &canvas.data, Encoding::Zlib);
        self.uploaded = Some(Uploaded { drawn, at: None });
    }

    fn place(&mut self, out: &mut Vec<u8>, at: Spot, cell: Cell) {
        if let Some(uploaded) = &mut self.uploaded
            && uploaded.at != Some(at)
        {
            let placement = Placement {
                id: self.id,
                part: 1,
                x: at.x,
                y: at.y,
                src: at.src,
                layer: self.layer,
            };
            kitty::place(out, cell, &placement);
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

struct Label {
    x: f32,
    text: Text,
}

struct Menu {
    generation: u64,
    geom: Geom,
    title: Text,
    count: Text,
    labels: Vec<Label>,
    visible: usize,
    row_h: f32,
    pad: f32,
    radius: f32,
    margin: f32,
    chevron: f32,
    guide_x: f32,
    list_top: f32,
    w: f32,
    h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Panel {
    Closed,
    Hovered { sel: Option<usize> },
    Open { sel: Option<usize>, hovered: bool },
}

pub struct Outline {
    rail_image: Overlay,
    frame: Overlay,
    highlight: Overlay,
    groups: BTreeMap<usize, Overlay>,
    menu: Option<Menu>,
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
    pub fn new(ids: &mut Ids) -> Self {
        Outline {
            rail_image: Overlay::new(ids.alloc(), Layer::Rail),
            frame: Overlay::new(ids.alloc(), Layer::Panel),
            highlight: Overlay::new(ids.alloc(), Layer::Highlight),
            groups: BTreeMap::new(),
            menu: None,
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
        ids: &mut Ids,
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
            self.draw_panel(out, ids, fonts, theme, headings, current, geom);
        } else {
            self.hide_panel(out);
        }
    }

    fn panel_images(&mut self) -> impl Iterator<Item = &mut Overlay> {
        [&mut self.frame, &mut self.highlight]
            .into_iter()
            .chain(self.groups.values_mut())
    }

    fn hide_panel(&mut self, out: &mut Vec<u8>) {
        self.panel_images().for_each(|image| image.hide(out));
        self.panel = None;
        self.rows.clear();
    }

    /// The terminal reported image `id` missing: upload it again if it's ours.
    pub fn lost(&mut self, id: ImageId) -> bool {
        if self.rail_image.id == id {
            self.rail_image.uploaded = None;
            return true;
        }
        let lost = self.panel_images().find(|image| image.id == id);
        lost.map(|image| image.uploaded = None).is_some()
    }

    pub fn free(&mut self, out: &mut Vec<u8>) {
        kitty::free(out, self.rail_image.id);
        self.panel_images()
            .for_each(|image| kitty::free(out, image.id));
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
            current: Some(current),
            geom,
        };
        self.rail_image.update(out, drawn, || {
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
            c
        });
        let at = Spot {
            x: x as u32,
            y: y as u32,
            src: [0, 0, w as u32, h as u32],
        };
        self.rail_image.place(out, at, geom.cell);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_panel(
        &mut self,
        out: &mut Vec<u8>,
        ids: &mut Ids,
        fonts: &mut Fonts,
        theme: &Theme,
        headings: &[Heading],
        current: usize,
        geom: Geom,
    ) {
        let generation = self.generation;
        let kept = (self.menu.take()).filter(|m| (m.generation, m.geom) == (generation, geom));
        let menu = kept.unwrap_or_else(|| {
            Menu::new(
                fonts,
                &self.title,
                headings,
                &self.entries,
                generation,
                geom,
            )
        });
        let Menu {
            visible,
            row_h,
            margin,
            w,
            h,
            ..
        } = menu;
        let sel = self.sel();
        let first = sel
            .unwrap_or(current)
            .saturating_sub(visible / 2)
            .min(menu.labels.len() - visible);
        let shown = first..first + visible;
        let right = geom.width as f32 - (geom.base * 0.4).round();
        let x = (right - w).max(margin).round();
        let mid = self
            .rail
            .map_or(geom.area_h as f32 / 2.0, |r| r.y + r.h / 2.0);
        let y = (mid - h / 2.0)
            .clamp(margin, (geom.area_h as f32 - h - margin).max(margin))
            .round();
        let row_y = |entry: usize| y + menu.list_top + (entry - first) as f32 * row_h;
        self.panel = Some(Rect { x, y, w, h });
        self.rows = shown
            .clone()
            .map(|entry| {
                let y = row_y(entry);
                (entry, Rect { x, y, w, h: row_h })
            })
            .collect();

        let drawn = Drawn {
            generation,
            current: None,
            geom,
        };
        self.frame
            .update(out, drawn, || menu.draw_frame(fonts, theme));
        let at = Spot {
            x: (x - margin) as u32,
            y: (y - margin) as u32,
            src: [0, 0, (w + 2.0 * margin) as u32, (h + 2.0 * margin) as u32],
        };
        self.frame.place(out, at, geom.cell);

        match sel.filter(|entry| shown.contains(entry)) {
            Some(entry) => {
                self.highlight
                    .update(out, drawn, || menu.draw_highlight(theme));
                let at = Spot {
                    x: x as u32,
                    y: row_y(entry) as u32,
                    src: [0, 0, w as u32, row_h as u32],
                };
                self.highlight.place(out, at, geom.cell);
            }
            None => self.highlight.hide(out),
        }

        let groups = shown.start / GROUP..(shown.end - 1) / GROUP + 1;
        self.groups.retain(|group, image| {
            let near = groups.start.saturating_sub(1)..groups.end + 1;
            if !near.contains(group) {
                kitty::free(out, image.id);
            } else if !groups.contains(group) {
                image.hide(out);
            }
            near.contains(group)
        });
        for group in groups {
            let entries = group * GROUP..((group + 1) * GROUP).min(menu.labels.len());
            let image = self
                .groups
                .entry(group)
                .or_insert_with(|| Overlay::new(ids.alloc(), Layer::Rows));
            let current = Some(current).filter(|entry| entries.contains(entry));
            let drawn = Drawn { current, ..drawn };
            image.update(out, drawn, || {
                menu.draw_rows(fonts, theme, entries.clone(), current)
            });
            let from = entries.start.max(shown.start);
            let rows = entries.end.min(shown.end) - from;
            let skipped = (from - entries.start) as u32;
            let at = Spot {
                x: x as u32,
                y: row_y(from) as u32,
                src: [
                    0,
                    skipped * row_h as u32,
                    w as u32,
                    rows as u32 * row_h as u32,
                ],
            };
            image.place(out, at, geom.cell);
        }
        self.menu = Some(menu);
    }
}

impl Menu {
    fn new(
        fonts: &mut Fonts,
        title: &str,
        headings: &[Heading],
        entries: &[usize],
        generation: u64,
        geom: Geom,
    ) -> Self {
        let b = geom.base;
        let size = (b * 0.78).round();
        let row_h = (size * 2.05).round();
        let pad = (b * 0.4).round();
        let chevron = size * 0.3;
        let guide_x = (pad * 1.2 + chevron * 2.0 + pad * 0.6).round();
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
        let mut label = |text: &str, room| layout::label(fonts, text, size, Weight::NORMAL, room);
        let labels: Vec<Label> = entries
            .iter()
            .map(|&i| {
                let depth = (headings[i].level as u8).saturating_sub(top as u8) as f32;
                let x = text_x + depth * indent;
                let text = label(&headings[i].text, max_w - x - pad);
                Label { x, text }
            })
            .collect();
        let count = label(&entries.len().to_string(), max_w);
        let title = label(title, max_w - guide_x - count.width() - pad * 2.5);
        let text_w = labels
            .iter()
            .map(|label| label.x + label.text.width() + pad * 1.5)
            .chain([guide_x + title.width() + count.width() + pad * 2.5])
            .fold(0.0, f32::max);
        let list_top = (pad * 0.5 + row_h + pad * 0.4).round();
        let chrome = list_top + pad * 0.6;
        let fit = ((geom.area_h as f32 * 0.85 - chrome) / row_h)
            .floor()
            .max(1.0) as usize;
        let visible = entries.len().min(fit);
        Menu {
            generation,
            geom,
            title,
            count,
            labels,
            visible,
            row_h,
            pad,
            radius: (b * 0.5).round(),
            margin: (b * 0.5).round(),
            chevron,
            guide_x,
            list_top,
            w: text_w.clamp(b * 8.0, max_w).round(),
            h: (chrome + visible as f32 * row_h).round(),
        }
    }

    fn draw_frame(&self, fonts: &mut Fonts, theme: &Theme) -> Canvas {
        let &Menu {
            row_h,
            pad,
            radius: r,
            margin: m,
            chevron: chev,
            w,
            h,
            ..
        } = self;
        let mut c = Canvas::new((w + 2.0 * m) as u32, (h + 2.0 * m) as u32, 0, None);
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
        let page = rgba(theme.page, 1.0);
        c.round_rect(m + 1.0, m + 1.0, w - 2.0, h - 2.0, r - 1.0, page);
        let hy = m + pad * 0.5;
        let head = rgba(theme.fg, 0.07);
        c.round_rect(m + pad * 0.5, hy, w - pad, row_h, r * 0.6, head);
        let (cx, cy) = (m + pad * 1.2 + chev, hy + row_h / 2.0);
        let (above, below) = (cy - chev * 0.45, cy + chev * 0.45);
        let thick = (self.geom.base * 0.07).max(1.2);
        let muted = rgba(theme.muted, 1.0);
        c.line(cx - chev, above, cx, below, thick, muted);
        c.line(cx, below, cx + chev, above, thick, muted);
        let ty = |text: &Text| hy + ((row_h - text.height()) / 2.0).round();
        let (title, count) = (&self.title, &self.count);
        let title_x = m + self.guide_x;
        layout::draw_text(fonts, &mut c, title_x, ty(title), title, theme.heading);
        let count_x = m + w - pad * 1.2 - count.width();
        layout::draw_text(fonts, &mut c, count_x, ty(count), count, theme.muted);
        let guide_h = self.visible as f32 * row_h;
        let guide = rgba(theme.fg, 0.14);
        c.fill_rect(m + self.guide_x, m + self.list_top, 1.0, guide_h, guide);
        c
    }

    fn draw_highlight(&self, theme: &Theme) -> Canvas {
        let &Menu { w, row_h, pad, .. } = self;
        let mut c = Canvas::new(w as u32, row_h as u32, 0, None);
        let x = self.guide_x + pad * 0.4;
        let fill = rgba(theme.fg, 0.07);
        let r = self.radius * 0.5;
        c.round_rect(x, 2.0, w - pad * 0.5 - x, row_h - 4.0, r, fill);
        c
    }

    fn draw_rows(
        &self,
        fonts: &mut Fonts,
        theme: &Theme,
        entries: Range<usize>,
        current: Option<usize>,
    ) -> Canvas {
        let row_h = self.row_h;
        let mut c = Canvas::new(self.w as u32, entries.len() as u32 * row_h as u32, 0, None);
        for (k, entry) in entries.enumerate() {
            let y = k as f32 * row_h;
            let color = if Some(entry) == current {
                let mark = rgba(theme.heading, 0.9);
                let (x, h) = (self.guide_x - 0.5, row_h * 0.56);
                c.fill_rect(x, y + row_h * 0.22, 2.0, h, mark);
                theme.heading
            } else {
                theme.muted
            };
            let Label { x, text } = &self.labels[entry];
            let ty = y + ((row_h - text.height()) / 2.0).round();
            layout::draw_text(fonts, &mut c, *x, ty, text, color);
        }
        c
    }
}
