use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::canvas::Canvas;
use crate::diff;
use crate::doc::{self, Doc};
use crate::highlight;
use crate::kitty;
use crate::layout::{self, Changes, Fonts, ImageCache, Layout};
use crate::outline::{self, Outline};
use crate::reveal::{Reveal, Segment};
use crate::rex::{self, Control, Resume};
use crate::term::{self, Event, Replies, Size, Tty};
use crate::theme::{Config, Theme};
use crate::tiles::{Ids, Piece, Pieces, Tiles};
use crate::watch::Watch;

const TILE: u32 = 512;
const CODE_W: u32 = 2048;
const POLL: Duration = Duration::from_millis(250);
/// Frame interval while text types in.
const FRAME: Duration = Duration::from_millis(16);
/// How long the first paint waits for code highlighters.
const WARM_WAIT: Duration = Duration::from_millis(40);
/// When to ask again for terminal colours that weren't answered at startup.
const COLOR_RETRIES: [Duration; 2] = [Duration::from_millis(1500), Duration::from_millis(4000)];
/// How long the pane size must hold still before the page is laid out again.
const SETTLE: Duration = Duration::from_millis(60);

pub struct Opts {
    pub file: Option<PathBuf>,
    pub follow: Option<PathBuf>,
    pub at: Option<f32>,
}

#[derive(Clone, Copy, PartialEq)]
struct Laid {
    width: u32,
    base: f32,
}

