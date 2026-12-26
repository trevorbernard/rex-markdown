use std::collections::HashMap;
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Write};
use std::ops::{ControlFlow, Range};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::canvas::Canvas;
use crate::diff;
use crate::doc::{self, Doc};
use crate::highlight;
use crate::kitty::{self, Cell, Encoding, ImageId, Layer, Placement};
use crate::layout::{self, Changes, Fonts, ImageCache, Layout, TextRow};
use crate::outline::{self, Outline};
use crate::reveal::{Reveal, Segment};
use crate::rex::{self, Control, Resume, Status};
use crate::term::{self, Event, Replies, Size, Tty};
use crate::theme::{Config, Measure, Theme, Zoom};
use crate::tiles::{Ids, Tiles};
use crate::watch::{Stamp, Watch};

const TILE: u32 = 512;
const CODE_W: u32 = 2048;
const KEPT_VIEWS: u64 = 9;
const POLL: Duration = Duration::from_millis(250);
const QUIET: Duration = Duration::from_millis(100);
const PATIENCE: Duration = Duration::from_secs(1);
/// Frame interval while text types in.
const FRAME: Duration = Duration::from_millis(16);
/// How long the first paint waits for code highlighters.
const WARM_WAIT: Duration = Duration::from_millis(40);
/// When to ask again for terminal colours that weren't answered at startup.
const COLOR_RETRIES: [Duration; 2] = [Duration::from_millis(1500), Duration::from_millis(4000)];
/// How long the pane size must hold still before the page is laid out again.
const SETTLE: Duration = Duration::from_millis(60);
const GLIMPSE: usize = 60;
const HOLD: Duration = Duration::from_millis(500);
const FLASH: Duration = Duration::from_secs(3);
const RESUME_WAIT: Duration = Duration::from_secs(1);

pub struct Opts {
    pub file: Option<PathBuf>,
    pub follow: Option<PathBuf>,
    pub at: Option<Share>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Share(f32);

impl std::str::FromStr for Share {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s.parse::<f32>() {
            Ok(n) if n.is_finite() => Ok(Share(n.clamp(0.0, 1.0))),
            _ => Err(format!("{s} is not a number from 0 to 1")),
        }
    }
}

struct Followed {
    control: Control,
    seen: Option<Stamp>,
    wanted: Option<Wanted>,
}

struct Wanted {
    path: PathBuf,
    invalid: Option<Stamp>,
}

struct Changing {
    stamp: Stamp,
    since: Instant,
    first: Instant,
}

#[derive(Clone, Copy, PartialEq)]
enum Start {
    Top,
    Elsewhere,
}

#[derive(Clone, Copy, PartialEq)]
struct Laid {
    width: u32,
    base: f32,
}

#[derive(Hash)]
enum Piece {
    Text { row: u32, col: u32 },
    Thumb { w: u32 },
}

fn piece(code: u64, piece: Piece) -> u64 {
    let mut hasher = DefaultHasher::new();
    (code, piece).hash(&mut hasher);
    hasher.finish()
}

struct Strip {
    top: u32,
    h: u32,
    key: Option<u64>,
}

fn cut(cuts: &[f32], doc_h: u32) -> Vec<Strip> {
    let starts = cuts.iter().skip(1).map(|at| *at as u32);
    let mut strips = Vec::new();
    let mut top = 0;
    for edge in starts.chain([doc_h]) {
        while top < edge.min(doc_h) {
            let h = TILE.min(edge.min(doc_h) - top);
            strips.push(Strip { top, h, key: None });
            top += h;
        }
    }
    strips
}

enum Source {
    File { path: PathBuf, stamp: Option<Stamp> },
    Stdin,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Focus {
    Here,
    Away { reported: bool },
}

struct Viewer {
    tty: Tty,
    fonts: Fonts,
    images: ImageCache,
    theme: Theme,
    cell_fallback: Option<(u16, u16)>,
    size: Size,
    source: Source,
    src: String,
    doc: Doc,
    layout: Layout,
    partial: bool,
    zoom: Zoom,
    animate: bool,
    /// The typing reveal in progress.
    reveal: Option<Reveal>,
    scroll: f32,
    scrolled_down: bool,
    tiles: Tiles,
    strips: Vec<Strip>,
    sideways: HashMap<(u64, usize), f32>,
    ids: Ids,
    /// Width and base size the current layout was made for.
    laid: Laid,
    relayout_at: Option<Instant>,
    held_until: Option<Instant>,
    /// Row the status line was last drawn on.
    status_row: Option<u16>,
    history: Vec<(PathBuf, f32)>,
    focus: Focus,
    msg: Option<(String, Instant)>,
    followed: Option<Followed>,
    resume: Option<Resume>,
    resume_at: Option<Instant>,
    out: Vec<u8>,
    dirty: bool,
    outline: Outline,
    /// Block sources as last seen, and what changed since.
    baseline: Vec<String>,
    changes: Changes,
    watch: Watch,
    changing: Option<Changing>,
    /// Readable once the highlighters being built in the background are ready.
    warming: Option<UnixStream>,
    config: Config,
    /// The terminal's foreground and background, as far as it has answered.
    term_colors: (Option<crate::canvas::Rgb>, Option<crate::canvas::Rgb>),
    /// When to ask again for colours a new pane didn't answer at startup
    /// (Rex answers once the pane is attached).
    ask_colors: Vec<Instant>,
}

fn read_source(file: Option<&Path>) -> io::Result<(Source, String)> {
    match file {
        Some(p) if p != Path::new("-") => {
            let path = std::fs::canonicalize(p)?;
            let stamp = Stamp::of(&path);
            let src = std::fs::read_to_string(&path)?;
            Ok((Source::File { path, stamp }, src))
        }
        _ => Ok((Source::Stdin, io::read_to_string(io::stdin())?)),
    }
}

pub fn run(opts: Opts) -> io::Result<()> {
    let followed = opts.follow.map(|target| Followed {
        seen: Stamp::of(&target),
        control: Control { target },
        wanted: None,
    });
    let file = followed
        .as_ref()
        .and_then(|f| f.control.read_target())
        .filter(|p| p.is_file())
        .or(opts.file);
    let read = read_source(file.as_deref())?;
    // Highlighters build while the terminal answers its queries and fonts load.
    let doc = doc::parse(&read.1);
    let warming = highlight::warm(highlight::missing(&doc));
    let mut tty = Tty::open()?;
    tty.wake_on_signals();
    let replies = tty.query();
    let config = Config::load();
    let size = tty.settled_size(replies.cell);
    let mut v = Viewer::new(tty, size, replies, config, read, doc, followed);
    v.warming = warming;
    if let (Some(f), Some(block)) = (&v.followed, own_block()) {
        f.control.register(&block);
    }
    v.rewatch();
    term::keep_panics();
    v.tty.enter()?;
    // The first paint waits briefly for highlighters; later ones recolour.
    v.await_warming();
    let start = match opts.at {
        Some(Share(at)) if at > 0.0 => Start::Elsewhere,
        _ => Start::Top,
    };
    v.first_layout(start);
    if let Some(Share(at)) = opts.at {
        v.set_scroll(at * v.max_scroll());
    }
    if let Some(problem) = v.config.ignored.first().cloned() {
        v.flash(problem);
    }
    v.announce();
    let result = loop {
        let result = v.event_loop();
        if result.is_err() || term::terminated() || v.release(own_block().as_deref()) {
            break result;
        }
    };
    v.shutdown();
    result
}

impl Viewer {
    fn new(
        tty: Tty,
        size: Size,
        replies: Replies,
        config: Config,
        read: (Source, String),
        doc: Doc,
        followed: Option<Followed>,
    ) -> Self {
        let (source, src) = read;
        let baseline = diff::sources(&src, &doc);
        let pid = (std::process::id() & 0xffff) << 12;
        let mut ids = Ids::new(ImageId::new(pid | 1).unwrap_or(ImageId::FIRST));
        let outline = Outline::new(&mut ids);
        Viewer {
            tty,
            fonts: config.fonts(),
            images: ImageCache::new(),
            theme: config.theme(replies.fg, replies.bg),
            cell_fallback: replies.cell,
            size,
            source,
            src,
            doc,
            layout: Layout::default(),
            partial: false,
            zoom: config.scale,
            animate: config.animate,
            reveal: None,
            scroll: 0.0,
            scrolled_down: true,
            tiles: Tiles::default(),
            strips: Vec::new(),
            sideways: HashMap::new(),
            ids,
            laid: Laid {
                width: 0,
                base: 0.0,
            },
            relayout_at: None,
            held_until: None,
            status_row: None,
            history: Vec::new(),
            focus: match followed {
                None => Focus::Here,
                Some(_) => Focus::Away { reported: false },
            },
            msg: None,
            followed,
            resume: Resume::from_env(),
            resume_at: None,
            out: Vec::new(),
            dirty: true,
            outline,
            baseline,
            changes: Changes::default(),
            watch: Watch::new(),
            changing: None,
            warming: None,
            term_colors: (replies.fg, replies.bg),
            ask_colors: if replies.bg.is_none() {
                let now = Instant::now();
                COLOR_RETRIES.iter().map(|d| now + *d).rev().collect()
            } else {
                Vec::new()
            },
            config,
        }
    }

    fn area_h(&self) -> u32 {
        (self.size.rows as u32 - 1) * self.size.ch as u32
    }

    fn cell(&self) -> Cell {
        Cell {
            w: self.size.cw as u32,
            h: self.size.ch as u32,
        }
    }

    fn width(&self) -> u32 {
        self.size.cols as u32 * self.size.cw as u32
    }

    fn doc_h(&self) -> u32 {
        (self.layout.height.ceil() as u32).max(self.area_h())
    }

    fn max_scroll(&self) -> f32 {
        (self.doc_h() - self.area_h()) as f32
    }

    fn base(&self) -> f32 {
        (self.size.ch as f32 * 0.8 * self.zoom.factor()).max(6.0)
    }

    fn name(&self) -> String {
        match &self.source {
            Source::File { path, .. } => path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Source::Stdin => "stdin".into(),
        }
    }

    fn dir(&self) -> PathBuf {
        match &self.source {
            Source::File { path, .. } => path.parent().map(Path::to_path_buf).unwrap_or_default(),
            Source::Stdin => std::env::current_dir().unwrap_or_default(),
        }
    }

    fn flash(&mut self, m: impl Into<String>) {
        self.msg = Some((m.into(), Instant::now()));
        self.dirty = true;
    }

    /// Starts building highlighters for languages the document has just gained.
    fn warm(&mut self) {
        let missing = highlight::missing(&self.doc);
        if !missing.is_empty() {
            self.warming = highlight::warm(missing);
            self.await_warming();
        }
    }

    fn await_warming(&mut self) {
        let ready = |w: &mut UnixStream| highlight::wait(w, WARM_WAIT);
        self.warming.take_if(ready);
    }

    fn first_layout(&mut self, start: Start) {
        if start == Start::Top && self.doc.blocks.len() > GLIMPSE * 2 {
            let rest = self.doc.blocks.split_off(GLIMPSE);
            self.scroll = 0.0;
            self.partial = true;
            self.relayout();
            if self.layout.height >= self.area_h() as f32 {
                self.outline.relaid(self.name(), &[]);
                self.frame();
            }
            self.partial = false;
            self.doc.blocks.extend(rest);
        }
        self.relayout();
    }

    fn refresh(&mut self) {
        let (reveal, height) = (self.reveal.take(), self.layout.height);
        let held = self.held_until;
        self.relayout();
        self.held_until = self.held_until.map(|new| held.unwrap_or(new));
        self.reveal = reveal.filter(|_| self.layout.height == height);
    }

    fn lay_out(&mut self) {
        let old = std::mem::take(&mut self.layout);
        self.fonts.recycle(old);
        let dir = self.dir();
        self.layout = layout::layout(
            &self.doc,
            &mut self.fonts,
            &mut self.images,
            &dir,
            self.theme,
            self.laid.width,
            self.laid.base,
        );
    }

    /// Watches the document's directory and the control file's.
    fn rewatch(&mut self) {
        let doc = match &self.source {
            Source::File { path, .. } => path.parent().map(Path::to_path_buf),
            Source::Stdin => None,
        };
        let ctl = self
            .followed
            .as_ref()
            .and_then(|f| f.control.target.parent().map(Path::to_path_buf));
        let dirs: Vec<&Path> = doc.iter().chain(&ctl).map(PathBuf::as_path).collect();
        self.watch.set(&dirs);
    }

    fn relayout(&mut self) {
        let anchor = self.layout.anchor(self.scroll);
        self.tiles.relaid();
        self.reveal = None;
        let (base, width) = (self.base(), self.width());
        let grown = base / self.laid.base;
        self.laid = Laid { width, base };
        self.lay_out();
        if self.images.rasters.wait_for_new(WARM_WAIT) {
            self.lay_out();
        }
        self.fonts.trim();
        self.layout
            .set_marks(&self.changes, self.theme.link, self.theme.alerts.caution);
        self.strips = cut(&self.layout.cuts, self.doc_h());
        self.refit_scrollers(grown);
        self.outline.relaid(self.name(), &self.layout.headings);
        self.scroll = anchor
            .and_then(|a| self.layout.resolve(a))
            .unwrap_or(self.scroll)
            .clamp(0.0, self.max_scroll())
            .round();
        let drafted = self.visible().any(|i| self.drafted(i));
        self.held_until = drafted.then(|| Instant::now() + HOLD);
        self.resume_soon();
        self.dirty = true;
    }