enum Source {
    File {
        path: PathBuf,
        mtime: Option<SystemTime>,
    },
    Stdin,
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
    zoom: f32,
    animate: bool,
    /// The typing reveal in progress.
    reveal: Option<Reveal>,
    scroll: f32,
    scrolled_down: bool,
    tiles: Tiles,
    /// Images of wide code blocks by (scroller key, chunk), the ones placed,
    /// and each block's sideways offset.
    pieces: Pieces,
    ids: Ids,
    /// Width and base size the current layout was made for.
    laid: Laid,
    relayout_at: Option<Instant>,
    /// Row the status line was last drawn on.
    status_row: u16,
    history: Vec<(PathBuf, f32)>,
    focused: bool,
    done_reported: bool,
    msg: Option<(String, Instant)>,
    control: Option<(Control, Option<SystemTime>)>,
    resume: Option<Resume>,
    resume_at: Option<Instant>,
    out: Vec<u8>,
    dirty: bool,
    outline: Outline,
    /// Block sources as last seen, and what changed since.
    baseline: Vec<String>,
    changes: Changes,
    watch: Watch,
    /// Readable once the highlighters being built in the background are ready.
    warming: Option<UnixStream>,
    config: Config,
    /// The terminal's foreground and background, as far as it has answered.
    term_colors: (Option<crate::canvas::Rgb>, Option<crate::canvas::Rgb>),
    /// When to ask again for colours a new pane didn't answer at startup
    /// (Rex answers once the pane is attached).
    ask_colors: Vec<Instant>,
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn read_source(file: Option<&Path>) -> io::Result<(Source, String)> {
    match file {
        Some(p) if p != Path::new("-") => {
            let path = std::fs::canonicalize(p)?;
            let src = std::fs::read_to_string(&path)?;
            Ok((
                Source::File {
                    mtime: mtime(&path),
                    path,
                },
                src,
            ))
        }
        _ => Ok((Source::Stdin, io::read_to_string(io::stdin())?)),
    }
}

pub fn run(opts: Opts) -> io::Result<()> {
    let control = opts
        .follow
        .as_ref()
        .map(|t| (Control { target: t.clone() }, mtime(t)));
    let file = control
        .as_ref()
        .and_then(|(c, _)| c.read_target())
        .filter(|p| p.is_file())
        .or(opts.file.clone());
    let read = read_source(file.as_deref())?;
    // Highlighters build while the terminal answers its queries and fonts load.
    let doc = doc::parse(&read.1);
    let warming = highlight::warm(highlight::missing(&doc));
    let mut tty = Tty::open()?;
    tty.wake_on_signals();
    let replies = tty.query();
    let config = Config::load();
    let size = tty.settled_size(replies.cell);
    let mut v = Viewer::new(tty, size, replies, config, read, doc, control);
    v.warming = warming;
    if let (Some((c, _)), Some(block)) = (&v.control, own_block()) {
        c.register(&block);
    }
    v.rewatch();
    term::keep_panics();
    v.tty.enter()?;
    // The first paint waits briefly for highlighters; later ones recolour.
    if v.warming
        .as_ref()
        .is_some_and(|w| highlight::wait(w, WARM_WAIT))
    {
        v.warming = None;
    }
    v.relayout();
    if let Some(at) = opts.at {
        v.scroll = at.clamp(0.0, 1.0) * v.max_scroll();
    }
    v.announce();
    let result = v.event_loop();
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
        control: Option<(Control, Option<SystemTime>)>,
    ) -> Self {
        let (source, src) = read;
        let baseline = diff::sources(&src, &doc);
        let first_id = (std::process::id() & 0xffff) << 12 | 1;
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
            zoom: config.scale,
            animate: config.animate,
            reveal: None,
            scroll: 0.0,
            scrolled_down: true,
            tiles: Tiles::default(),
            pieces: Pieces::default(),
            ids: Ids::new(first_id + 2),
            laid: Laid {
                width: 0,
                base: 0.0,
            },
            relayout_at: None,
            status_row: 0,
            history: Vec::new(),
            focused: control.is_none(),
            done_reported: false,
            msg: None,
            control,
            resume: Resume::from_env(),
            resume_at: None,
            out: Vec::new(),
            dirty: true,
            outline: Outline::new(first_id, first_id + 1),
            baseline,
            changes: Changes::default(),
            watch: Watch::new(),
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
        (self.size.ch as f32 * 0.8 * self.zoom).max(6.0)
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
        }
    }

    /// Watches the document's directory and the control file's.
    fn rewatch(&mut self) {
        let doc = match &self.source {
            Source::File { path, .. } => path.parent().map(Path::to_path_buf),
            Source::Stdin => None,
        };
        let ctl = self
            .control
            .as_ref()
            .and_then(|(c, _)| c.target.parent().map(Path::to_path_buf));
        let dirs: Vec<&Path> = doc.iter().chain(&ctl).map(PathBuf::as_path).collect();
        self.watch.set(&dirs);
    }

    fn relayout(&mut self) {
        let anchor = self.layout.anchor(self.scroll);
        self.fonts.recycle(std::mem::take(&mut self.layout));
        self.tiles.retire();
        self.reveal = None;
        let dir = self.dir();
        let (base, width) = (self.base(), self.width());
        self.laid = Laid { width, base };
        self.layout = layout::layout(
            &self.doc,
            &mut self.fonts,
            &mut self.images,
            &dir,
            self.theme,
            width,
            base,
        );
        self.fonts.trim();
        self.layout
            .set_marks(&self.changes, self.theme.link, self.theme.alerts.caution);
        self.prune_scrollers();
        self.outline.generation += 1;
        self.outline.title = self.name();
        self.outline.sel = None;
        self.scroll = anchor
            .and_then(|a| self.layout.resolve(a))
            .unwrap_or(self.scroll)
            .clamp(0.0, self.max_scroll())
            .round();
        self.dirty = true;
    }

    fn resize(&mut self, size: Size) {
        let doc_h = self.doc_h();
        self.size = size;
        if self.doc_h() != doc_h {
            self.tiles.retire();
        }
        self.scroll = self.scroll.min(self.max_scroll());
        self.dirty = true;
        self.relayout_at = Some(Instant::now() + SETTLE);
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
            self.resume_at = Some(Instant::now() + Duration::from_secs(1));
        }
    }

    fn announce(&mut self) {
        let name = self.name();
        rex::title(&mut self.out, &name);
        rex::status(&mut self.out, "idle", &name);
        self.report_resume();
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
        if let Some((c, _)) = &self.control {
            argv.extend(["--follow".into(), c.target.display().to_string()]);
        }
        let cwd = std::env::current_dir().ok();
        r.set(&mut self.out, &argv, cwd.as_deref());
    }

    /// Places the visible part of each wide code block's image at its offset.
    fn place_scrollers(&mut self, dx: i32) {
        let (top, area) = (self.scroll as u32, self.area_h());
        let cell = (self.size.cw as u32, self.size.ch as u32);
        let width = self.width() as i32;
        let mut now = HashSet::new();
        for i in 0..self.layout.scrollers.len() {
            let s = &self.layout.scrollers[i];
            let (key, sy, sh, cw) = (s.key, s.y as u32, s.h as u32, s.content_w as i32);
            let vis_top = top.max(sy);
            let vis_bot = (top + area).min(sy + sh);
            let off = self.pieces.offset(key);
            let (by, bh, tw) = (s.bar_y as u32, s.bar as u32, s.thumb_w() as u32);
            let tx = s.x as i32 + dx + s.thumb_x(off) as i32;
            let (b_top, b_bot) = (top.max(by), (top + area).min(by + bh));
            let thumb = Piece::Thumb { w: tw };
            if b_bot > b_top && tx >= 0 && !self.pieces.refused(key, thumb) {
                let id = self.ensure_thumb(i);
                let src = [0, b_top - by, tw, b_bot - b_top];
                kitty::place(&mut self.out, id, 1, tx as u32, b_top - top, cell, src, 1);
                now.insert(id);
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
                    if self.pieces.refused(key, Piece::Text { row, col }) {
                        continue;
                    }
                    let id = self.ensure_scroller(i, row, col);
                    let c_left = col * CODE_W;
                    let (x_lo, x_hi) = (sx.max(c_left), (sx + w).min(c_left + CODE_W));
                    let src = [x_lo - c_left, y0 - c_top, x_hi - x_lo, y1 - y0];
                    let px = x0 + (x_lo - sx);
                    kitty::place(&mut self.out, id, 1, px, y0 - top, cell, src, 1);
                    now.insert(id);
                }
            }
        }
        self.pieces.show(&mut self.out, now);
    }

    fn ensure_scroller(&mut self, i: usize, row: u32, col: u32) -> u32 {
        let s = &self.layout.scrollers[i];
        let piece = Piece::Text { row, col };
        if let Some(id) = self.pieces.get(s.key, piece) {
            return id;
        }
        let (key, top, left) = (s.key, row * TILE, col * CODE_W);
        let w = CODE_W.min(s.content_w as u32 - left);
        let h = TILE.min(s.h as u32 - top);
        let mut canvas = Canvas::new(w, h, top as i32, None);
        self.layout
            .draw_scroller(i, &mut self.fonts, &mut canvas, left);
        let id = self.ids.alloc();
        kitty::transmit(&mut self.out, id, w, h, &canvas.data);
        self.pieces.insert(key, piece, id);
        id
    }

    /// Scroller `i`'s scrollbar thumb, kept with its text images.
    fn ensure_thumb(&mut self, i: usize) -> u32 {
        let s = &self.layout.scrollers[i];
        let (w, h) = (s.thumb_w() as u32, s.bar as u32);
        let (key, piece) = (s.key, Piece::Thumb { w });
        if let Some(id) = self.pieces.get(key, piece) {
            return id;
        }
        let mut canvas = Canvas::new(w, h, 0, None);
        s.draw_thumb(&mut canvas, 0.0, 0.0);
        let id = self.ids.alloc();
        kitty::transmit(&mut self.out, id, w, h, &canvas.data);
        self.pieces.insert(key, piece, id);
        id
    }

    /// Frees code-block images the current layout no longer has.
    fn prune_scrollers(&mut self) {
        let keys: HashSet<u64> = self.layout.scrollers.iter().map(|s| s.key).collect();
        self.pieces.prune(&mut self.out, &keys);
    }

    /// Moves wide code block `i` sideways by `by` pixels.
    fn scroll_code(&mut self, i: usize, by: f32) {
        let s = &self.layout.scrollers[i];
        let max = (s.content_w - s.w).max(0.0);
        let off = self.pieces.offset_mut(s.key);
        let new = (*off + by).clamp(0.0, max).round();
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

    fn upload(&mut self, tiles: &[u32]) {
        let (w, doc_h) = (self.laid.width, self.doc_h());
        let drawn: Vec<(u32, u32, Canvas)> = tiles
            .iter()
            .map(|&t| {
                let top = t * TILE;
                let h = TILE.min(doc_h - top);
                let mut canvas = Canvas::new(w, h, top as i32, self.theme.bg);
                self.layout.draw(&mut self.fonts, &mut canvas);
                (t, h, canvas)
            })
            .collect();
        let Some((first, rest)) = drawn.split_first() else {
            return;
        };
        let cache = &self.tiles;
        let pack = |(t, h, canvas): &(u32, u32, Canvas)| {
            let mut hasher = DefaultHasher::new();
            (w, h, &canvas.data).hash(&mut hasher);
            let hash = hasher.finish();
            let packed = (!cache.unchanged(*t, hash)).then(|| kitty::pack(&canvas.data));
            (hash, packed)
        };
        let packed = std::thread::scope(|s| {
            let workers: Vec<_> = rest
                .iter()
                .map(|tile| s.spawn(move || pack(tile)))
                .collect();
            let mut all = vec![pack(first)];
            all.extend(workers.into_iter().map(|worker| match worker.join() {
                Ok(done) => done,
                Err(panic) => std::panic::resume_unwind(panic),
            }));
            all
        });
        for ((t, h, canvas), (hash, packed)) in drawn.iter().zip(packed) {
            if self.tiles.reuse(*t, hash).is_some() {
                continue;
            }
            let id = self.ids.alloc();
            let packed = packed.unwrap_or_else(|| kitty::pack(&canvas.data));
            kitty::transmit_packed(&mut self.out, id, w, *h, &packed);
            self.tiles.insert(*t, id, hash);
        }
    }

    /// How far the current layout must move right to sit centred in the pane.
    fn shift(&self) -> i32 {
        let (col, left) = (self.layout.column, self.layout.left);
        ((self.width() as f32 - col) / 2.0).max(0.0).round() as i32 - left as i32
    }

    fn visible(&self) -> std::ops::RangeInclusive<u32> {
        let top = self.scroll as u32;
        top / TILE..=(top + self.area_h() - 1).min(self.doc_h() - 1) / TILE
    }

    fn frame(&mut self) {
        self.out.extend_from_slice(b"\x1b[?2026h");
        let started = Instant::now();
        let (top, area) = (self.scroll as u32, self.area_h());
        let cell = (self.size.cw as u32, self.size.ch as u32);
        // Tiles from a narrower or wider pane are shifted so the column stays put.
        let dx = self.shift();
        let (px, sx) = (dx.max(0) as u32, (-dx).max(0) as u32);
        let sw = self.laid.width.saturating_sub(sx).min(self.width() - px);
        let mut now = HashSet::new();
        let missing: Vec<u32> = (self.visible())
            .filter(|&t| !self.tiles.contains(t) && !self.tiles.refused(t))
            .collect();
        self.upload(&missing);
        for t in self.visible() {
            let Some(id) = self.tiles.get(t) else {
                continue;
            };
            let tile_top = t * TILE;
            let vis_top = top.max(tile_top);
            let vis_bot = (top + area).min(tile_top + TILE).min(self.doc_h());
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
            let mut n = 0;
            for s in segments {
                let w = match s.cut {
                    Some(cut) => ((cut - sx as f32).max(0.0) as u32).min(sw),
                    None => sw,
                };
                if w == 0 || s.bottom <= s.top {
                    continue;
                }
                n += 1;
                let src = [sx, s.top - tile_top, w, s.bottom - s.top];
                kitty::place(&mut self.out, id, n, px, s.top - top, cell, src, 0);
            }
            for p in n + 1..=self.tiles.set_parts(t, n) {
                kitty::unplace_part(&mut self.out, id, p);
            }
            now.insert(t);
        }
        self.tiles.show(&mut self.out, now);
        self.place_scrollers(dx);
        self.tiles.free_stale(&mut self.out);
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
            Some((m, at)) if at.elapsed() < Duration::from_secs(3) => m.clone(),
            _ => String::new(),
        };
        let left = format!(" {}", self.name());
        let n = self.changes.changed.len() + self.changes.deleted.len();
        let changed = match n {
            0 => String::new(),
            1 => "  1 change".into(),
            n => format!("  {n} changes"),
        };
        let right = format!("{msg}{changed}  {pct:>3}% ");
        let pad = cols.saturating_sub(left.chars().count() + right.chars().count());
        let line: String = format!("{left}{}{right}", " ".repeat(pad))
            .chars()
            .take(cols)
            .collect();
        // Never ED (2J) once images exist: in Rex it deletes the image data too.
        let rows = self.size.rows;
        if self.status_row != 0 && self.status_row != rows {
            let _ = write!(self.out, "\x1b[{};1H\x1b[2K", self.status_row);
        }
        self.status_row = rows;
        let _ = write!(self.out, "\x1b[{rows};1H\x1b[0;2m{line}\x1b[0m");
    }

    /// Uploads one tile near the viewport, or evicts far ones. Returns true if it did work.
    fn prefetch(&mut self, idle: bool) -> bool {
        let area = self.area_h();
        let n = self.doc_h().div_ceil(TILE);
        let (top, doc_h) = (self.scroll as u32, self.doc_h());
        let near = |d: u32| {
            (top.saturating_sub(d) / TILE)..=((top + area + d).min(doc_h - 1) / TILE).min(n - 1)
        };
        let far = near(area * 4);
        let evicted = self.tiles.evict(&mut self.out, &far);
        let want = near(area * 2);
        let missing = |t: &u32| !self.tiles.contains(*t) && !self.tiles.refused(*t);
        let below = (*self.visible().end()..=*want.end()).find(missing);
        let above = (*want.start()..*self.visible().start()).rev().find(missing);
        let next = if self.scrolled_down {
            below.or(above)
        } else {
            above.or(below)
        };
        let fetched = next.filter(|_| idle);
        if let Some(t) = fetched {
            self.upload(&[t]);
        }
        self.flush();
        evicted || fetched.is_some()
    }

    fn flush(&mut self) {
        if !self.out.is_empty() {
            let _ = self.tty.file.write_all(&self.out);
            let _ = self.tty.file.flush();
            self.out.clear();
        }
    }

    fn load(&mut self, path: &Path) -> io::Result<()> {
        let (source, src) = read_source(Some(path))?;
        self.source = source;
        self.src = src;
        self.doc = doc::parse(&self.src);
        self.warm();
        self.baseline = diff::sources(&self.src, &self.doc);
        self.changes = Changes::default();
        self.relayout();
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
        let Ok(src) = std::fs::read_to_string(&path) else {
            return;
        };
        if let Source::File { mtime: m, .. } = &mut self.source {
            *m = mtime(&path);
        }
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
        let old_rows = self.animate.then(|| self.layout.text_rows(None));
        self.src = src;
        self.doc = doc::parse(&self.src);
        self.warm();
        let after = diff::sources(&self.src, &self.doc);
        self.changes = diff::changes(&self.baseline, &after);
        self.relayout();
        if let Some(old) = old_rows {
            let fresh = diff::changes(&before, &after).changed;
            let new = self.layout.text_rows(Some(&fresh));
            self.reveal = Reveal::new(&old, &new, self.base() * 0.5);
        }
        let block = self
            .doc
            .blocks
            .iter()
            .rposition(|(start, _)| *start <= diff)
            .unwrap_or(0);
        if let Some(y) = self.layout.tops.get(block).copied() {
            let area = self.area_h() as f32;
            if y < self.scroll || y > self.scroll + area * 0.85 {
                self.set_scroll(y - area * 0.2);
            }
        }
        self.flash("updated");
        if !self.focused {
            let msg = format!("Updated {}", self.name());
            rex::status(&mut self.out, "done", &msg);
            self.done_reported = true;
        }
    }

    fn poll_files(&mut self) {
        if let Some((c, seen)) = &mut self.control {
            let m = mtime(&c.target);
            if m != *seen {
                *seen = m;
                let target = c.read_target();
                let current = match &self.source {
                    Source::File { path, .. } => Some(path.clone()),
                    Source::Stdin => None,
                };
                if let Some(t) = target.filter(|t| Some(t) != current.as_ref()) {
                    if self.load(&t).is_ok() {
                        self.history.clear();
                        if !self.focused {
                            let msg = format!("Showing {}", self.name());
                            rex::status(&mut self.out, "done", &msg);
                            self.done_reported = true;
                        }
                    }
                    return;
                }
            }
        }
        if let Source::File { path, mtime: m } = &self.source
            && mtime(path) != *m
        {
            self.reload();
        }
    }

    fn follow_link(&mut self, link: usize) {
        let Some(url) = self.doc.links.get(link).cloned() else {
            return;
        };
        if let Some(anchor) = url.strip_prefix('#') {
            match self.layout.anchors.get(anchor).copied() {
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
        let path = self.dir().join(file);
        if rex::is_markdown(&path) && path.is_file() {
            let back = match &self.source {
                Source::File { path, .. } => Some((path.clone(), self.scroll)),
                Source::Stdin => None,
            };
            if self.load(&path).is_ok() {
                self.history.extend(back);
                if let Some(y) = anchor.and_then(|a| self.layout.anchors.get(a).copied()) {
                    self.set_scroll(y - self.base());
                }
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
        outline::current(hs, &outline::entries(hs), self.scroll + self.base() * 2.0)
    }

    /// Scrolls so outline entry `e` sits just below the top.
    fn jump_heading(&mut self, e: usize) {
        let hs = &self.layout.headings;
        if let Some(&i) = outline::entries(hs).get(e) {
            let y = hs[i].y;
            self.set_scroll(y - self.base());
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
            self.tiles.retire();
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
        let n = outline::entries(&self.layout.headings).len();
        let sel = self.outline.sel.unwrap_or_else(|| self.current_heading());
        match k {
            Event::Char('j') | Event::Down | Event::Ctrl('n') => {
                self.outline.sel = Some((sel + 1).min(n.saturating_sub(1)))
            }
            Event::Char('k') | Event::Up | Event::Ctrl('p') => {
                self.outline.sel = Some(sel.saturating_sub(1))
            }
            Event::Char('\n') => {
                self.outline.open = false;
                self.outline.sel = None;
                self.jump_heading(sel);
            }
            Event::Esc | Event::Char('t') | Event::Char('q') => {
                self.outline.open = false;
                self.outline.sel = None;
            }
            _ => return false,
        }
        true
    }

    /// Returns false to quit.
    fn handle(&mut self, k: Event) -> bool {
        let line = (self.base() * 1.55 * 2.0).round();
        let page = self.area_h() as f32 * 0.9;
        let s = self.scroll;
        if self.outline.open && self.outline_key(&k) {
            return true;
        }
        match k {
            Event::Char('q') | Event::Ctrl('c') => return false,
            Event::Char('t') => {
                self.outline.open = true;
                self.outline.sel = Some(self.current_heading());
            }
            Event::Char('w') => {
                self.theme.full = !self.theme.full;
                self.relayout();
                self.flash(if self.theme.full {
                    "full width"
                } else {
                    "fixed width"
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
                let hover = self.outline.contains(px, py);
                let sel = if hover {
                    self.outline.row_at(px, py).or(self.outline.sel)
                } else if self.outline.open {
                    self.outline.sel
                } else {
                    None
                };
                if hover != self.outline.hover || sel != self.outline.sel {
                    self.outline.hover = hover;
                    self.outline.sel = sel;
                    self.dirty = true;
                }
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
            Event::Char('+') | Event::Char('=') => self.rezoom(self.zoom * 1.1),
            Event::Char('-') => self.rezoom(self.zoom / 1.1),
            Event::Char('0') => self.rezoom(1.0),
            Event::Char('h') | Event::Backspace => {
                if let Some((p, scroll)) = self.history.pop()
                    && self.load(&p).is_ok()
                {
                    self.set_scroll(scroll);
                }
            }
            Event::Click(x, y) => {
                let (px, py) = self.pane_px(x, y);
                if let Some(e) = self.outline.row_at(px, py) {
                    self.outline.open = false;
                    self.jump_heading(e);
                    return true;
                }
                if self.outline.contains(px, py) {
                    self.outline.open = !self.outline.open;
                    return true;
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
                self.focused = true;
                if self.done_reported {
                    self.done_reported = false;
                    let name = self.name();
                    rex::status(&mut self.out, "idle", &name);
                }
            }
            // Leaving the pane counts as having seen the page: later changes
            // are marked against this version.
            Event::FocusOut => {
                self.focused = false;
                self.outline.hover = false;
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
            Event::ImageGone(id) if self.pieces.lost(id, Instant::now()) => {}
            Event::ImageGone(id) => self.tiles.lost(id, Instant::now()),
            _ => {}
        }
        true
    }

    fn retheme(&mut self) {
        let (fg, bg) = self.term_colors;
        let theme = self.config.theme(fg, bg);
        if (theme.fg, theme.bg, theme.code_fg) != (self.theme.fg, self.theme.bg, self.theme.code_fg)
        {
            self.theme = theme;
            self.relayout();
        }
    }

    fn rezoom(&mut self, z: f32) {
        self.zoom = z.clamp(0.4, 4.0);
        self.relayout_at = Some(Instant::now());
        self.flash(format!("zoom {:.0}%", self.zoom * 100.0));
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
            if self.dirty {
                self.frame();
                self.dirty = false;
            }
            let idle = self.relayout_at.is_none() && !self.tty.wait(Duration::ZERO);
            let timeout = if self.prefetch(idle) {
                Duration::ZERO
            } else {
                let poll = if self.reveal.is_some() { FRAME } else { POLL };
                let next = [self.relayout_at, self.ask_colors.last().copied()];
                next.into_iter().flatten().fold(poll, |d, t| {
                    d.min(t.saturating_duration_since(Instant::now()))
                })
            };
            let warming = self.warming.as_ref().map(|w| w.as_fd());
            let (input, [watched, warmed]) =
                self.tty.wait_with(timeout, [self.watch.fd(), warming]);
            if term::terminated() {
                return Ok(());
            }
            if watched && self.watch.drain() {
                self.poll_files();
            }
            if warmed {
                self.warming = None;
                self.relayout();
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
                self.tty.read_some(&mut pending)?;
                for k in term::parse_events(&mut pending) {
                    let moved = matches!(k, Event::Move(..));
                    if !self.handle(k) {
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
            if last_poll.elapsed() >= POLL {
                last_poll = Instant::now();
                self.poll_files();
                if self
                    .msg
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(3))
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
        self.pieces.free_all(&mut self.out);
        self.outline.free(&mut self.out);
        rex::status_clear(&mut self.out);
        // A viewer ended by a signal (its pane or the server going away) keeps
        // its resume entry, as it did when the signal killed it outright.
        if let Some(r) = self.resume.as_ref().filter(|_| !term::terminated()) {
            r.clear(&mut self.out);
        }
        self.flush();
        if let (Some((c, _)), Some(block)) = (&self.control, own_block()) {
            c.unregister(&block);
        }
    }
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
    let theme = config.theme(None, None);
    let layout = layout::layout(
        &doc,
        &mut fonts,
        &mut ImageCache::new(),
        &dir,
        theme,
        width,
        28.0,
    );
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
    use std::collections::HashMap;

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
        let config = Config::parse("animate = false");
        let replies = Replies::default();
        let mut v = Viewer::new(Tty::fake(), size, replies, config, read, doc, None);
        v.relayout();
        v
    }

    fn fixed(src: &str, size: Size) -> Viewer {
        let doc = doc::parse(src);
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
    struct Placement {
        id: u32,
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

    fn placements(sent: &str) -> Vec<Placement> {
        let mut out = Vec::new();
        let mut parts = sent.split("\x1b_G");
        let mut before = parts.next().unwrap();
        for part in parts {
            if part.starts_with("a=p,") && part.contains(",x=") {
                let cursor = before.rsplit("\x1b[").next().unwrap();
                let (row, col) = cursor.trim_end_matches('H').split_once(';').unwrap();
                let f = fields(part.split("\x1b\\").next().unwrap());
                out.push(Placement {
                    id: f["i"] as u32,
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

    #[test]
    fn a_short_page_is_redrawn_to_the_height_of_a_taller_pane() {
        let mut v = viewer((Source::Stdin, "Short.".into()), pane(100, 30));
        v.frame();
        assert_eq!(sizes(&sent(&mut v)), [(1000, 512), (1000, 68)]);
        v.resize(pane(100, 40));
        v.frame();
        assert_eq!(sizes(&sent(&mut v)), [(1000, 268)]);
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
        let text: Vec<Placement> = placements(&moved)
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
    fn an_image_the_terminal_keeps_refusing_is_given_up_on() {
        let mut v = viewer((Source::Stdin, paragraphs(80).join("\n\n")), pane(100, 80));
        v.frame();
        let mut lost = transmits(&sent(&mut v))[0].id;
        for _ in 0..2 {
            assert!(v.handle(Event::ImageGone(lost)));
            v.frame();
            let again = transmits(&sent(&mut v));
            assert_eq!(again.len(), 1);
            lost = again[0].id;
        }
        assert!(v.handle(Event::ImageGone(lost)));
        v.frame();
        let after = sent(&mut v);
        assert_eq!(transmits(&after), []);
        assert_eq!(placements(&after).len(), 3);
    }

    #[test]
    fn prefetch_waits_for_idle_and_fetches_the_way_the_page_is_moving() {
        let mut v = viewer((Source::Stdin, paragraphs(400).join("\n\n")), pane(100, 30));
        v.set_scroll(6000.0);
        v.frame();
        assert_eq!(*v.visible().start(), 11);
        assert_eq!(*v.visible().end(), 12);
        sent(&mut v);
        assert!(!v.prefetch(false));
        assert_eq!(transmits(&sent(&mut v)), []);
        assert!(v.prefetch(true));
        assert!(v.tiles.contains(13) && !v.tiles.contains(10));
        v.set_scroll(5990.0);
        assert!(v.prefetch(true));
        assert!(v.tiles.contains(10) && !v.tiles.contains(14));
        assert_eq!(transmits(&sent(&mut v)).len(), 2);
    }

    #[test]
    fn tiles_uploaded_together_match_tiles_uploaded_one_at_a_time() {
        let src = paragraphs(80).join("\n\n");
        let mut together = viewer((Source::Stdin, src.clone()), pane(100, 80));
        let mut apart = viewer((Source::Stdin, src), pane(100, 80));
        let visible: Vec<u32> = together.visible().collect();
        assert_eq!(visible, [0, 1, 2, 3]);
        together.upload(&visible);
        for t in &visible {
            apart.upload(&[*t]);
        }
        assert!(together.out == apart.out);
        let sent = String::from_utf8_lossy(&together.out).into_owned();
        let sent: Vec<Option<u32>> = transmits(&sent).iter().map(|t| Some(t.id)).collect();
        let live: Vec<Option<u32>> = visible.iter().map(|t| together.tiles.get(*t)).collect();
        assert_eq!(sent.len(), 4);
        assert_eq!(live, sent);
    }

    #[test]
    fn zoom_presses_handled_together_lay_out_once() {
        let mut v = viewer((Source::Stdin, paragraphs(40).join("\n\n")), pane(100, 30));
        let (layouts, base) = (v.outline.generation, v.laid.base);
        for _ in 0..3 {
            assert!(v.handle(Event::Char('+')));
        }
        assert_eq!((v.outline.generation, v.laid.base), (layouts, base));
        v.settle();
        assert_eq!(v.outline.generation, layouts + 1);
        assert!(v.laid.base == v.base() && v.laid.base > base * 1.3);
        for _ in 0..2 {
            assert!(v.handle(Event::Char('0')));
            v.settle();
            assert_eq!((v.outline.generation, v.laid.base), (layouts + 2, base));
        }
    }

    #[test]
    fn a_relayout_with_the_same_pixels_uploads_nothing() {
        let mut v = viewer((Source::Stdin, paragraphs(80).join("\n\n")), pane(100, 80));
        v.frame();
        let first = sent(&mut v);
        assert_eq!(transmits(&first).len(), 4);
        v.relayout();
        v.frame();
        let again = sent(&mut v);
        assert_eq!(transmits(&again), []);
        assert_eq!(placements(&again), placements(&first));
    }

    #[test]
    fn an_edit_uploads_only_the_tile_it_touches() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-tile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        let mut paras = paragraphs(80);
        std::fs::write(&path, paras.join("\n\n")).unwrap();
        let mut v = viewer(read_source(Some(&path)).unwrap(), pane(100, 80));
        v.frame();
        let first = transmits(&sent(&mut v));
        let block = (0..80)
            .find(|&i| v.layout.block_top(i).unwrap() > 512.0 + 40.0)
            .unwrap();
        assert!(v.layout.block_top(block + 1).unwrap() < 1024.0);
        paras[block] = format!("Paragraph {block}!");
        std::fs::write(&path, paras.join("\n\n")).unwrap();
        v.reload();
        v.frame();
        let after = sent(&mut v);
        let sizes = |t: &[Transmit]| t.iter().map(|t| (t.w, t.h)).collect::<Vec<_>>();
        assert_eq!(sizes(&transmits(&after)), [(1000, 512)]);
        let kept: Vec<u32> = placements(&after).iter().map(|p| p.id).collect();
        assert_eq!(kept[0], first[0].id);
        assert_ne!(kept[1], first[1].id);
        assert_eq!(kept[2..], [first[2].id, first[3].id]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_resized_pane_keeps_the_column_centred_before_it_relayouts() {
        let mut v = fixed(&paragraphs(80).join("\n\n"), pane(200, 30));
        v.frame();
        let wide = placements(&sent(&mut v));
        assert_eq!((wide[0].col, wide[0].src), (1, [0, 0, 2000, 512]));
        v.resize(pane(150, 30));
        v.frame();
        let narrow = placements(&sent(&mut v));
        assert_eq!((narrow[0].col, narrow[0].src), (1, [250, 0, 1500, 512]));
        assert_eq!(narrow[0].id, wide[0].id);
        v.resize(pane(240, 30));
        v.frame();
        let wider = placements(&sent(&mut v));
        assert_eq!((wider[0].col, wider[0].src), (21, [0, 0, 2000, 512]));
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
        assert!(v.handle(Event::Char('w')));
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
}