    fn drafted(&self, i: usize) -> bool {
        let Strip { top, h, .. } = self.strips[i];
        self.layout.drafted(top, h)
    }

    fn held(&self) -> bool {
        self.held_until.is_some_and(|t| Instant::now() < t)
    }

    fn paint(&mut self) {
        if self.dirty && !self.held() {
            self.frame();
            self.dirty = false;
        }
    }

    fn resize(&mut self, size: Size) {
        let doc_h = self.doc_h();
        self.size = size;
        if self.doc_h() != doc_h {
            self.strips = cut(&self.layout.cuts, self.doc_h());
        }
        self.scroll = self.scroll.min(self.max_scroll());
        self.dirty = true;
        self.resume_soon();
        let settles = Instant::now() + SETTLE;
        self.relayout_at = Some(settles);
        if self.held() {
            self.held_until = Some(settles + HOLD);
        }
    }

    /// After a resize: a page with a transparent background whose column
    /// geometry is unchanged keeps its tiles, merely shifted; else relayout.
    fn resized(&mut self) {
        let (base, width) = (self.base(), self.width());
        if self.theme.bg.is_none() && base == self.laid.base {
            let other = layout::geometry(&mut self.fonts, self.theme, width, base);
            if self.layout.same_geometry(other) {
                self.set_scroll(self.scroll);
                return;
            }
        }
        self.relayout();
    }

    fn set_scroll(&mut self, s: f32) {
        let s = s.clamp(0.0, self.max_scroll()).round();
        if s != self.scroll {
            self.scrolled_down = s > self.scroll;
            self.scroll = s;
            self.dirty = true;
            self.resume_soon();
        }
    }

    fn resume_soon(&mut self) {
        self.resume_at = Some(Instant::now() + RESUME_WAIT);
    }

    fn announce(&mut self) {
        let name = self.name();
        rex::title(&mut self.out, &name);
        rex::status(&mut self.out, Status::Idle, &name);
        self.report_resume();
    }

    fn report_done(&mut self, what: &str) {
        if let Focus::Away { reported } = &mut self.focus {
            *reported = true;
            let msg = format!("{what} {}", self.name());
            rex::status(&mut self.out, Status::Done, &msg);
        }
    }

    fn report_resume(&mut self) {
        let (Some(r), Source::File { path, .. }) = (&self.resume, &self.source) else {
            return;
        };
        let frac = if self.max_scroll() > 0.0 {
            self.scroll / self.max_scroll()
        } else {
            0.0
        };
        let mut argv = vec![
            rex::APP.to_string(),
            path.display().to_string(),
            "--at".into(),
            format!("{frac:.4}"),
        ];
        if let Some(f) = &self.followed {
            argv.extend(["--follow".into(), f.control.target.display().to_string()]);
        }
        let cwd = std::env::current_dir().ok();
        r.set(&mut self.out, &argv, cwd.as_deref());
    }

    /// Places the visible part of each wide code block's image at its offset.
    fn place_scrollers(&mut self, dx: i32, shown: &mut HashMap<ImageId, u32>) {
        let (top, area) = (self.scroll as u32, self.area_h());
        let cell = self.cell();
        let width = self.width() as i32;
        let mut place = |out: &mut Vec<u8>, id: ImageId, x: u32, y: u32, src: [u32; 4]| {
            let part = next_part(shown, id);
            let layer = Layer::Code;
            let placement = Placement {
                id,
                part,
                x,
                y,
                src,
                layer,
            };
            kitty::place(out, cell, &placement);
        };
        for (i, slot) in self.slots().into_iter().enumerate() {
            let s = &self.layout.scrollers[i];
            let (key, sy, sh, cw) = (s.key, s.y as u32, s.h as u32, s.content_w as i32);
            let vis_top = top.max(sy);
            let vis_bot = (top + area).min(sy + sh);
            let off = self.sideways.get(&slot).copied().unwrap_or(0.0);
            let (by, bh, tw) = (s.bar_y as u32, s.bar as u32, s.thumb_w() as u32);
            let tx = s.x as i32 + dx + s.thumb_x(off) as i32;
            let (b_top, b_bot) = (top.max(by), (top + area).min(by + bh));
            let thumb = piece(key, Piece::Thumb { w: tw });
            let (t_lo, t_hi) = (tx.max(0), (tx + tw as i32).min(width));
            if b_bot > b_top && t_hi > t_lo && !self.tiles.refused(thumb) {
                let id = self.ensure_thumb(i, thumb);
                let (sx, w) = ((t_lo - tx) as u32, (t_hi - t_lo) as u32);
                let src = [sx, b_top - by, w, b_bot - b_top];
                place(&mut self.out, id, t_lo as u32, b_top - top, src);
            }
            let s = &self.layout.scrollers[i];
            let mut x0 = s.x as i32 + dx;
            let mut sx = off as i32;
            let mut w = s.w as i32;
            if x0 < 0 {
                sx -= x0;
                w += x0;
                x0 = 0;
            }
            let w = w.min(width - x0).min(cw - sx);
            if vis_bot <= vis_top || w <= 0 {
                continue;
            }
            let (x0, sx, w) = (x0 as u32, sx as u32, w as u32);
            for row in (vis_top - sy) / TILE..=(vis_bot - 1 - sy) / TILE {
                let c_top = sy + row * TILE;
                let (y0, y1) = (vis_top.max(c_top), vis_bot.min(c_top + TILE));
                for col in sx / CODE_W..=(sx + w - 1) / CODE_W {
                    let text = piece(key, Piece::Text { row, col });
                    if self.tiles.refused(text) {
                        continue;
                    }
                    let id = self.ensure_scroller(i, row, col, text);
                    let c_left = col * CODE_W;
                    let (x_lo, x_hi) = (sx.max(c_left), (sx + w).min(c_left + CODE_W));
                    let src = [x_lo - c_left, y0 - c_top, x_hi - x_lo, y1 - y0];
                    let px = x0 + (x_lo - sx);
                    place(&mut self.out, id, px, y0 - top, src);
                }
            }
        }
    }

    fn send(&mut self, key: u64, canvas: &Canvas, encoding: Encoding) -> ImageId {
        let (w, h) = (canvas.w as u32, canvas.h as u32);
        let id = self.ids.alloc();
        kitty::transmit(&mut self.out, id, (w, h), &canvas.data, encoding);
        self.tiles.insert(key, id, w as u64 * h as u64);
        id
    }

    fn ensure_scroller(&mut self, i: usize, row: u32, col: u32, key: u64) -> ImageId {
        if let Some(id) = self.tiles.get(key) {
            return id;
        }
        let s = &self.layout.scrollers[i];
        let (top, left) = (row * TILE, col * CODE_W);
        let w = CODE_W.min(s.content_w as u32 - left);
        let h = TILE.min(s.h as u32 - top);
        let mut canvas = Canvas::new(w, h, top as i32, None);
        self.layout
            .draw_scroller(i, &mut self.fonts, &mut canvas, left);
        self.send(key, &canvas, Encoding::Zlib)
    }

    fn ensure_thumb(&mut self, i: usize, key: u64) -> ImageId {
        if let Some(id) = self.tiles.get(key) {
            return id;
        }
        let s = &self.layout.scrollers[i];
        let mut canvas = Canvas::new(s.thumb_w() as u32, s.bar as u32, 0, None);
        s.draw_thumb(&mut canvas, 0.0, 0.0);
        self.send(key, &canvas, Encoding::Zlib)
    }

    fn slots(&self) -> Vec<(u64, usize)> {
        let mut seen: HashMap<u64, usize> = HashMap::new();
        let nth = |s: &layout::Scroller| {
            let n = seen.entry(s.text).or_insert(0);
            *n += 1;
            (s.text, *n - 1)
        };
        self.layout.scrollers.iter().map(nth).collect()
    }

    fn refit_scrollers(&mut self, grown: f32) {
        let mut old = std::mem::take(&mut self.sideways);
        for (slot, s) in self.slots().into_iter().zip(&self.layout.scrollers) {
            if let Some(off) = old.remove(&slot) {
                self.sideways.insert(slot, s.clamp(off * grown));
            }
        }
    }

    /// Moves wide code block `i` sideways by `by` pixels.
    fn scroll_code(&mut self, i: usize, by: f32) {
        let s = &self.layout.scrollers[i];
        let off = self.sideways.entry(self.slots()[i]).or_insert(0.0);
        let new = s.clamp(*off + by);
        if new != *off {
            *off = new;
            self.dirty = true;
        }
    }

    /// The wide code block under cell (x, y), else the first one in view.
    fn scroller_near(&self, at: Option<(u16, u16)>) -> Option<usize> {
        if let Some((x, y)) = at {
            let (px, py) = self.pane_px(x, y);
            return self
                .layout
                .scroller_at(px - self.shift() as f32, py + self.scroll);
        }
        let (top, bot) = (self.scroll, self.scroll + self.area_h() as f32);
        self.layout
            .scrollers
            .iter()
            .position(|s| s.y + s.h > top && s.y < bot)
    }

    fn key(&mut self, i: usize) -> u64 {
        let strip = &self.strips[i];
        let (w, bg) = (self.laid.width, self.theme.bg);
        let key = (strip.key).unwrap_or_else(|| self.layout.key(strip.top, strip.h, w, bg));
        self.strips[i].key = Some(key);
        key
    }

    fn upload(&mut self, i: usize) -> ImageId {
        let key = self.key(i);
        let Strip { top, h, .. } = self.strips[i];
        let mut canvas = Canvas::new(self.laid.width, h, top as i32, self.theme.bg);
        self.layout.draw(&mut self.fonts, &mut canvas);
        let encoding = if self.layout.pictured(top, h) {
            Encoding::Png
        } else {
            Encoding::Zlib
        };
        self.send(key, &canvas, encoding)
    }

    /// How far the current layout must move right to sit centred in the pane.
    fn shift(&self) -> i32 {
        let (col, left) = (self.layout.column, self.layout.left);
        ((self.width() as f32 - col) / 2.0).max(0.0).round() as i32 - left as i32
    }

    fn span(&self, top: u32, bottom: u32) -> Range<usize> {
        let first = self.strips.partition_point(|s| s.top + s.h <= top);
        first..self.strips.partition_point(|s| s.top < bottom)
    }

    fn visible(&self) -> Range<usize> {
        let top = self.scroll as u32;
        self.span(top, top + self.area_h())
    }

    fn frame(&mut self) {
        self.out.extend_from_slice(b"\x1b[?2026h");
        let started = Instant::now();
        let (top, area) = (self.scroll as u32, self.area_h());
        let cell = self.cell();
        // Tiles from a narrower or wider pane are shifted so the column stays put.
        let dx = self.shift();
        let (px, sx) = (dx.max(0) as u32, (-dx).max(0) as u32);
        let sw = self.laid.width.saturating_sub(sx).min(self.width() - px);
        let visible: Vec<(usize, u64)> = (self.visible()).map(|i| (i, self.key(i))).collect();
        let mut shown: HashMap<ImageId, u32> = HashMap::new();
        for (i, key) in visible {
            let id = match self.tiles.get(key) {
                Some(id) => id,
                None if self.tiles.refused(key) => continue,
                None => self.upload(i),
            };
            let Strip {
                top: tile_top, h, ..
            } = self.strips[i];
            let vis_top = top.max(tile_top);
            let vis_bot = (top + area).min(tile_top + h);
            if vis_bot <= vis_top || sw == 0 {
                continue;
            }
            // While text types in, a tile shows as bands, each cut at the reveal.
            let segments = match &self.reveal {
                Some(r) => r.segments(vis_top, vis_bot, started),
                None => vec![Segment {
                    top: vis_top,
                    bottom: vis_bot,
                    cut: None,
                }],
            };
            for s in segments {
                let w = match s.cut {
                    Some(cut) => ((cut - sx as f32).max(0.0) as u32).min(sw),
                    None => sw,
                };
                if w == 0 || s.bottom <= s.top {
                    continue;
                }
                let placement = Placement {
                    id,
                    part: next_part(&mut shown, id),
                    x: px,
                    y: s.top - top,
                    src: [sx, s.top - tile_top, w, s.bottom - s.top],
                    layer: Layer::Page,
                };
                kitty::place(&mut self.out, cell, &placement);
            }
        }
        self.place_scrollers(dx, &mut shown);
        self.tiles.show(&mut self.out, shown);
        let geom = outline::Geom {
            width: self.width(),
            area_h: area,
            cell,
            base: self.base(),
            column_right: self.layout.left + self.layout.column + dx as f32,
        };
        let current = self.current_heading();
        self.outline.draw(
            &mut self.out,
            &mut self.ids,
            &mut self.fonts,
            &self.theme,
            &self.layout.headings,
            current,
            geom,
        );
        self.status_line();
        self.out.extend_from_slice(b"\x1b[?2026l");
        self.flush();
        if let Some(reveal) = &mut self.reveal {
            reveal.begin(Instant::now());
        }
    }

    fn status_line(&mut self) {
        let cols = self.size.cols as usize;
        let pct = if self.max_scroll() > 0.0 {
            (100.0 * self.scroll / self.max_scroll()).round() as u32
        } else {
            100
        };
        let msg = match &self.msg {
            Some((m, at)) if at.elapsed() < FLASH => m.clone(),
            _ => String::new(),
        };
        let left = format!(" {}", self.name());
        let n = self.changes.changed.len() + self.changes.deleted.len();
        let changed = match n {
            0 => String::new(),
            1 => "  1 change".into(),
            n => format!("  {n} changes"),
        };
        let right = if self.partial {
            String::new()
        } else {
            format!("{msg}{changed}  {pct:>3}% ")
        };
        let pad = cols.saturating_sub(left.chars().count() + right.chars().count());
        let line: String = format!("{left}{}{right}", " ".repeat(pad))
            .chars()
            .take(cols)
            .collect();
        // Never ED (2J) once images exist: in Rex it deletes the image data too.
        let rows = self.size.rows;
        if let Some(old) = self.status_row.replace(rows).filter(|old| *old != rows) {
            let _ = write!(self.out, "\x1b[{old};1H\x1b[2K");
        }
        let _ = write!(self.out, "\x1b[{rows};1H\x1b[0;2m{line}\x1b[0m");
    }

    /// Uploads one tile near the viewport, or evicts far ones. Returns true if it did work.
    fn prefetch(&mut self, idle: bool) -> bool {
        let (top, area) = (self.scroll as u32, self.area_h());
        let since = self.tiles.now();
        let visible = self.visible();
        let (mut above, mut below) = (None, None);
        for i in self.span(top.saturating_sub(area * 2), top + area * 3) {
            let key = self.key(i);
            if self.tiles.get(key).is_some() || self.tiles.refused(key) || self.drafted(i) {
                continue;
            }
            if i < visible.start {
                above = Some(i);
            } else if i >= visible.end && below.is_none() {
                below = Some(i);
            }
        }
        let next = if self.scrolled_down {
            below.or(above)
        } else {
            above.or(below)
        };
        let fetched = next.filter(|_| idle);
        if let Some(i) = fetched {
            self.upload(i);
        }
        let budget = KEPT_VIEWS * self.width() as u64 * area as u64;
        let trimmed = self.tiles.trim(&mut self.out, budget, since);
        self.flush();
        trimmed || fetched.is_some()
    }

    fn flush(&mut self) {
        if !self.out.is_empty() {
            let _ = self.tty.file.write_all(&self.out);
            let _ = self.tty.file.flush();
            self.out.clear();
        }
    }

    fn load(&mut self, path: &Path, start: Start) -> io::Result<()> {
        let (source, src) = read_source(Some(path))?;
        self.source = source;
        self.changing = None;
        if let Some(f) = &mut self.followed {
            f.wanted = None;
        }
        self.src = src;
        self.doc = doc::parse(&self.src);
        self.warm();
        self.baseline = diff::sources(&self.src, &self.doc);
        self.changes = Changes::default();
        self.first_layout(start);
        self.held_until = None;
        self.scroll = 0.0;
        self.rewatch();
        self.announce();
        Ok(())
    }

    /// Re-reads the file; if the change is off screen, scrolls to it.
    fn reload(&mut self) {
        let Source::File { path, .. } = &self.source else {
            return;
        };
        let path = path.clone();
        let now = Stamp::of(&path);
        let read = std::fs::read_to_string(&path);
        let settled = match &read {
            Ok(_) => true,
            Err(e) => e.kind() == io::ErrorKind::InvalidData,
        };
        if let Source::File { stamp, .. } = &mut self.source
            && settled
        {
            *stamp = now;
        }
        let Ok(src) = read else {
            return;
        };
        if src == self.src {
            return;
        }
        let diff = self
            .src
            .bytes()
            .zip(src.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let before = diff::sources(&self.src, &self.doc);
        let old_rows = self.layout.text_rows(None);
        self.src = src;
        self.doc = doc::parse(&self.src);
        self.warm();
        let after = diff::sources(&self.src, &self.doc);
        self.changes = diff::changes(&self.baseline, &after);
        self.relayout();
        if self.animate {
            let fresh = diff::changes(&before, &after).changed;
            let new = self.layout.text_rows(Some(&fresh));
            self.reveal = Reveal::new(&old_rows, &new, self.base() * 0.5);
        }
        let block = self
            .doc
            .blocks
            .iter()
            .rposition(|(start, _)| *start <= diff)
            .unwrap_or(0);
        if let Some(y) = self.layout.tops.get(block).copied() {
            let area = self.area_h() as f32;
            let seen = self.scroll..=self.scroll + area * 0.85;
            if !seen.contains(&y) {
                let y =
                    first_change(&old_rows, &self.layout.text_rows(None)).map_or(y, |at| at.max(y));
                if !seen.contains(&y) {
                    self.set_scroll(y - area * 0.2);
                }
            }
        }
        self.flash("updated");
        self.report_done("Updated");
    }

    fn changed(&mut self, finished: &[OsString], now: Instant) -> bool {
        let Source::File { path, stamp: shown } = &self.source else {
            return false;
        };
        let stamp = match Stamp::of(path) {
            Some(stamp) if Some(stamp) != *shown => stamp,
            _ => {
                self.changing = None;
                return false;
            }
        };
        let changing = self.changing.get_or_insert(Changing {
            stamp,
            since: now,
            first: now,
        });
        if changing.stamp != stamp {
            changing.stamp = stamp;
            changing.since = now;
        }
        let quiet = if stamp.is_empty() { PATIENCE } else { QUIET };
        let done = finished.iter().any(|name| path.file_name() == Some(name))
            || now.saturating_duration_since(changing.since) >= quiet
            || now.saturating_duration_since(changing.first) >= PATIENCE;
        if done {
            self.changing = None;
        }
        done
    }

    fn poll_every(&self) -> Duration {
        if self.changing.is_some() { QUIET } else { POLL }
    }

    fn follow(&mut self) -> bool {
        let Some(f) = &mut self.followed else {
            return false;
        };
        let m = Stamp::of(&f.control.target);
        let asked = m != f.seen;
        if asked {
            f.seen = m;
            let current = match &self.source {
                Source::File { path, .. } => Some(path),
                Source::Stdin => None,
            };
            let target = f.control.read_target();
            f.wanted = target.filter(|t| Some(t) != current).map(|path| Wanted {
                path,
                invalid: None,
            });
        }
        let Some(wanted) = &f.wanted else {
            return false;
        };
        let path = wanted.path.clone();
        let stamp = Stamp::of(&path);
        if stamp.is_some() && stamp == wanted.invalid {
            return false;
        }
        if let Err(e) = self.load(&path, Start::Top) {
            if let Some(wanted) = self.followed.as_mut().and_then(|f| f.wanted.as_mut()) {
                wanted.invalid = stamp.filter(|_| e.kind() == io::ErrorKind::InvalidData);
            }
            if asked {
                self.flash(cannot_open(&path, &e));
            }
            return false;
        }
        self.history.clear();
        self.report_done("Showing");
        true
    }

    fn release(&mut self, block: Option<&str>) -> bool {
        let (Some(f), Some(block)) = (&self.followed, block) else {
            return true;
        };
        let released = f.control.release(block, f.seen);
        if !released {
            self.follow();
        }
        released
    }

    fn back(&mut self) {
        let mut problem = None;
        for i in (0..self.history.len()).rev() {
            let (path, scroll) = self.history[i].clone();
            match self.load(&path, Start::Elsewhere) {
                Ok(()) => {
                    self.history.truncate(i);
                    self.set_scroll(scroll);
                    break;
                }
                Err(e) => {
                    problem.get_or_insert_with(|| cannot_open(&path, &e));
                }
            }
        }
        if let Some(problem) = problem {
            self.flash(problem);
        }
    }

    fn poll_files(&mut self, finished: &[OsString], now: Instant) {
        if self.follow() {
            return;
        }
        if self.changed(finished, now) {
            self.reload();
        }
        if self.images.stale() {
            self.relayout();
        }
    }

    fn follow_link(&mut self, link: usize) {
        let Some(url) = self.doc.links.get(link).cloned() else {
            return;
        };
        if let Some(anchor) = url.strip_prefix('#') {
            let anchor = doc::percent_decoded(anchor);
            match self.layout.anchors.get(&*anchor).copied() {
                Some(y) => self.set_scroll(y - self.base()),
                None => self.flash(format!("no heading #{anchor}")),
            }
            return;
        }
        if url.contains("://") || url.starts_with("mailto:") {
            self.flash(match rex::open_url(&url) {
                Ok(()) => format!("opening {url}"),
                Err(e) => format!("open failed: {e}"),
            });
            return;
        }
        let (file, anchor) = url
            .split_once('#')
            .map_or((url.as_str(), None), |(f, a)| (f, Some(a)));
        let path = doc::local_path(&self.dir(), file);
        if rex::is_markdown(&path) && path.is_file() {
            let back = match &self.source {
                Source::File { path, .. } => Some((path.clone(), self.scroll)),
                Source::Stdin => None,
            };
            let start = match anchor {
                Some(_) => Start::Elsewhere,
                None => Start::Top,
            };
            if let Err(e) = self.load(&path, start) {
                self.flash(cannot_open(&path, &e));
                return;
            }
            self.history.extend(back);
            if let Some(y) = anchor
                .map(doc::percent_decoded)
                .and_then(|a| self.layout.anchors.get(&*a).copied())
            {
                self.set_scroll(y - self.base());
            }
        } else {
            let p = path.display().to_string();
            self.flash(match rex::open_url(&p) {
                Ok(()) => format!("opening {p}"),
                Err(e) => format!("open failed: {e}"),
            });
        }
    }

    /// Outline entry for the section at the top of the view.
    fn current_heading(&self) -> usize {
        let hs = &self.layout.headings;
        self.outline.current(hs, self.scroll + self.base() * 2.0)
    }

    /// Scrolls so outline entry `e` sits just below the top.
    fn jump_heading(&mut self, e: usize) {
        if let Some(i) = self.outline.heading(e) {
            self.set_scroll(self.layout.headings[i].y - self.base());
        }
    }

    /// Scrolls to the next (or previous) heading of any level.
    fn step_heading(&mut self, forward: bool) {
        let off = self.base();
        let s = self.scroll;
        let ys = self.layout.headings.iter().map(|h| h.y - off);
        let y = if forward {
            ys.into_iter().find(|y| *y > s + 1.0)
        } else {
            ys.into_iter().rev().find(|y| *y < s - 1.0)
        };
        if let Some(y) = y {
            self.set_scroll(y);
        }
    }

    /// Scrolls to the next (or previous) changed block.
    fn step_change(&mut self, forward: bool) {
        let mut ys: Vec<f32> = (self.changes.changed.iter())
            .chain(&self.changes.deleted)
            .filter_map(|&i| {
                self.layout
                    .block_top(i)
                    .or(self.layout.block_top(i.saturating_sub(1)))
            })
            .map(|y| y - self.base())
            .collect();
        ys.sort_by(f32::total_cmp);
        let none = ys.is_empty();
        let s = self.scroll;
        let y = if forward {
            ys.into_iter().find(|y| *y > s + 1.0)
        } else {
            ys.into_iter().rev().find(|y| *y < s - 1.0)
        };
        match y {
            Some(y) => self.set_scroll(y),
            None if none => self.flash("no changes"),
            None => self.flash(if forward {
                "last change"
            } else {
                "first change"
            }),
        }
    }

    /// Forgets the change markers: what's shown now becomes the baseline.
    fn clear_changes(&mut self) {
        self.baseline = diff::sources(&self.src, &self.doc);
        if self.changes != Changes::default() {
            self.changes = Changes::default();
            self.layout
                .set_marks(&self.changes, self.theme.link, self.theme.alerts.caution);
            self.strips = cut(&self.layout.cuts, self.doc_h());
        }
    }

    fn copy_code(&mut self, text: String) {
        term::copy(&mut self.out, &text);
        let n = text.lines().count();
        self.flash(if n == 1 {
            "copied 1 line".to_string()
        } else {
            format!("copied {n} lines")
        });
    }

    /// Centre of cell (x, y), 1-based, in pane pixels.
    fn pane_px(&self, x: u16, y: u16) -> (f32, f32) {
        (
            (x.saturating_sub(1) as f32 + 0.5) * self.size.cw as f32,
            (y.saturating_sub(1) as f32 + 0.5) * self.size.ch as f32,
        )
    }

    /// Keys while the outline panel is open from the keyboard. Returns true if handled.
    fn outline_key(&mut self, k: &Event) -> bool {
        let sel = self.outline.sel().unwrap_or_else(|| self.current_heading());
        match k {
            Event::Char('j') | Event::Down | Event::Ctrl('n') => {
                self.outline.open(sel + 1);
            }
            Event::Char('k') | Event::Up | Event::Ctrl('p') => {
                self.outline.open(sel.saturating_sub(1));
            }
            Event::Char('\n') => {
                self.outline.close();
                self.jump_heading(sel);
            }
            Event::Esc | Event::Char('t') | Event::Char('q') => self.outline.close(),
            _ => return false,
        }
        true
    }

    /// Breaks to quit.
    fn handle(&mut self, k: Event) -> ControlFlow<()> {
        let line = (self.base() * 1.55 * 2.0).round();
        let page = self.area_h() as f32 * 0.9;
        let s = self.scroll;
        if self.outline.is_open() && self.outline_key(&k) {
            return ControlFlow::Continue(());
        }
        match k {
            Event::Char('q') | Event::Ctrl('c') => return ControlFlow::Break(()),
            Event::Char('t') => {
                if !self.outline.open(self.current_heading()) {
                    self.flash("no outline");
                }
            }
            Event::Char('w') => {
                let measure = self.config.toggle_width();
                self.retheme();
                self.flash(match measure {
                    Measure::Full => "full width",
                    Measure::Chars(_) => "fixed width",
                });
            }
            Event::Char(']') => self.step_heading(true),
            Event::Char('[') => self.step_heading(false),
            Event::Char('c') => self.step_change(true),
            Event::Char('C') => self.step_change(false),
            Event::Esc => self.clear_changes(),
            Event::Char('y') => {
                let (top, bot) = (self.scroll, self.scroll + self.area_h() as f32);
                let code = self
                    .layout
                    .codes
                    .iter()
                    .find(|c| c.y + c.h > top && c.y < bot)
                    .map(|c| c.text.clone());
                match code {
                    Some(t) => self.copy_code(t),
                    None => self.flash("no code block in view"),
                }
            }
            Event::Move(x, y) => {
                let (px, py) = self.pane_px(x, y);
                self.dirty |= self.outline.pointer(px, py);
            }
            Event::Char('j') | Event::Down | Event::Ctrl('e') | Event::Ctrl('n') => {
                self.set_scroll(s + line)
            }
            Event::Char('k') | Event::Up | Event::Ctrl('y') | Event::Ctrl('p') => {
                self.set_scroll(s - line)
            }
            // Rex sends one wheel event per row of trackpad travel: move one row,
            // so the page tracks the finger.
            Event::WheelDown => self.set_scroll(s + self.size.ch as f32),
            Event::WheelUp => self.set_scroll(s - self.size.ch as f32),
            Event::WheelLeft(..) | Event::WheelRight(..) | Event::Left | Event::Right => {
                let ch = self.size.ch as f32;
                let (at, step) = match k {
                    Event::WheelLeft(x, y) => (Some((x, y)), -ch),
                    Event::WheelRight(x, y) => (Some((x, y)), ch),
                    Event::Left => (None, -ch * 3.0),
                    _ => (None, ch * 3.0),
                };
                if let Some(i) = self.scroller_near(at) {
                    self.scroll_code(i, step);
                }
            }
            Event::Char(' ') | Event::PageDown | Event::Ctrl('f') => self.set_scroll(s + page),
            Event::Char('b') | Event::PageUp | Event::Ctrl('b') => self.set_scroll(s - page),
            Event::Char('d') | Event::Ctrl('d') => self.set_scroll(s + page / 2.0),
            Event::Char('u') | Event::Ctrl('u') => self.set_scroll(s - page / 2.0),
            Event::Char('g') | Event::Home => self.set_scroll(0.0),
            Event::Char('G') | Event::End => self.set_scroll(f32::MAX),
            Event::Char('r') => self.reload(),
            Event::Char('+') | Event::Char('=') => self.rezoom(self.zoom.larger()),
            Event::Char('-') => self.rezoom(self.zoom.smaller()),
            Event::Char('0') => self.rezoom(Zoom::ONE),
            Event::Char('h') | Event::Backspace => self.back(),
            Event::Click(x, y) => {
                let (px, py) = self.pane_px(x, y);
                if let Some(e) = self.outline.row_at(px, py) {
                    self.outline.close();
                    self.outline.pointer(px, py);
                    self.jump_heading(e);
                    return ControlFlow::Continue(());
                }
                if self.outline.contains(px, py) {
                    self.outline.toggle();
                    return ControlFlow::Continue(());
                }
                let (dx, dy) = (px - self.shift() as f32, py + self.scroll);
                if let Some(link) = self.layout.hit(dx, dy) {
                    self.follow_link(link);
                } else if let Some(code) = self.layout.code_at(dx, dy) {
                    let text = code.text.clone();
                    self.copy_code(text);
                }
            }
            Event::FocusIn => {
                let before = std::mem::replace(&mut self.focus, Focus::Here);
                if before == (Focus::Away { reported: true }) {
                    let name = self.name();
                    rex::status(&mut self.out, Status::Idle, &name);
                }
            }
            // Leaving the pane counts as having seen the page: later changes
            // are marked against this version.
            Event::FocusOut => {
                if self.focus == Focus::Here {
                    self.focus = Focus::Away { reported: false };
                }
                self.outline.pointer_left();
                self.baseline = diff::sources(&self.src, &self.doc);
            }
            Event::Foreground(c) => {
                self.term_colors.0 = Some(c);
                self.retheme();
            }
            Event::Background(c) => {
                self.term_colors.1 = Some(c);
                self.ask_colors.clear();
                self.retheme();
            }
            // The terminal dropped a tile (Rex frees image data on ED, for one):
            // forget it so the next frame uploads it again.
            Event::ImageGone(id) if self.outline.lost(id) => {}
            Event::ImageGone(id) => self.tiles.lost(id, Instant::now()),
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn retheme(&mut self) {
        let (fg, bg) = self.term_colors;
        let theme = self.config.theme(fg, bg);
        if theme != self.theme {
            self.theme = theme;
            self.relayout();
        }
    }

    fn rezoom(&mut self, zoom: Zoom) {
        self.zoom = zoom;
        self.relayout_at = Some(Instant::now());
        self.flash(format!("zoom {:.0}%", self.zoom.factor() * 100.0));
    }

    fn settle(&mut self) {
        if self.relayout_at.is_none_or(|t| Instant::now() < t) {
            return;
        }
        self.relayout_at = None;
        let now = Laid {
            width: self.width(),
            base: self.base(),
        };
        if self.laid != now {
            self.resized();
        }
    }

    fn event_loop(&mut self) -> io::Result<()> {
        let mut pending = Vec::new();
        let mut last_poll = Instant::now();
        loop {
            self.paint();
            let idle = self.relayout_at.is_none() && !self.tty.wait(Duration::ZERO);
            let timeout = if self.prefetch(idle) {
                Duration::ZERO
            } else {
                let poll = if self.reveal.is_some() {
                    FRAME
                } else {
                    self.poll_every()
                };
                let held = self.held_until.filter(|_| self.dirty);
                let next = [self.relayout_at, self.ask_colors.last().copied(), held];
                next.into_iter().flatten().fold(poll, |d, t| {
                    d.min(t.saturating_duration_since(Instant::now()))
                })
            };
            let warming = self.warming.as_ref().map(|w| w.as_fd());
            let decoded = self.images.rasters.fd();
            let (input, [watched, warmed, _]) = self
                .tty
                .wait_with(timeout, [self.watch.fd(), warming, decoded]);
            if term::terminated() {
                return Ok(());
            }
            if watched {
                let finished = self.watch.drain();
                self.poll_files(&finished, Instant::now());
            }
            if self.images.rasters.receive() {
                self.refresh();
            }
            if warmed {
                self.warming = None;
                self.refresh();
            }
            if self.ask_colors.last().is_some_and(|t| *t <= Instant::now()) {
                self.ask_colors.pop();
                let _ = self.tty.file.write_all(b"\x1b]11;?\x1b\\\x1b]10;?\x1b\\");
                let _ = self.tty.file.flush();
            }
            if let Some(r) = &self.reveal {
                if r.done(Instant::now()) {
                    self.reveal = None;
                }
                self.dirty = true;
            }
            if input {
                for k in self.tty.read_events(&mut pending)? {
                    let moved = matches!(k, Event::Move(..));
                    if self.handle(k).is_break() {
                        return Ok(());
                    }
                    // Pointer motion redraws only when it changes the outline.
                    self.dirty |= !moved;
                }
            }
            let size = self.tty.size(self.cell_fallback);
            // On a resize the old tiles are re-placed at once, shifted to stay centred;
            // once the size holds still, `resized` relayouts only if the geometry changed.
            if size != self.size {
                self.resize(size);
            }
            self.settle();
            if last_poll.elapsed() >= self.poll_every() {
                last_poll = Instant::now();
                self.poll_files(&[], last_poll);
                if self
                    .msg
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() >= FLASH)
                {
                    self.msg = None;
                    self.dirty = true;
                }
            }
            if self.resume_at.is_some_and(|t| Instant::now() >= t) {
                self.resume_at = None;
                self.report_resume();
            }
        }
    }

    fn shutdown(&mut self) {
        self.tiles.free_all(&mut self.out);
        self.outline.free(&mut self.out);
        rex::status_clear(&mut self.out);
        // A viewer ended by a signal (its pane or the server going away) keeps
        // its resume entry, as it did when the signal killed it outright.
        if let Some(r) = self.resume.as_ref().filter(|_| !term::terminated()) {
            r.clear(&mut self.out);
        }
        self.flush();
        if let (Some(f), Some(block)) = (&self.followed, own_block()) {
            f.control.unregister(&block);
        }
    }
}

fn next_part(shown: &mut HashMap<ImageId, u32>, id: ImageId) -> u32 {
    let part = shown.entry(id).or_insert(0);
    *part += 1;
    *part
}

fn first_change(old: &[TextRow], new: &[TextRow]) -> Option<f32> {
    let same = old
        .iter()
        .zip(new)
        .take_while(|(a, b)| a.text == b.text)
        .count();
    if same == old.len() && same == new.len() {
        return None;
    }
    new.get(same).or(new.last()).map(|row| row.top)
}

fn cannot_open(path: &Path, e: &io::Error) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    format!("can't open {}: {e}", name.to_string_lossy())
}

fn own_block() -> Option<String> {
    std::env::var("REX_BLOCK").ok().filter(|b| !b.is_empty())
}

/// Renders the whole document to a PNG, for checking output without a terminal.
pub fn render_png(file: Option<&Path>, out: &Path, width: u32) -> io::Result<()> {
    let (source, src) = read_source(file)?;
    let dir = match &source {
        Source::File { path, .. } => path.parent().map(Path::to_path_buf).unwrap_or_default(),
        Source::Stdin => std::env::current_dir()?,
    };
    let t0 = Instant::now();
    let config = Config::load();
    let mut fonts = config.fonts();
    let t1 = Instant::now();
    let doc = doc::parse(&src);
    highlight::build(&highlight::missing(&doc));
    for problem in &config.ignored {
        eprintln!("rex-markdown: {problem}");
    }
    let theme = config.theme(None, None);
    let mut images = ImageCache::new();
    let layout = loop {
        let layout = layout::layout(&doc, &mut fonts, &mut images, &dir, theme, width, 28.0);
        if !images.rasters.finish() {
            break layout;
        }
    };
    let t2 = Instant::now();
    let h = layout.height.ceil() as u32;
    let mut canvas = Canvas::new(width, h, 0, theme.bg);
    layout.draw(&mut fonts, &mut canvas);
    layout.draw_scrollers(&mut fonts, &mut canvas);
    let t3 = Instant::now();
    eprintln!(
        "fonts {:?} layout {:?} raster {:?} ({width}x{h})",
        t1 - t0,
        t2 - t1,
        t3 - t2
    );
    image::RgbaImage::from_raw(width, h, canvas.data)
        .ok_or_else(|| io::Error::other("bad canvas"))?
        .save(out)
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::io::Read;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use flate2::read::ZlibDecoder;

    use super::*;

    fn pane(cols: u16, rows: u16) -> Size {
        Size {
            cols,
            rows,
            cw: 10,
            ch: 20,
        }
    }

    fn viewer(read: (Source, String), size: Size) -> Viewer {
        let doc = doc::parse(&read.1);
        highlight::build(&highlight::missing(&doc));
        let config = Config::parse("animate = false");
        let replies = Replies::default();
        let mut v = Viewer::new(Tty::fake(), size, replies, config, read, doc, None);
        v.relayout();
        v
    }

    fn fixed(src: &str, size: Size) -> Viewer {
        let doc = doc::parse(src);
        highlight::build(&highlight::missing(&doc));
        let config = Config::parse("animate = false\nwidth = fixed");
        let read = (Source::Stdin, src.to_string());
        let replies = Replies::default();
        let mut v = Viewer::new(Tty::fake(), size, replies, config, read, doc, None);
        v.relayout();
        v
    }

    fn sent(v: &mut Viewer) -> String {
        String::from_utf8_lossy(&v.tty.take_output()).into_owned()
    }

    #[derive(Debug, PartialEq)]
    struct Transmit {
        id: u32,
        w: u32,
        h: u32,
    }

    #[derive(Debug, PartialEq)]
    struct Placed {
        id: u32,
        p: u32,
        py: u32,
        row: u32,
        col: u32,
        px: u32,
        src: [u32; 4],
        z: i32,
    }

    fn fields(command: &str) -> HashMap<&str, i64> {
        let keys = command.split(';').next().unwrap();
        keys.split(',')
            .filter_map(|kv| kv.split_once('='))
            .filter_map(|(k, v)| Some((k, v.parse().ok()?)))
            .collect()
    }

    fn transmits(sent: &str) -> Vec<Transmit> {
        sent.split("\x1b_G")
            .skip(1)
            .filter(|c| c.starts_with("a=t,"))
            .map(fields)
            .map(|f| Transmit {
                id: f["i"] as u32,
                w: f["s"] as u32,
                h: f["v"] as u32,
            })
            .collect()
    }

    fn placements(sent: &str) -> Vec<Placed> {
        let mut out = Vec::new();
        let mut parts = sent.split("\x1b_G");
        let mut before = parts.next().unwrap();
        for part in parts {
            if part.starts_with("a=p,") && part.contains(",x=") {
                let cursor = before.rsplit("\x1b[").next().unwrap();
                let (row, col) = cursor.trim_end_matches('H').split_once(';').unwrap();
                let f = fields(part.split("\x1b\\").next().unwrap());
                out.push(Placed {
                    id: f["i"] as u32,
                    p: f["p"] as u32,
                    py: (row.parse::<u32>().unwrap() - 1) * 20 + f["Y"] as u32,
                    row: row.parse().unwrap(),
                    col: col.parse().unwrap(),
                    px: (col.parse::<u32>().unwrap() - 1) * 10 + f["X"] as u32,
                    src: ["x", "y", "w", "h"].map(|k| f[k] as u32),
                    z: f["z"] as i32,
                });
            }
            before = part;
        }
        out
    }

    fn paragraphs(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("Paragraph {i}.")).collect()
    }

    fn sizes(sent: &str) -> Vec<(u32, u32)> {
        transmits(sent).iter().map(|t| (t.w, t.h)).collect()
    }

    fn uploads(sent: &str, w: u32) -> Vec<Transmit> {
        let mut strips = transmits(sent);
        strips.retain(|t| t.w == w);
        strips
    }

    fn frees(sent: &str) -> Vec<u32> {
        sent.split("\x1b_G")
            .filter(|c| c.starts_with("a=d,") && c.contains("d=I,"))
            .map(|c| fields(c.split("\x1b\\").next().unwrap())["i"] as u32)
            .collect()
    }

    fn tiles(sent: &str) -> Vec<Placed> {
        let mut tiles = placements(sent);
        tiles.retain(|p| p.z == 0);
        tiles
    }

    fn drawn(v: &mut Viewer) -> Vec<(u64, Vec<u8>)> {
        (0..v.strips.len())
            .map(|i| {
                let key = v.key(i);
                let Strip { top, h, .. } = v.strips[i];
                let mut canvas = Canvas::new(v.laid.width, h, top as i32, v.theme.bg);
                v.layout.draw(&mut v.fonts, &mut canvas);
                (key, canvas.data)
            })
            .collect()
    }

    const MIXED: &str = "# Title\n\nA paragraph with `code`, a [link](x.md) and *emphasis* \
that runs long enough to wrap onto a second line in a narrow pane.\n\n\
- one\n- two\n  - nested\n\n> A quote.\n\n```rust\nfn main() { let x = 1; }\n```\n\n\
| a | b |\n|---|--:|\n| 1 | 2 |\n\n---\n\n## Section\n\n1. first\n2. second\n\n";

    fn mixed() -> String {
        let more: String = (0..40)
            .map(|i| format!("Paragraph {i} of the rest.\n\n"))
            .collect();
        let tall: String = (0..60).map(|i| format!("line {i}\n")).collect();
        format!("{MIXED}{more}```\n{tall}```\n")
    }

    const HOLE: [u8; 4] = [0xAB, 0xCD, 0xEF, 0x01];

    #[derive(Default)]
    struct Screen {
        images: HashMap<u32, (u32, u32, Vec<u8>)>,
        placed: HashMap<(u32, u32), Placed>,
    }

    impl Screen {
        fn apply(&mut self, sent: &str) {
            for p in placements(sent) {
                self.placed.remove(&(p.id, p.p));
            }
            let mut loading: Option<(u32, u32, u32, String)> = None;
            let mut png = false;
            let mut moves = placements(sent).into_iter();
            for part in sent.split("\x1b_G").skip(1) {
                let command = part.split("\x1b\\").next().unwrap();
                let (keys, payload) = command.split_once(';').unwrap_or((command, ""));
                let f = fields(command);
                if keys.starts_with("a=t,") {
                    png = keys.contains("f=100");
                    loading = Some((f["i"] as u32, f["s"] as u32, f["v"] as u32, String::new()));
                }
                if keys.starts_with("a=t,") || keys.starts_with("m=") {
                    loading.as_mut().unwrap().3.push_str(payload);
                    if f["m"] == 0 {
                        let (id, w, h, packed) = loading.take().unwrap();
                        let mut rgba = Vec::new();
                        let packed = STANDARD.decode(packed).unwrap();
                        if png {
                            rgba = image::load_from_memory(&packed)
                                .unwrap()
                                .into_rgba8()
                                .into_raw();
                        } else {
                            ZlibDecoder::new(&packed[..])
                                .read_to_end(&mut rgba)
                                .unwrap();
                        }
                        assert_eq!(rgba.len() as u32, w * h * 4);
                        self.images.insert(id, (w, h, rgba));
                        self.placed.retain(|(i, _), _| *i != id);
                    }
                } else if keys.starts_with("a=p,") && keys.contains(",x=") {
                    let p = moves.next().unwrap();
                    self.placed.insert((p.id, p.p), p);
                } else if keys.starts_with("a=d,") {
                    let id = f["i"] as u32;
                    if keys.contains("d=I") {
                        assert!(self.images.remove(&id).is_some());
                    }
                    let part = f.get("p").map(|p| *p as u32);
                    self.placed
                        .retain(|(i, p), _| *i != id || part.is_some_and(|part| part != *p));
                }
            }
        }

        fn layer(&self, z: i32, w: u32, h: u32) -> Vec<u8> {
            let mut out = HOLE.repeat((w * h) as usize);
            let blank = HOLE.repeat(w as usize);
            for p in self.placed.values().filter(|p| p.z == z) {
                let (iw, ih, rgba) = &self.images[&p.id];
                let [sx, sy, sw, sh] = p.src;
                assert!(sx + sw <= *iw && sy + sh <= *ih, "{p:?} of {iw}x{ih}");
                assert!(p.px + sw <= w && p.py + sh <= h, "{p:?} on {w}x{h}");
                for row in 0..sh {
                    let from = (((sy + row) * iw + sx) * 4) as usize;
                    let to = (((p.py + row) * w + p.px) * 4) as usize;
                    let n = (sw * 4) as usize;
                    assert!(out[to..to + n] == blank[..n], "{p:?} overlaps another");
                    out[to..to + n].copy_from_slice(&rgba[from..from + n]);
                }
            }
            out
        }
    }

    fn direct(v: &mut Viewer) -> Vec<u8> {
        let (w, h, dx) = (v.width(), v.area_h(), v.shift());
        let mut canvas = Canvas::new(v.laid.width, h, v.scroll as i32, v.theme.bg);
        v.layout.draw(&mut v.fonts, &mut canvas);
        let mut out = HOLE.repeat((w * h) as usize);
        stamp(&mut out, (w as i32, h as i32), &canvas, dx, 0);
        out
    }

    fn stamp(out: &mut [u8], (w, h): (i32, i32), canvas: &Canvas, x: i32, y: i32) {
        let (first, end) = ((-x).max(0), canvas.w.min(w - x));
        for row in (-y).max(0)..canvas.h.min(h - y) {
            if end > first {
                let from = ((row * canvas.w + first) * 4) as usize;
                let to = (((y + row) * w + x + first) * 4) as usize;
                let n = ((end - first) * 4) as usize;
                out[to..to + n].copy_from_slice(&canvas.data[from..from + n]);
            }
        }
    }

    fn direct_code(v: &mut Viewer) -> Vec<u8> {
        let (w, h, dx, top) = (v.width(), v.area_h(), v.shift(), v.scroll as i32);
        let mut out = HOLE.repeat((w * h) as usize);
        for i in 0..v.layout.scrollers.len() {
            let s = &v.layout.scrollers[i];
            let off = v.sideways.get(&v.slots()[i]).copied().unwrap_or(0.0);
            let (x, y, bar_y) = (s.x as i32 + dx, s.y as i32 - top, s.bar_y as i32 - top);
            let window = (s.w as u32).min(s.content_w as u32 - off as u32);
            let mut thumb = Canvas::new(s.thumb_w() as u32, s.bar as u32, 0, None);
            s.draw_thumb(&mut thumb, 0.0, 0.0);
            let thumb_x = x + s.thumb_x(off) as i32;
            let mut text = Canvas::new(window, s.h as u32, 0, None);
            v.layout
                .draw_scroller(i, &mut v.fonts, &mut text, off as u32);
            stamp(&mut out, (w as i32, h as i32), &text, x, y);
            stamp(&mut out, (w as i32, h as i32), &thumb, thumb_x, bar_y);
        }
        out
    }

    fn shows_the_page(v: &mut Viewer, screen: &mut Screen, step: &str) -> String {
        v.frame();
        let sent = sent(v);
        screen.apply(&sent);
        let (w, h) = (v.width(), v.area_h());
        for (z, want) in [(0, direct(v)), (1, direct_code(v))] {
            let got = screen.layer(z, w, h);
            if got != want {
                let at = got.chunks(4).zip(want.chunks(4)).position(|(a, b)| a != b);
                let at = at.map(|i| (i as u32 % w, i as u32 / w));
                panic!("{step}: layer {z} differs at {at:?}");
            }
        }
        sent
    }

    fn arrive(v: &mut Viewer) {
        if v.images.rasters.finish() {
            v.refresh();
        }
    }

    fn settled(v: &mut Viewer) {
        v.relayout_at = Some(Instant::now());
        v.settle();
    }

    #[test]
    fn a_short_page_is_redrawn_to_the_height_of_a_taller_pane() {
        let mut v = viewer((Source::Stdin, "Short.".into()), pane(100, 30));
        let screen = &mut Screen::default();
        let first = shows_the_page(&mut v, screen, "first frame");
        assert_eq!(sizes(&first), [(1000, 512), (1000, 68)]);
        v.resize(pane(100, 40));
        let taller = shows_the_page(&mut v, screen, "taller");
        assert_eq!(sizes(&taller), [(1000, 268)]);
        v.resize(pane(100, 12));
        let shorter = shows_the_page(&mut v, screen, "shorter");
        assert_eq!(sizes(&shorter), [(1000, 220)]);
    }

    #[test]
    fn a_very_wide_code_block_is_drawn_in_pieces() {
        let src = format!("```\n{}\n```\n", "x".repeat(6000));
        let mut v = viewer((Source::Stdin, src), pane(100, 30));
        let s = &v.layout.scrollers[0];
        let (window, content, height) = (s.w as u32, s.content_w as u32, s.h as u32);
        assert!(content > 10 * CODE_W, "{content}");
        v.frame();
        let first = sent(&mut v);
        assert!(
            sizes(&first).contains(&(CODE_W, height)),
            "{:?}",
            sizes(&first)
        );
        v.scroll_code(0, (CODE_W - 100) as f32);
        v.frame();
        let moved = sent(&mut v);
        assert_eq!(sizes(&moved), [(CODE_W, height)]);
        let text: Vec<Placed> = placements(&moved)
            .into_iter()
            .filter(|p| p.z == 1 && p.src[3] == height)
            .collect();
        let srcs: Vec<[u32; 4]> = text.iter().map(|p| p.src).collect();
        assert_eq!(
            srcs,
            [[CODE_W - 100, 0, 100, height], [0, 0, window - 100, height]]
        );
        assert_eq!(text[1].px, text[0].px + 100);
        assert_ne!(text[0].id, text[1].id);
    }

    #[test]
    fn two_wide_code_blocks_with_the_same_text_are_both_shown() {
        let code = format!("```\n{}\n```\n", "x".repeat(300));
        let src = format!("{code}\nBetween.\n\n{code}");
        let mut v = viewer((Source::Stdin, src), pane(100, 30));
        let height = v.layout.scrollers[0].h as u32;
        assert_eq!(v.layout.scrollers[0].key, v.layout.scrollers[1].key);
        v.frame();
        let first = sent(&mut v);
        let text: Vec<Placed> = placements(&first)
            .into_iter()
            .filter(|p| p.z == 1 && p.src[3] == height)
            .collect();
        let ids: Vec<(u32, u32)> = text.iter().map(|p| (p.id, p.p)).collect();
        assert_eq!(ids, [(text[0].id, 1), (text[0].id, 2)]);
        assert!(text[1].py > text[0].py + height);
        v.scroll_code(1, 50.0);
        v.frame();
        let moved: Vec<u32> = placements(&sent(&mut v))
            .iter()
            .filter(|p| p.z == 1 && p.src[3] == height)
            .map(|p| p.src[0])
            .collect();
        assert_eq!(moved, [0, 50]);
    }

    #[test]
    fn a_code_image_the_terminal_keeps_refusing_is_given_up_on() {
        let src = format!("```\n{}\n```\n", "x".repeat(300));
        let mut v = viewer((Source::Stdin, src), pane(100, 30));
        let s = &v.layout.scrollers[0];
        let size = (CODE_W.min(s.content_w as u32), s.h as u32);
        v.frame();
        for round in 0..4 {
            let text: Vec<Transmit> = (transmits(&sent(&mut v)).into_iter())
                .filter(|t| (t.w, t.h) == size)
                .collect();
            assert_eq!(text.len(), usize::from(round < 3), "round {round}");
            if let Some(lost) = text.first() {
                assert!(
                    v.handle(Event::ImageGone(ImageId::new(lost.id).unwrap()))
                        .is_continue()
                );
            }
            v.frame();
        }
    }

    #[test]
    fn an_image_the_terminal_keeps_refusing_is_given_up_on() {
        let mut v = viewer((Source::Stdin, paragraphs(80).join("\n\n")), pane(100, 80));
        v.frame();
        let mut lost = transmits(&sent(&mut v))[0].id;
        for _ in 0..2 {
            assert!(
                v.handle(Event::ImageGone(ImageId::new(lost).unwrap()))
                    .is_continue()
            );
            v.frame();
            let again = transmits(&sent(&mut v));
            assert_eq!(again.len(), 1);
            lost = again[0].id;
        }
        assert!(
            v.handle(Event::ImageGone(ImageId::new(lost).unwrap()))
                .is_continue()
        );
        v.frame();
        let after = sent(&mut v);
        assert_eq!(transmits(&after), []);
        assert_eq!(tiles(&after).len(), v.visible().len() - 1);
    }

    #[test]
    fn prefetch_waits_for_idle_and_fetches_the_way_the_page_is_moving() {
        let mut v = viewer((Source::Stdin, paragraphs(400).join("\n\n")), pane(100, 30));
        v.set_scroll(6000.0);
        v.frame();
        let seen = v.visible();
        sent(&mut v);
        assert!(!v.prefetch(false));
        assert_eq!(transmits(&sent(&mut v)), []);
        let (above, below) = (v.key(seen.start - 1), v.key(seen.end));
        assert!(v.prefetch(true));
        assert!(v.tiles.contains(below) && !v.tiles.contains(above));
        v.set_scroll(5990.0);
        let now = v.visible();
        let (above, further) = (v.key(now.start - 1), v.key(seen.end + 1));
        assert!(!v.tiles.contains(above));
        assert!(v.prefetch(true));
        assert!(v.tiles.contains(above) && !v.tiles.contains(further));
        assert_eq!(transmits(&sent(&mut v)).len(), 2);
    }

    #[test]
    fn prefetch_keeps_what_it_fetched_when_the_budget_is_too_small() {
        let words = "word ".repeat(400);
        let src: String = (0..20).map(|i| format!("{i} {words}\n\n")).collect();
        let mut v = viewer((Source::Stdin, src), pane(100, 2));
        let edge = v.strips[4].top;
        v.set_scroll(edge as f32 - 30.0);
        v.frame();
        assert_eq!(v.visible(), 3..4);
        let turns = (0..400).take_while(|_| v.prefetch(true)).count();
        assert!((1..400).contains(&turns), "{turns}");
        let near = v.span(edge - 70, edge + 30);
        assert_eq!(near, 3..5);
        let pixels: u64 = near.clone().map(|i| 1000 * v.strips[i].h as u64).sum();
        assert!(pixels > KEPT_VIEWS * 1000 * 20, "{pixels}");
        for i in near {
            let key = v.key(i);
            assert!(v.tiles.contains(key), "strip {i}");
        }
    }

    #[test]
    fn images_unused_longest_are_freed_to_keep_within_the_budget() {
        let mut v = viewer((Source::Stdin, paragraphs(900).join("\n\n")), pane(100, 30));
        let budget = KEPT_VIEWS * 1000 * 580;
        let mut live: HashMap<u32, u64> = HashMap::new();
        let mut freed = 0;
        for step in 0..12 {
            v.set_scroll(step as f32 * 2900.0);
            v.frame();
            let turns = (0..400).take_while(|_| v.prefetch(true)).count();
            assert!(turns < 400);
            let sent = sent(&mut v);
            for t in transmits(&sent) {
                live.insert(t.id, t.w as u64 * t.h as u64);
            }
            for id in frees(&sent) {
                assert!(live.remove(&id).is_some());
                freed += 1;
            }
            assert!(live.values().sum::<u64>() <= budget, "step {step}");
        }
        assert!(freed > 100, "{freed}");
        v.frame();
        assert_eq!(transmits(&sent(&mut v)), []);
    }

    #[test]
    fn zoom_presses_handled_together_lay_out_once() {
        let mut v = viewer((Source::Stdin, paragraphs(40).join("\n\n")), pane(100, 30));
        let (layouts, base) = (v.outline.generation(), v.laid.base);
        for _ in 0..3 {
            assert!(v.handle(Event::Char('+')).is_continue());
        }
        assert_eq!((v.outline.generation(), v.laid.base), (layouts, base));
        v.settle();
        assert_eq!(v.outline.generation(), layouts + 1);
        assert!(v.laid.base == v.base() && v.laid.base > base * 1.3);
        for _ in 0..2 {
            assert!(v.handle(Event::Char('0')).is_continue());
            v.settle();
            assert_eq!((v.outline.generation(), v.laid.base), (layouts + 2, base));
        }
    }

    #[test]
    fn a_relayout_that_changes_nothing_uploads_nothing() {
        let mut v = viewer((Source::Stdin, mixed()), pane(100, 80));
        v.frame();
        let first = sent(&mut v);
        assert!(uploads(&first, 1000).len() > 8);
        v.relayout();
        v.frame();
        let again = sent(&mut v);
        assert_eq!(uploads(&again, 1000), []);
        assert_eq!(tiles(&again), tiles(&first));
    }

    #[test]
    fn a_width_seen_before_uploads_nothing() {
        let mut v = viewer((Source::Stdin, mixed()), pane(240, 40));
        v.frame();
        let full = sent(&mut v);
        assert!(v.handle(Event::Char('w')).is_continue());
        v.frame();
        assert!(uploads(&sent(&mut v), 2400).len() > 8);
        assert!(v.handle(Event::Char('w')).is_continue());
        v.frame();
        let back = sent(&mut v);
        assert_eq!(uploads(&back, 2400), []);
        assert_eq!(tiles(&back), tiles(&full));
    }

    #[test]
    fn blocks_that_look_the_same_share_an_image() {
        let src = "Top.\n\nSame.\n\nSame.\n\nSame.\n\nEnd.";
        let mut v = viewer((Source::Stdin, src.into()), pane(100, 30));
        v.frame();
        let first = sent(&mut v);
        let placed = tiles(&first);
        assert_eq!(transmits(&first).len(), placed.len() - 2);
        let same: Vec<(u32, u32)> = placed[1..4].iter().map(|p| (p.id, p.p)).collect();
        let id = placed[1].id;
        assert_eq!(same, [(id, 1), (id, 2), (id, 3)]);
        assert!(placed[1].py < placed[2].py && placed[2].py < placed[3].py);
        v.set_scroll(0.0);
        v.dirty = true;
        v.resize(pane(100, 2));
        v.frame();
        let small = sent(&mut v);
        assert_eq!(tiles(&small).len(), 1);
        let gone = format!("a=d,q=2,d=i,i={}\x1b", placed[1].id);
        assert!(small.contains(&gone), "{small:?}");
    }

    #[test]
    fn strips_with_the_same_key_have_the_same_pixels() {
        let base = mixed();
        let above = format!("An opening paragraph, new.\n\nAnd another one.\n\n{base}");
        let edited = base.replace("Paragraph 7 of", "Paragraph seven of");
        let mut seen: HashMap<u64, Vec<u8>> = HashMap::new();
        let mut keys = Vec::new();
        let mut note = |v: &mut Viewer| {
            let strips = drawn(v);
            for (key, pixels) in &strips {
                let known = seen.entry(*key).or_insert_with(|| pixels.clone());
                assert!(known == pixels);
            }
            strips
                .into_iter()
                .map(|(key, _)| key)
                .collect::<HashSet<u64>>()
        };
        for src in [&base, &above, &edited] {
            keys.push(note(&mut viewer(
                (Source::Stdin, src.clone()),
                pane(100, 30),
            )));
        }
        let mut v = viewer((Source::Stdin, base.clone()), pane(100, 30));
        let marks = Changes {
            changed: vec![1, 4],
            deleted: vec![3],
        };
        v.layout
            .set_marks(&marks, v.theme.link, v.theme.alerts.caution);
        v.strips = cut(&v.layout.cuts, v.doc_h());
        let marked = note(&mut v);
        note(&mut viewer((Source::Stdin, base.clone()), pane(130, 30)));
        let mut zoomed = viewer((Source::Stdin, base.clone()), pane(100, 30));
        assert!(zoomed.handle(Event::Char('+')).is_continue());
        zoomed.settle();
        note(&mut zoomed);
        let doc = doc::parse(&base);
        let config = Config::parse("animate = false\ntheme = claude-light");
        let read = (Source::Stdin, base.clone());
        let replies = Replies::default();
        let mut light = Viewer::new(Tty::fake(), pane(100, 30), replies, config, read, doc, None);
        light.relayout();
        note(&mut light);

        let n = keys[0].len();
        assert!(n > 40, "{n}");
        assert_eq!(keys[0].difference(&keys[1]).count(), 1);
        assert_eq!(keys[0].difference(&keys[2]).count(), 1);
        assert_eq!(keys[0].difference(&marked).count(), 4);
    }

    #[test]
    fn an_edit_uploads_the_block_it_changes_and_moves_the_rest() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-tile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let mut paras = paragraphs(80);
        std::fs::write(&path, paras.join("\n\n")).unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 80));
        v.frame();
        let first = tiles(&sent(&mut v));
        paras[3] = "A much longer paragraph. ".repeat(12);
        std::fs::write(&path, paras.join("\n\n")).unwrap();
        v.reload();
        v.frame();
        let after = sent(&mut v);
        let sent = transmits(&after);
        assert_eq!(sent.len(), 1);
        let after = tiles(&after);
        let ids = |t: &[Placed]| t.iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(&after[..3]), ids(&first[..3]));
        assert_eq!(after[3].id, sent[0].id);
        let moved = after[4].py - first[4].py;
        assert!(moved > 20, "{moved}");
        let below = after.len() - 4;
        assert!(below > 20);
        for (new, old) in after[4..].iter().zip(&first[4..]) {
            assert_eq!((new.id, new.py), (old.id, old.py + moved));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clearing_the_change_marks_redraws_only_the_marked_block() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-mark-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let mut paras = paragraphs(20);
        std::fs::write(&path, paras.join("\n\n")).unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        v.frame();
        sent(&mut v);
        paras[3] = "Paragraph three.".into();
        std::fs::write(&path, paras.join("\n\n")).unwrap();
        v.reload();
        v.frame();
        let marked = sent(&mut v);
        assert_eq!(transmits(&marked).len(), 1);
        assert!(v.handle(Event::Esc).is_continue());
        v.frame();
        let cleared = sent(&mut v);
        assert_eq!(transmits(&cleared).len(), 1);
        assert_ne!(tiles(&cleared)[3].id, tiles(&marked)[3].id);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_resized_pane_keeps_the_column_centred_before_it_relayouts() {
        let mut v = fixed(&paragraphs(80).join("\n\n"), pane(200, 30));
        v.frame();
        let wide = placements(&sent(&mut v));
        let h = wide[0].src[3];
        assert_eq!((wide[0].col, wide[0].src), (1, [0, 0, 2000, h]));
        v.resize(pane(150, 30));
        v.frame();
        let narrow = placements(&sent(&mut v));
        assert_eq!((narrow[0].col, narrow[0].src), (1, [250, 0, 1500, h]));
        assert_eq!(narrow[0].id, wide[0].id);
        v.resize(pane(240, 30));
        v.frame();
        let wider = placements(&sent(&mut v));
        assert_eq!((wider[0].col, wider[0].src), (21, [0, 0, 2000, h]));
        assert_eq!(wider[0].id, wide[0].id);
    }

    #[test]
    fn a_taller_pane_cannot_scroll_past_the_end() {
        let src = "A paragraph.\n\n".repeat(80);
        let mut v = viewer((Source::Stdin, src), pane(100, 30));
        v.set_scroll(f32::MAX);
        let end = v.scroll;
        assert!(end > 400.0);
        v.resize(pane(100, 50));
        assert_eq!(v.scroll, end - 20.0 * 20.0);
        v.resize(pane(100, 30));
        assert_eq!(v.scroll, end - 20.0 * 20.0);
    }

    #[test]
    fn reflow_keeps_the_same_block_at_the_top() {
        let prose = format!("{}\n\n", "word ".repeat(120)).repeat(20);
        let code = "```\ncode\n```\n\n".repeat(60);
        let mut v = viewer((Source::Stdin, prose + &code), pane(240, 40));
        let span = |v: &Viewer| v.layout.block_top(30).unwrap()..v.layout.block_top(31).unwrap();
        let before = span(&v);
        v.set_scroll((before.start + before.end) / 2.0);
        assert!(v.handle(Event::Char('w')).is_continue());
        let after = span(&v);
        assert!(after.start > before.start * 1.5, "{before:?} -> {after:?}");
        assert!(after.contains(&v.scroll), "{} not in {after:?}", v.scroll);
    }

    #[test]
    fn an_edit_further_down_leaves_the_page_where_it_was() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let mut paras: Vec<String> = (0..60).map(|i| format!("Paragraph {i}.")).collect();
        std::fs::write(&path, paras.join("\n\n")).unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        v.set_scroll(v.layout.block_top(20).unwrap() + 3.0);
        let (at, height) = (v.scroll, v.layout.height);
        paras[23] = "A much longer paragraph. ".repeat(40);
        std::fs::write(&path, paras.join("\n\n")).unwrap();
        v.reload();
        assert!(v.layout.height > height + 40.0);
        assert_eq!(v.scroll, at);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn walk(v: &mut Viewer, path: &Path, src: &str) {
        let screen = &mut Screen::default();
        shows_the_page(v, screen, "first frame");
        for to in [137.0, 600.0, 2901.0, f32::MAX, 0.0, 333.0] {
            v.set_scroll(to);
            shows_the_page(v, screen, &format!("scrolled to {to}"));
        }
        for (cols, rows) in [(100, 44), (100, 21), (83, 21), (131, 30), (100, 30)] {
            v.resize(pane(cols, rows));
            shows_the_page(v, screen, &format!("resized to {cols}x{rows}"));
            settled(v);
            shows_the_page(v, screen, &format!("settled at {cols}x{rows}"));
        }
        for key in ['w', '+', '+', '0', 'w', 'G', 'g'] {
            assert!(v.handle(Event::Char(key)).is_continue());
            settled(v);
            shows_the_page(v, screen, &format!("pressed {key}"));
        }
        v.set_scroll(450.0);
        shows_the_page(v, screen, "scrolled to 450");
        while v.prefetch(true) {}
        v.set_scroll(f32::MAX);
        shows_the_page(v, screen, "the end, after prefetching");
        while v.prefetch(true) {}
        v.set_scroll(450.0);
        shows_the_page(v, screen, "back at 450");
        let edited = src.replacen("- two", "- two and more\n- three", 1);
        for (text, step) in [(&edited[..], "edited"), (src, "edit undone")] {
            std::fs::write(path, text).unwrap();
            v.reload();
            shows_the_page(v, screen, step);
            assert!(v.handle(Event::Esc).is_continue());
            shows_the_page(v, screen, &format!("{step}, marks cleared"));
        }
    }

    #[test]
    fn the_screen_shows_what_drawing_the_page_directly_would() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-walk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let tall: String = (0..60).map(|i| format!("line {i}\n")).collect();
        let src = format!("{}```\n{tall}```\n\n{}", "Same.\n\n".repeat(6), mixed());
        for width in ["full", "fixed"] {
            std::fs::write(&path, &src).unwrap();
            let read = read_source(Some(&path)).unwrap();
            let config = Config::parse(&format!("animate = false\nwidth = {width}"));
            let doc = doc::parse(&read.1);
            highlight::build(&highlight::missing(&doc));
            let mut v = Viewer::new(
                Tty::fake(),
                pane(100, 30),
                Replies::default(),
                config,
                read,
                doc,
                None,
            );
            v.relayout();
            walk(&mut v, &path, &src);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_screen_shows_wide_code_as_drawing_it_directly_would() {
        let line = |n: usize| (0..n).map(|i| format!("word{i} ")).collect::<String>();
        let twin = format!("```\n{}\n```\n\n", line(60));
        let tall: String = (0..40).map(|i| format!("{i} {}\n", line(40))).collect();
        let src = format!(
            "{twin}Between.\n\n{twin}```\n{}\n```\n\n```\n{tall}```\n",
            line(900)
        );
        let mut v = viewer((Source::Stdin, src), pane(100, 30));
        assert_eq!(v.layout.scrollers.len(), 4);
        let screen = &mut Screen::default();
        shows_the_page(&mut v, screen, "first frame");
        for (i, by) in [(2, 150.0), (2, 2500.0), (0, 90.0), (2, f32::MAX), (3, 77.0)] {
            v.scroll_code(i, by);
            shows_the_page(&mut v, screen, &format!("code {i} moved {by}"));
        }
        for to in [61.0, 400.0, f32::MAX, 213.0] {
            v.set_scroll(to);
            shows_the_page(&mut v, screen, &format!("scrolled to {to}"));
            v.scroll_code(3, 333.0);
            shows_the_page(&mut v, screen, &format!("code moved at {to}"));
        }
        for (cols, rows) in [(71, 30), (140, 22)] {
            v.resize(pane(cols, rows));
            shows_the_page(&mut v, screen, &format!("resized to {cols}x{rows}"));
            settled(&mut v);
            shows_the_page(&mut v, screen, &format!("settled at {cols}x{rows}"));
        }
        for key in ['+', 'w', '0'] {
            assert!(v.handle(Event::Char(key)).is_continue());
            settled(&mut v);
            shows_the_page(&mut v, screen, &format!("pressed {key}"));
        }
    }

    fn configured(src: &str, size: Size, config: &str) -> Viewer {
        let doc = doc::parse(src);
        highlight::build(&highlight::missing(&doc));
        let read = (Source::Stdin, src.to_string());
        let config = Config::parse(config);
        let mut v = Viewer::new(
            Tty::fake(),
            size,
            Replies::default(),
            config,
            read,
            doc,
            None,
        );
        v.relayout();
        v
    }

    #[test]
    fn opening_an_outline_with_nothing_to_show_leaves_the_keys_alone() {
        let mut v = viewer((Source::Stdin, paragraphs(80).join("\n\n")), pane(100, 30));
        assert!(v.handle(Event::Char('t')).is_continue());
        assert!(v.handle(Event::Char('j')).is_continue());
        assert!(v.scroll > 0.0);
        assert!(v.handle(Event::Char('q')).is_break());
    }

    #[test]
    fn a_late_background_rethemes_a_page_derived_from_the_terminal() {
        let mut v = configured("Text.", pane(100, 30), "theme = terminal");
        assert!(v.handle(Event::Background([250; 3])).is_continue());
        assert_eq!(v.theme.page, [250; 3]);
    }

    #[test]
    fn a_late_background_keeps_the_width_chosen_by_hand() {
        let mut v = configured("Text.", pane(240, 30), "theme = latte");
        assert!(v.handle(Event::Char('w')).is_continue());
        let column = v.layout.column;
        assert!(v.handle(Event::Background([10; 3])).is_continue());
        assert!(v.theme.bg.is_some());
        assert_eq!(v.layout.column, column);
    }

    #[test]
    fn appending_to_a_long_list_leaves_the_view_at_its_end() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let list: String = (0..200).map(|i| format!("- item {i}\n")).collect();
        std::fs::write(&path, &list).unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        v.set_scroll(f32::MAX);
        let end = v.scroll;
        std::fs::write(&path, format!("{list}- one more\n")).unwrap();
        v.reload();
        assert!((v.scroll - end).abs() < 60.0, "{end} -> {}", v.scroll);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn zooming_keeps_wide_code_scrolled_to_the_same_text() {
        let src = format!("```\n{}\n```\n", "x".repeat(600));
        let mut v = viewer((Source::Stdin, src), pane(100, 30));
        v.scroll_code(0, 400.0);
        let share = |v: &Viewer| {
            let off = v.sideways.values().copied().next().unwrap_or(0.0);
            off / v.layout.scrollers[0].content_w
        };
        let before = share(&v);
        assert!(v.handle(Event::Char('+')).is_continue());
        v.settle();
        assert!(
            (share(&v) - before).abs() < 0.01,
            "{before} -> {}",
            share(&v)
        );
    }

    #[test]
    fn code_in_a_language_new_to_the_page_arrives_coloured_and_types_in() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-lang-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        std::fs::write(&path, "Text.\n").unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        v.animate = true;
        std::fs::write(&path, "Text.\n\n```lua\nlocal x = 1\n```\n").unwrap();
        v.reload();
        assert!(v.reveal.is_some());
        v.refresh();
        assert!(v.reveal.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scale_no_page_could_use_is_not_taken() {
        for scale in ["nan", "inf", "1e9", "-3", "0"] {
            let v = configured("Text.", pane(100, 30), &format!("scale = {scale}"));
            assert!((6.0..100.0).contains(&v.base()), "{scale}: {}", v.base());
        }
    }

    #[test]
    fn an_image_that_changes_on_disk_is_shown_as_it_is_now() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let png = dir.join("a.png");
        let svg = dir.join("b.svg");
        std::fs::write(
            &path,
            "Before.\n\n![one](a.png)\n\n![two](b.svg)\n\nAfter.\n",
        )
        .unwrap();
        let paint = |w: u32, h: u32, rgb: [u8; 3]| {
            let [r, g, b] = rgb;
            image::RgbaImage::from_pixel(w, h, image::Rgba([r, g, b, 255]))
                .save(&png)
                .unwrap()
        };
        let vector = |h: u32| {
            let text = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="90" height="{h}"><rect width="90" height="{h}" fill="#0f0"/></svg>"##
            );
            std::fs::write(&svg, text).unwrap()
        };
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        let screen = &mut Screen::default();
        shows_the_page(&mut v, screen, "missing");
        let red = |v: &mut Viewer| {
            direct(v)
                .chunks(4)
                .filter(|p| *p == [255, 0, 0, 255])
                .count()
        };
        let green = |v: &mut Viewer| {
            direct(v)
                .chunks(4)
                .filter(|p| *p == [0, 255, 0, 255])
                .count()
        };

        paint(40, 30, [255, 0, 0]);
        vector(20);
        v.poll_files(&[], Instant::now());
        arrive(&mut v);
        shows_the_page(&mut v, screen, "created");
        assert_eq!(red(&mut v), 40 * 30);
        let short = green(&mut v);
        assert!(short > 0);
        assert!(!v.images.stale());

        paint(60, 50, [255, 0, 0]);
        vector(100);
        v.poll_files(&[], Instant::now());
        assert_eq!(red(&mut v), 40 * 30);
        arrive(&mut v);
        let sent = shows_the_page(&mut v, screen, "edited");

        assert_eq!(red(&mut v), 60 * 50);
        assert!(green(&mut v) > short * 4);
        assert_eq!(transmits(&sent).len(), 3);

        let whole = std::fs::read(&png).unwrap();
        std::fs::write(&png, &whole[..whole.len() / 2]).unwrap();
        v.poll_files(&[], Instant::now());
        arrive(&mut v);
        let sent = shows_the_page(&mut v, screen, "half written");
        assert_eq!(red(&mut v), 60 * 50);
        assert_eq!(transmits(&sent), []);
        assert!(!v.images.stale());

        std::fs::remove_file(&png).unwrap();
        v.poll_files(&[], Instant::now());
        shows_the_page(&mut v, screen, "removed");
        assert_eq!(red(&mut v), 0);

        std::fs::write(&path, "No pictures.\n").unwrap();
        v.reload();
        vector(30);
        assert!(!v.images.stale());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn links_and_images_with_escapes_in_their_paths_are_found() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let src = "[a](my%20plan.md#caf%C3%A9) [b](#caf%C3%A9) [c](100%25.md) ![d](my%20pic.png)";
        let rest = paragraphs(80).join("\n\n");
        let page = format!("{src}\n\n{rest}\n\n# Café\n\n{rest}");
        std::fs::write(&path, &page).unwrap();
        std::fs::write(dir.join("my plan.md"), &page).unwrap();
        std::fs::write(dir.join("100%25.md"), "Literal.").unwrap();
        image::RgbaImage::from_pixel(40, 30, image::Rgba([255, 0, 0, 255]))
            .save(dir.join("my pic.png"))
            .unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        arrive(&mut v);
        let red = |p: &[u8]| p == [255, 0, 0, 255];
        assert_eq!(direct(&mut v).chunks(4).filter(|p| red(p)).count(), 1200);
        v.follow_link(1);
        let at = v.scroll;
        assert!(at > 0.0);
        v.follow_link(0);
        assert_eq!((v.name().as_str(), v.scroll), ("my plan.md", at));
        v.follow_link(2);
        assert_eq!(v.name(), "100%25.md");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_document_still_being_written_is_not_shown_until_it_settles() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-half-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let write = |text: &str| std::fs::write(&path, text).unwrap();
        write("First.");
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let other = [OsString::from("other.md")];

        write("");
        v.poll_files(&[], at(0));
        v.poll_files(&other, at(300));
        assert_eq!(v.src, "First.");
        write("Second, ha");
        v.poll_files(&other, at(400));
        assert_eq!((v.src.as_str(), v.poll_every()), ("First.", QUIET));
        write("Second, whole.");
        v.poll_files(&[], at(450));
        v.poll_files(&[], at(500));
        assert_eq!(v.src, "First.");
        v.poll_files(&[], at(550));
        assert_eq!((v.src.as_str(), v.poll_every()), ("Second, whole.", POLL));

        write("Third.");
        v.poll_files(&[OsString::from("doc.md")], at(600));
        assert_eq!(v.src, "Third.");

        let mut text = String::new();
        let mut shown = Vec::new();
        for ms in (1000..3200).step_by(50) {
            text.push('x');
            write(&text);
            v.poll_files(&[], at(ms));
            if v.src == text {
                shown.push(ms);
            }
        }
        assert_eq!(shown, [2000, 3050]);

        std::fs::write(&path, b"cut \xc3").unwrap();
        v.poll_files(&[], at(4000));
        v.poll_files(&[], at(4100));
        v.poll_files(&[], at(4200));
        assert_eq!(v.poll_every(), POLL);
        write("cut \u{e9}");
        v.poll_files(&[], at(4300));
        v.poll_files(&[], at(4400));
        assert_eq!(v.src, "cut \u{e9}");
        write("");
        v.poll_files(&[], at(5000));
        v.poll_files(&[], at(6000));
        assert_eq!(v.src, "");
        std::fs::remove_file(&path).unwrap();
        v.poll_files(&[], at(7000));
        assert_eq!(v.poll_every(), POLL);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn following(name: &str) -> (PathBuf, Viewer) {
        let dir = std::env::temp_dir().join(format!("rex-markdown-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        let path = dir.join("a.md");
        std::fs::write(&path, "First.").unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        v.followed = Some(Followed {
            control: Control {
                target: dir.join("pane.target"),
            },
            seen: None,
            wanted: None,
        });
        (dir, v)
    }

    #[test]
    fn a_followed_document_that_cannot_be_read_yet_is_shown_once_it_can() {
        let (dir, mut v) = following("wanted");
        let poll = |v: &mut Viewer| v.poll_files(&[], Instant::now());
        let ask = |name: &str| {
            let doc = dir.join(name).display().to_string();
            std::fs::write(dir.join("pane.target"), doc).unwrap();
        };
        ask("late.md");
        poll(&mut v);
        assert_eq!(v.src, "First.");
        assert!(v.msg.take().unwrap().0.starts_with("can't open late.md: "));
        poll(&mut v);
        assert!(v.msg.is_none());
        std::fs::write(dir.join("late.md"), b"cut \xc3").unwrap();
        poll(&mut v);
        poll(&mut v);
        assert_eq!(v.src, "First.");
        std::fs::write(dir.join("late.md"), "Late, whole.").unwrap();
        poll(&mut v);
        assert_eq!(v.src, "Late, whole.");

        ask("never.md");
        poll(&mut v);
        v.load(&dir.join("a.md"), Start::Top).unwrap();
        std::fs::write(dir.join("never.md"), "Never.").unwrap();
        poll(&mut v);
        assert_eq!(v.src, "First.");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_change_is_reported_done_only_while_away_and_cleared_on_return() {
        let (dir, mut v) = following("focus");
        let edit = |v: &mut Viewer, text: &str| {
            std::fs::write(dir.join("a.md"), text).unwrap();
            v.out.clear();
            v.reload();
            String::from_utf8_lossy(&v.out).contains("state=done")
        };
        assert_eq!(v.focus, Focus::Here);
        assert!(!edit(&mut v, "Seen."));
        let _ = v.handle(Event::FocusOut);
        assert_eq!(v.focus, Focus::Away { reported: false });
        assert!(edit(&mut v, "Missed."));
        let _ = v.handle(Event::FocusOut);
        assert_eq!(v.focus, Focus::Away { reported: true });
        for idle in [true, false] {
            v.out.clear();
            let _ = v.handle(Event::FocusIn);
            assert_eq!(v.focus, Focus::Here);
            let out = String::from_utf8_lossy(&v.out);
            assert_eq!(out.contains("state=idle"), idle);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_document_asked_for_while_quitting_is_shown_instead() {
        let (dir, mut v) = following("quitting");
        let target = dir.join("pane.target");
        let control = Control {
            target: target.clone(),
        };
        control.register("block:mine");
        std::fs::write(dir.join("b.md"), "Second.").unwrap();
        std::fs::write(&target, dir.join("b.md").display().to_string()).unwrap();
        assert!(!v.release(Some("block:mine")));
        assert_eq!(v.src, "Second.");
        assert!(target.exists());
        assert!(v.release(Some("block:mine")));
        assert!(!target.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn whatever_moves_the_place_in_the_page_reports_it_again() {
        let (dir, mut v) = following("resume");
        let path = dir.join("a.md");
        std::fs::write(&path, paragraphs(60).join("\n\n")).unwrap();
        v.load(&path, Start::Top).unwrap();
        v.set_scroll(v.max_scroll() / 2.0);
        let share = |v: &Viewer| v.scroll / v.max_scroll();
        let moves = |v: &mut Viewer, step: &dyn Fn(&mut Viewer)| {
            v.resume_at = None;
            let before = share(v);
            step(v);
            assert_ne!(share(v), before);
            assert!(v.resume_at.is_some());
        };
        moves(&mut v, &|v| {
            std::fs::write(&path, paragraphs(120).join("\n\n")).unwrap();
            v.reload();
        });
        moves(&mut v, &|v| v.resize(pane(100, 20)));
        moves(&mut v, &|v| {
            v.rezoom(v.zoom.larger());
            v.settle();
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_link_to_a_document_that_cannot_be_read_says_so() {
        let (dir, mut v) = following("link");
        std::fs::write(dir.join("a.md"), "[bad](bad.md)").unwrap();
        std::fs::write(dir.join("bad.md"), b"cut \xc3").unwrap();
        v.load(&dir.join("a.md"), Start::Top).unwrap();
        v.follow_link(0);
        assert_eq!((v.src.as_str(), v.history.len()), ("[bad](bad.md)", 0));
        assert!(v.msg.take().unwrap().0.starts_with("can't open bad.md: "));
        std::fs::write(dir.join("bad.md"), "Mended.").unwrap();
        v.follow_link(0);
        assert_eq!((v.src.as_str(), v.history.len()), ("Mended.", 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn going_back_past_a_document_that_is_gone_says_so_and_keeps_it() {
        let (dir, mut v) = following("back");
        for name in ["b.md", "c.md"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let visited = |name: &str| (dir.join(name), 0.0);
        v.load(&dir.join("c.md"), Start::Top).unwrap();

        v.history = vec![visited("b.md")];
        std::fs::remove_file(dir.join("b.md")).unwrap();
        let _ = v.handle(Event::Char('h'));
        assert_eq!((v.src.as_str(), v.history.len()), ("c.md", 1));
        assert!(v.msg.take().unwrap().0.starts_with("can't open b.md: "));
        std::fs::write(dir.join("b.md"), "Back again.").unwrap();
        let _ = v.handle(Event::Char('h'));
        assert_eq!((v.src.as_str(), v.history.len()), ("Back again.", 0));

        v.history = vec![visited("a.md"), visited("gone.md")];
        let _ = v.handle(Event::Char('h'));
        assert_eq!((v.src.as_str(), v.history.len()), ("First.", 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_large_image_holds_its_place_until_it_is_decoded() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-large-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        std::fs::write(&path, "Before.\n\n![big](big.png)\n\nAfter.\n").unwrap();
        image::RgbaImage::from_pixel(3000, 900, image::Rgba([255, 0, 0, 255]))
            .save(dir.join("big.png"))
            .unwrap();
        let red = |v: &mut Viewer| {
            let page = direct(v);
            page.chunks(4).filter(|p| *p == [255, 0, 0, 255]).count()
        };
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        v.images = ImageCache::new();
        v.lay_out();
        let (tops, height) = (v.layout.tops.clone(), v.layout.height);
        assert_eq!(red(&mut v), 0);
        arrive(&mut v);
        assert_eq!((&v.layout.tops, v.layout.height), (&tops, height));
        let all = red(&mut v);
        assert!(all > 100_000, "{all}");

        let screen = &mut Screen::default();
        shows_the_page(&mut v, screen, "decoded");
        v.resize(pane(80, 30));
        settled(&mut v);
        let (tops, height) = (v.layout.tops.clone(), v.layout.height);
        assert!(red(&mut v) > all / 2);
        v.paint();
        assert_eq!(sent(&mut v), "");
        arrive(&mut v);
        assert!(v.dirty && !v.held());
        shows_the_page(&mut v, screen, "narrower, scaled");
        assert_eq!((&v.layout.tops, v.layout.height), (&tops, height));

        v.resize(pane(100, 30));
        settled(&mut v);
        assert!(!v.images.rasters.finish());
        let back = shows_the_page(&mut v, screen, "a width seen before");
        assert_eq!(uploads(&back, 1000), []);

        v.resize(pane(90, 30));
        settled(&mut v);
        assert!(v.held());
        let until = v.held_until;
        v.resize(pane(70, 30));
        assert!(v.held_until > until);
        settled(&mut v);
        v.held_until = Some(Instant::now());
        shows_the_page(&mut v, screen, "narrower, stretched");
        while v.images.rasters.finish() {
            v.refresh();
        }
        assert!(!v.held());
        shows_the_page(&mut v, screen, "narrower, scaled late");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_picture_that_cannot_be_decoded_is_tried_once() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        std::fs::write(&path, "![cut](cut.png)\n").unwrap();
        let png = dir.join("cut.png");
        image::RgbaImage::from_pixel(300, 200, image::Rgba([255, 0, 0, 255]))
            .save(&png)
            .unwrap();
        let whole = std::fs::read(&png).unwrap();
        std::fs::write(&png, &whole[..whole.len() - 40]).unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        arrive(&mut v);
        assert!(v.layout.height < 200.0);
        v.relayout();
        assert!(!v.images.rasters.finish());
        assert!(!v.images.stale());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_long_document_shows_its_top_before_the_rest_is_laid_out() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-long-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let page = paragraphs(400).join("\n\n");
        std::fs::write(&path, format!("# One\n\n# Two\n\n{page}")).unwrap();
        let mut v = viewer((Source::Stdin, "x".into()), pane(100, 30));
        v.load(&path, Start::Top).unwrap();
        let early = sent(&mut v);
        let screen = &mut Screen::default();
        screen.apply(&early);
        assert!(screen.layer(0, 1000, 580) == direct(&mut v));
        assert!(!early.contains('%') && !early.contains("z=2"));
        assert_eq!(v.doc.blocks.len(), 402);
        let whole = shows_the_page(&mut v, screen, "whole");
        assert_eq!(uploads(&whole, 1000), []);
        assert!(whole.contains("  0%") && whole.contains("z=2"));

        v.load(&path, Start::Elsewhere).unwrap();
        assert_eq!(tiles(&sent(&mut v)), []);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn panel(screen: &Screen) -> Vec<(i32, u32, u32, Vec<u8>)> {
        let mut out = Vec::new();
        for p in screen.placed.values().filter(|p| p.z > 2) {
            let (iw, ih, rgba) = &screen.images[&p.id];
            let [sx, sy, sw, sh] = p.src;
            assert!(sx + sw <= *iw && sy + sh <= *ih, "{p:?} of {iw}x{ih}");
            for row in 0..sh {
                let from = (((sy + row) * iw + sx) * 4) as usize;
                let pixels = rgba[from..from + (sw * 4) as usize].to_vec();
                out.push((p.z, p.py + row, p.px, pixels));
            }
        }
        out.sort();
        out
    }

    #[test]
    fn moving_through_the_outline_moves_the_pixels_it_has() {
        let src: String = (0..60)
            .map(|i| format!("## Heading {i}\n\nText.\n\n"))
            .collect();
        let open = |sel: usize| {
            let mut v = viewer((Source::Stdin, src.clone()), pane(100, 30));
            assert!(v.outline.open(sel));
            v.frame();
            let mut screen = Screen::default();
            screen.apply(&sent(&mut v));
            (v, screen)
        };
        let (mut v, mut screen) = open(20);
        let mut step = |v: &mut Viewer, key: char| {
            assert!(v.handle(Event::Char(key)).is_continue());
            v.frame();
            let sent = sent(v);
            screen.apply(&sent);
            assert_eq!(panel(&screen), panel(&open(v.outline.sel().unwrap()).1));
            transmits(&sent).len()
        };
        let down: Vec<usize> = (0..16).map(|_| step(&mut v, 'j')).collect();
        assert_eq!(down.iter().sum::<usize>(), 2, "{down:?}");
        assert_eq!(step(&mut v, 'k'), 0);

        let lost = *(screen.placed.values().find(|p| p.z == 5).map(|p| &p.id)).unwrap();
        assert!(
            v.handle(Event::ImageGone(ImageId::new(lost).unwrap()))
                .is_continue()
        );
        v.frame();
        assert_eq!(transmits(&sent(&mut v)).len(), 1);
        assert!(v.handle(Event::Esc).is_continue());
        v.frame();
        screen.apply(&sent(&mut v));
        assert_eq!(panel(&screen), []);
    }

    #[test]
    fn a_stretched_picture_out_of_view_is_neither_waited_for_nor_sent() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-below-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let above = paragraphs(20).join("\n\n");
        std::fs::write(&path, format!("{above}\n\n![big](big.png)\n")).unwrap();
        image::RgbaImage::from_pixel(3000, 900, image::Rgba([255, 0, 0, 255]))
            .save(dir.join("big.png"))
            .unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 30));
        arrive(&mut v);
        v.frame();
        v.resize(pane(80, 30));
        settled(&mut v);
        assert!(!v.held());
        v.paint();
        while v.prefetch(true) {}
        assert!(!sent(&mut v).contains("f=100"));
        arrive(&mut v);
        while v.prefetch(true) {}
        assert!(sent(&mut v).contains("f=100"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
