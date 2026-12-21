use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, FeatureTag, FontFeatures, FontSystem, Metrics,
    PhysicalGlyph, Renderer, Shaping, Style, SwashCache, UnderlineStyle, Weight, Wrap, fontdb,
    render_decoration,
};
use image::RgbaImage;
use pulldown_cmark::{Alignment, BlockQuoteKind, HeadingLevel};

use crate::canvas::{Canvas, Rgb, Rgba, luma, opaque};
use crate::doc::{Block, Doc, Row, Span, SpanStyle, local_path, slug};
use crate::highlight::{self, Lang};
use crate::theme::{Measure, Theme};

pub struct Fonts {
    pub fs: FontSystem,
    pub cache: SwashCache,
    spare: HashMap<u64, Vec<Buffer>>,
    reused: bool,
}

impl Fonts {
    /// Bundled fonts (Inter, JetBrains Mono, Noto Color Emoji) when
    /// available, else the system's. Naming a family that isn't bundled, or
    /// `REX_MARKDOWN_SYSTEM_FONTS=1`, adds system fonts. Headings use
    /// `heading`, else the body family.
    pub fn load(sans: Option<&str>, mono: Option<&str>, heading: Option<&str>) -> Self {
        let mut db = fontdb::Database::new();
        let dir = std::env::var_os("REX_MARKDOWN_FONTS")
            .map(PathBuf::from)
            .or_else(|| option_env!("REX_MARKDOWN_FONTS").map(PathBuf::from))
            .filter(|d| d.is_dir());
        let bundled = dir.is_some();
        if let Some(dir) = dir {
            db.load_fonts_dir(dir);
        }
        let has = |db: &fontdb::Database, name: &str| {
            db.faces()
                .any(|f| f.families.iter().any(|(n, _)| n == name))
        };
        let missing = [sans, mono, heading]
            .into_iter()
            .flatten()
            .any(|n| !has(&db, n));
        if !bundled || missing || std::env::var_os("REX_MARKDOWN_SYSTEM_FONTS").is_some() {
            db.load_system_fonts();
        }
        let (def_body, def_mono) = if bundled {
            ("Inter", "JetBrains Mono")
        } else {
            ("DejaVu Sans", "DejaVu Sans Mono")
        };
        db.set_sans_serif_family(sans.unwrap_or(def_body));
        db.set_serif_family(heading.or(sans).unwrap_or(def_body));
        db.set_monospace_family(mono.unwrap_or(def_mono));
        let locale = std::env::var("LANG")
            .ok()
            .and_then(|l| l.split('.').next().map(|s| s.replace('_', "-")))
            .filter(|l| !l.is_empty() && l != "C" && l != "POSIX")
            .unwrap_or_else(|| "en-US".into());
        Fonts {
            fs: FontSystem::new_with_locale_and_db(locale, db),
            cache: SwashCache::new(),
            spare: HashMap::new(),
            reused: false,
        }
    }

    pub fn recycle(&mut self, old: Layout) {
        let placed = old.items.into_iter().filter_map(|p| match p.item {
            Item::Text { buf, .. } => Some(buf),
            _ => None,
        });
        for text in placed.chain(old.scrollers.into_iter().map(|s| s.buf)) {
            self.spare.entry(text.key).or_default().push(text.buf);
        }
    }

    pub fn trim(&mut self) {
        if !std::mem::take(&mut self.reused) {
            self.fs.shape_run_cache.trim(1);
        }
    }
}

struct Shaped {
    key: u64,
    buf: Buffer,
}

impl Deref for Shaped {
    type Target = Buffer;

    fn deref(&self) -> &Buffer {
        &self.buf
    }
}

impl DerefMut for Shaped {
    fn deref_mut(&mut self) -> &mut Buffer {
        &mut self.buf
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq)]
struct Stamp {
    modified: SystemTime,
    len: u64,
}

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Stamp {
            modified: meta.modified().ok()?,
            len: meta.len(),
        })
    }
}

struct Loaded<T> {
    picture: T,
    stamp: Stamp,
}

struct Cached<T> {
    seen: Option<Stamp>,
    loaded: Option<Loaded<T>>,
    used: bool,
}

impl<T> Default for Cached<T> {
    fn default() -> Self {
        Cached {
            seen: None,
            loaded: None,
            used: false,
        }
    }
}

impl<T> Cached<T> {
    fn refresh(&mut self, path: &Path, load: impl FnOnce() -> Option<T>) -> Option<&mut Loaded<T>> {
        self.used = true;
        let now = Stamp::of(path);
        if now != self.seen {
            self.seen = now;
            match now {
                None => self.loaded = None,
                Some(stamp) => {
                    if let Some(picture) = load() {
                        self.loaded = Some(Loaded { picture, stamp });
                    }
                }
            }
        }
        self.loaded.as_mut()
    }

    fn stale(&self, path: &Path) -> bool {
        self.used && Stamp::of(path) != self.seen
    }
}

/// Decoded images by path.
#[derive(Default)]
pub struct ImageCache {
    raster: HashMap<PathBuf, Cached<Raster>>,
    svg: HashMap<PathBuf, Cached<Svg>>,
    /// The viewer's fonts, for SVG text; copied when the first SVG loads.
    fonts: Option<Arc<SvgFonts>>,
}

impl ImageCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stale(&self) -> bool {
        self.raster.iter().any(|(path, image)| image.stale(path))
            || self.svg.iter().any(|(path, image)| image.stale(path))
    }

    fn forget_use(&mut self) {
        self.raster
            .values_mut()
            .for_each(|image| image.used = false);
        self.svg.values_mut().for_each(|image| image.used = false);
    }
}

/// CSS pixel size an SVG's units assume for body text; SVGs scale by the
/// body size over this, so they follow zoom and the display's density.
const SVG_BODY: f32 = 16.0;
/// Tallest an SVG is drawn, in pixels.
const SVG_MAX_H: f32 = 16384.0;

/// usvg's font database: a newer fontdb than cosmic-text's, so a distinct type.
type SvgFonts = resvg::usvg::fontdb::Database;

/// The fonts of `db` and its generic families, loaded into usvg's database.
fn svg_fonts(db: &fontdb::Database) -> SvgFonts {
    use resvg::usvg::fontdb as svg;
    type Data = Arc<dyn AsRef<[u8]> + Send + Sync>;
    let mut out = SvgFonts::new();
    let (mut files, mut blobs) = (HashSet::new(), HashSet::new());
    for face in db.faces() {
        let data: Data = match &face.source {
            fontdb::Source::File(path) => {
                if !files.insert(path.clone()) {
                    continue;
                }
                match std::fs::read(path) {
                    Ok(bytes) => Arc::new(bytes),
                    Err(_) => continue,
                }
            }
            fontdb::Source::Binary(data) | fontdb::Source::SharedFile(_, data) => {
                if !blobs.insert(Arc::as_ptr(data).cast::<u8>()) {
                    continue;
                }
                data.clone()
            }
        };
        out.load_font_source(svg::Source::Binary(data));
    }
    out.set_sans_serif_family(db.family_name(&fontdb::Family::SansSerif));
    out.set_serif_family(db.family_name(&fontdb::Family::Serif));
    out.set_monospace_family(db.family_name(&fontdb::Family::Monospace));
    out
}

fn downscale(img: &RgbaImage, w: u32) -> Arc<RgbaImage> {
    let w = w.max(1);
    let h = (img.height() as f32 * w as f32 / img.width() as f32)
        .round()
        .max(1.0) as u32;
    let filter = image::imageops::FilterType::Triangle;
    Arc::new(image::imageops::resize(img, w, h, filter))
}

struct Raster {
    full: Arc<RgbaImage>,
    fitted: Option<Arc<RgbaImage>>,
}

impl Raster {
    fn load(path: &Path) -> Option<Self> {
        let full = Arc::new(image::open(path).ok()?.to_rgba8());
        Some(Raster { full, fitted: None })
    }

    fn fit(&mut self, max_w: f32) -> Arc<RgbaImage> {
        if self.full.width() as f32 <= max_w {
            return self.full.clone();
        }
        let w = max_w as u32;
        match &self.fitted {
            Some(img) if img.width() == w => img.clone(),
            _ => self.fitted.insert(downscale(&self.full, w)).clone(),
        }
    }
}

/// A parsed SVG and its last rasterization, kept while the size holds.
struct Svg {
    tree: resvg::usvg::Tree,
    drawn: Option<Arc<RgbaImage>>,
}

impl Svg {
    fn load(path: &Path, fonts: &Arc<SvgFonts>) -> Option<Self> {
        use resvg::usvg;
        let data = std::fs::read(path).ok()?;
        let opt = usvg::Options {
            resources_dir: path.parent().map(Path::to_path_buf),
            font_family: "sans-serif".into(),
            ..Default::default()
        };
        let fonts = fonts.clone();
        let font = usvg::FontdbResolver::new(move || fonts);
        let resolvers = usvg::Resolvers {
            font: &font,
            ..Default::default()
        };
        let tree = usvg::Tree::from_data(&data, &opt, &resolvers).ok()?;
        Some(Svg { tree, drawn: None })
    }

    /// Rasterized at `scale`, or smaller to fit `max_w`.
    fn draw(&mut self, scale: f32, max_w: f32) -> Option<Arc<RgbaImage>> {
        use resvg::tiny_skia::{Pixmap, Transform};
        let size = self.tree.size();
        let scale = scale
            .min(max_w / size.width())
            .min(SVG_MAX_H / size.height());
        let w = (size.width() * scale).round().max(1.0) as u32;
        let h = (size.height() * scale).round().max(1.0) as u32;
        if let Some(img) = self.drawn.as_ref().filter(|i| i.dimensions() == (w, h)) {
            return Some(img.clone());
        }
        let mut pixmap = Pixmap::new(w, h)?;
        let fit = Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
        resvg::render(&self.tree, fit, &mut pixmap.as_mut());
        let rgba = pixmap
            .pixels()
            .iter()
            .flat_map(|p| {
                let c = p.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect();
        let img = Arc::new(RgbaImage::from_raw(w, h, rgba)?);
        self.drawn = Some(img.clone());
        Some(img)
    }
}

fn is_svg(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

enum Item {
    Text {
        x: f32,
        y: f32,
        buf: Shaped,
        color: Rgb,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        color: Rgba,
    },
    Stroke {
        x: f32,
        y: f32,
        s: f32,
        r: f32,
        t: f32,
        color: Rgba,
    },
    Line {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        t: f32,
        color: Rgba,
    },
    Image {
        x: i32,
        y: i32,
        img: Arc<RgbaImage>,
        src: u64,
    },
}

fn hashed(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl Item {
    fn hash(&self, hasher: &mut DefaultHasher) {
        let bits = f32::to_bits;
        match self {
            Item::Text { x, y, buf, color } => {
                let (metrics, (width, _)) = (buf.metrics(), buf.size());
                let size = [metrics.font_size, metrics.line_height].map(bits);
                (
                    0u8,
                    [*x, *y].map(bits),
                    buf.key,
                    size,
                    width.map(bits),
                    color,
                )
                    .hash(hasher);
            }
            Item::Rect {
                x,
                y,
                w,
                h,
                r,
                color,
            } => (1u8, [*x, *y, *w, *h, *r].map(bits), color).hash(hasher),
            Item::Stroke {
                x,
                y,
                s,
                r,
                t,
                color,
            } => (2u8, [*x, *y, *s, *r, *t].map(bits), color).hash(hasher),
            Item::Line {
                x0,
                y0,
                x1,
                y1,
                t,
                color,
            } => (3u8, [*x0, *y0, *x1, *y1, *t].map(bits), color).hash(hasher),
            Item::Image { x, y, img, src } => {
                (4u8, x, y, src, img.dimensions()).hash(hasher);
            }
        }
    }
}

struct Placed {
    origin: f32,
    top: f32,
    bottom: f32,
    item: Item,
}

struct Extent {
    top: f32,
    h: f32,
    left: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    column: f32,
    left: f32,
    wide: f32,
    wide_left: f32,
}

pub struct Heading {
    pub level: HeadingLevel,
    pub text: String,
    pub y: f32,
}

/// One laid-out line of text: its box, its text, and where each glyph
/// (by byte offset into `text`) starts.
#[derive(Debug, PartialEq)]
pub struct TextRow {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
    pub text: String,
    pub glyphs: Vec<(usize, f32)>,
}

/// A fenced or indented code block: its box and its text, for copying.
pub struct CodeBlock {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub text: String,
}

/// A code block wider than its box. Its text is drawn into its own image and
/// shown through the `w`-wide window at (`x`, `y`), scrolled sideways.
pub struct Scroller {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub content_w: f32,
    pub text: u64,
    /// Identifies the rendered pixels: text, colours and size.
    pub key: u64,
    /// Top and thickness of the scrollbar track below the text.
    pub bar_y: f32,
    pub bar: f32,
    buf: Shaped,
    color: Rgb,
}

impl Scroller {
    pub fn clamp(&self, off: f32) -> f32 {
        off.clamp(0.0, (self.content_w - self.w).max(0.0)).round()
    }

    /// Thumb width: the window's share of the content, at least 4 bar heights.
    pub fn thumb_w(&self) -> f32 {
        (self.w * self.w / self.content_w)
            .max(self.bar * 4.0)
            .round()
    }

    /// Thumb x within the track at sideways offset `off`.
    pub fn thumb_x(&self, off: f32) -> f32 {
        let max = (self.content_w - self.w).max(1.0);
        ((off / max).clamp(0.0, 1.0) * (self.w - self.thumb_w())).round()
    }

    pub fn draw_thumb(&self, canvas: &mut Canvas, x: f32, y: f32) {
        let c = self.color;
        let (w, h) = (self.thumb_w(), self.bar);
        canvas.round_rect(x, y, w, h, h / 2.0, [c[0], c[1], c[2], 96]);
    }
}

/// Top-level blocks that changed since a baseline, by index into `Doc::blocks`.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Changes {
    pub changed: Vec<usize>,
    /// Blocks were removed just before these indices (`len` means at the end).
    pub deleted: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    block: usize,
    frac: f32,
}

pub struct Hit {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub link: usize,
}

#[derive(Default)]
pub struct Layout {
    pub height: f32,
    /// y of each top-level block, parallel to `Doc::blocks`.
    pub tops: Vec<f32>,
    pub cuts: Vec<f32>,
    pub anchors: HashMap<String, f32>,
    pub hits: Vec<Hit>,
    items: Vec<Placed>,
    pub headings: Vec<Heading>,
    pub codes: Vec<CodeBlock>,
    pub scrollers: Vec<Scroller>,
    /// Top, bottom and left edge of each top-level block.
    extents: Vec<Extent>,
    /// Change markers, drawn over `items`; replaced without a relayout.
    marks: Vec<Placed>,
    /// Text column width and left edge, the breakout width, and the widest
    /// any block asked to break out to.
    pub column: f32,
    pub left: f32,
    wide: f32,
    need: f32,
    /// Body size after normalising to the face.
    base: f32,
}

/// Inline and block code x-height relative to the body x-height.
const CODE_XH: f32 = 0.94;
/// Body x-height (per em) that the base size is tuned for: Inter's. Faces
/// with a smaller eye are set larger to read at the same size.
const REF_XH: f32 = 0.546;
const CODE_LINE: f32 = 1.35;
// Vertical rhythm, in multiples of the body size. A heading sits about three
// times closer to its section than to the one before; list items sit closer than
// paragraphs.
const PARA_GAP: f32 = 0.7;
const ITEM_GAP: f32 = 0.12;
const ITEM_BLOCK_GAP: f32 = 0.35;
const QUOTE_GAP: f32 = 0.6;
const H12_ABOVE: f32 = 1.7;
const H3_ABOVE: f32 = 1.3;
const H1_BELOW: f32 = 0.9;
const H2_BELOW: f32 = 0.55;
const H3_BELOW: f32 = 0.4;
/// Heading sizes, H1..H6, in multiples of the body size.
const HEADING_SCALE: [f32; 6] = [1.95, 1.45, 1.2, 1.0, 0.9, 0.9];
const META_CODE: usize = 1;
/// Padding inside an inline-code chip (U+202F NARROW NO-BREAK SPACE).
const CHIP_PAD: &str = "\u{202f}";
const META_LINK: usize = 2;
/// Code and tables may break out of the measure up to this many times its width.
const BREAKOUT: f32 = 1.45;

struct Ctx<'a> {
    fs: &'a mut FontSystem,
    spare: &'a mut HashMap<u64, Vec<Buffer>>,
    reused: &'a mut bool,
    images: &'a mut ImageCache,
    dir: &'a Path,
    theme: Theme,
    base: f32,
    /// Light text on a dark page gets a little more leading and tracking.
    dark: bool,
    /// Left edge and width code and tables may widen into; top level only.
    wide: Option<(f32, f32)>,
    /// Offset from a body line's top to its baseline.
    baseline: f32,
    /// Leftmost x the current top-level block reached (wide blocks break out).
    min_x: f32,
    origin: f32,
    /// Body x-height and cap height, per em.
    xh: f32,
    cap: f32,
    code_scale: f32,
    depth: usize,
    out: Layout,
}

fn color(c: Rgb) -> Color {
    Color::rgb(c[0], c[1], c[2])
}

pub fn buf_height(buf: &Buffer) -> f32 {
    buf.layout_runs()
        .last()
        .map(|r| r.line_top + r.line_height)
        .unwrap_or(0.0)
}

pub fn buf_width(buf: &Buffer) -> f32 {
    buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
}

#[derive(Clone, Copy)]
struct TextStyle {
    size: f32,
    line: f32,
    weight: Weight,
    mono: bool,
    /// Set in the heading family.
    heading: bool,
    color: Rgb,
    /// Letter spacing in em.
    track: f32,
    /// Tabular figures, for numbers that line up.
    tnum: bool,
}

/// Inter wants tighter tracking as it grows: about -0.02em at display sizes.
fn display_tracking(scale: f32) -> f32 {
    -0.025 * (scale - 1.0).clamp(0.0, 1.0)
}

/// x-height and cap height, per em, of the face that set the first glyph.
fn face_metrics(fs: &mut FontSystem, buf: &Buffer) -> Option<(f32, f32)> {
    let g = buf.layout_runs().next()?.glyphs.first()?;
    let font = fs.get_font(g.font_id, g.font_weight)?;
    let m = font.as_swash().metrics(&[]);
    let em = m.units_per_em as f32;
    (m.x_height > 0.0 && m.cap_height > 0.0).then(|| (m.x_height / em, m.cap_height / em))
}

fn line_count(buf: &Buffer) -> usize {
    buf.layout_runs().count()
}

/// Words on the last line, to catch a lone word left on its own.
fn last_line_words(buf: &Buffer) -> usize {
    let Some(run) = buf.layout_runs().last() else {
        return 0;
    };
    let (Some(a), Some(b)) = (run.glyphs.first(), run.glyphs.last()) else {
        return 0;
    };
    let (lo, hi) = (a.start.min(b.start), a.end.max(b.end));
    run.text
        .get(lo..hi)
        .map_or(0, |t| t.split_whitespace().count())
}

impl<'a> Ctx<'a> {
    fn push(&mut self, top: f32, bottom: f32, item: Item) {
        let origin = self.origin;
        let placed = Placed {
            origin,
            top,
            bottom,
            item,
        };
        self.out.items.push(placed);
    }

    fn shape(
        &mut self,
        spans: &[Span],
        st: TextStyle,
        w: Option<f32>,
        align: Option<Align>,
    ) -> Shaped {
        let metrics = Metrics::new(st.size, (st.size * st.line).round());
        let family = if st.mono {
            Family::Monospace
        } else if st.heading {
            Family::Serif
        } else {
            Family::SansSerif
        };
        let mut features = FontFeatures::new();
        if st.tnum {
            features.enable(FeatureTag::new(b"tnum"));
        }
        let defaults = Attrs::new()
            .family(family)
            .weight(st.weight)
            .color(color(st.color))
            .letter_spacing(if st.mono { 0.0 } else { st.track })
            .font_features(features);
        let theme = self.theme;
        let [lr, lg, lb] = theme.link;
        let underline = Color::rgba(lr, lg, lb, 110);
        let mut pieces = Vec::with_capacity(spans.len());
        for s in spans {
            let mut a = defaults.clone();
            if s.style.bold {
                a = a.weight(Weight::BOLD);
            }
            if s.style.italic {
                a = a.style(Style::Italic);
            }
            if s.style.strike {
                a = a.strikethrough();
            }
            if s.style.code {
                a = a
                    .family(Family::Monospace)
                    .letter_spacing(0.0)
                    .metrics(Metrics::new(st.size * self.code_scale, metrics.line_height))
                    .color(color(theme.code_fg))
                    .metadata(META_CODE);
            }
            if let Some(c) = s.style.color {
                a = a.color(color(c));
            }
            if let Some(l) = s.style.link {
                a = a
                    .color(color(theme.link))
                    .underline(UnderlineStyle::Single)
                    .underline_color(underline)
                    .metadata(META_LINK + l);
            }
            if s.style.code {
                // The chip's padding: narrow no-break spaces inside the span,
                // so the word spaces either side stay clear of it.
                let pad = a.clone().family(family).metrics(metrics);
                pieces.push((CHIP_PAD, pad.clone()));
                pieces.push((s.text.as_str(), a));
                pieces.push((CHIP_PAD, pad));
            } else {
                pieces.push((s.text.as_str(), a));
            }
        }
        let mut hasher = DefaultHasher::new();
        align.map(|a| std::mem::discriminant(&a)).hash(&mut hasher);
        defaults.hash(&mut hasher);
        pieces.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(mut buf) = self.spare.get_mut(&key).and_then(Vec::pop) {
            *self.reused = true;
            buf.set_metrics_and_size(metrics, w, None);
            buf.shape_until_scroll(self.fs, false);
            return Shaped { key, buf };
        }
        let mut buf = Buffer::new(self.fs, metrics);
        buf.set_size(w, None);
        buf.set_wrap(Wrap::WordOrGlyph);
        buf.set_tab_width(4);
        buf.set_rich_text(pieces, &defaults, Shaping::Advanced, align);
        buf.shape_until_scroll(self.fs, false);
        Shaped { key, buf }
    }

    /// Places a shaped buffer, adding inline-code backgrounds and link hit boxes.
    fn place(&mut self, buf: Shaped, x: f32, y: f32, color: Rgb) -> f32 {
        let h = buf_height(&buf);
        let pad = self.base * 0.18;
        let mut rects = Vec::new();
        for run in buf.layout_runs() {
            let mut seg: Option<(usize, f32, f32)> = None;
            let glyphs = run.glyphs.iter().map(|g| (g.metadata, g.x, g.x + g.w));
            for (meta, x0, x1) in glyphs.chain(std::iter::once((0, 0.0, 0.0))) {
                match &mut seg {
                    Some((m, _, e)) if *m == meta => *e = e.max(x1),
                    _ => {
                        if let Some(s) = seg.take() {
                            rects.push((s, run.line_top, run.line_height));
                        }
                        if meta != 0 {
                            seg = Some((meta, x0, x1));
                        }
                    }
                }
            }
        }
        for ((meta, x0, x1), top, lh) in rects {
            let (ry, rh) = (y + top + lh * 0.12, lh * 0.76);
            if meta == META_CODE {
                let item = Item::Rect {
                    x: x + x0,
                    y: ry,
                    w: x1 - x0,
                    h: rh,
                    r: pad * 1.5,
                    color: self.theme.code_bg,
                };
                self.push(ry, ry + rh, item);
            } else {
                let hit = Hit {
                    x: x + x0,
                    y: self.origin + y + top,
                    w: x1 - x0,
                    h: lh,
                    link: meta - META_LINK,
                };
                self.out.hits.push(hit);
            }
        }
        self.push(y, y + h, Item::Text { x, y, buf, color });
        h
    }

    /// Body text, re-wrapped slightly narrower when that saves a lone last word.
    fn text(&mut self, spans: &[Span], x: f32, y: f32, w: f32, st: TextStyle) -> f32 {
        let mut buf = self.shape(spans, st, Some(w), None);
        let lines = line_count(&buf);
        if lines >= 2 && last_line_words(&buf) == 1 {
            for f in [0.96, 0.92] {
                buf.set_size(Some(w * f), None);
                buf.shape_until_scroll(self.fs, false);
                if line_count(&buf) == lines && last_line_words(&buf) >= 2 {
                    return self.place(buf, x, y, st.color);
                }
            }
            buf.set_size(Some(w), None);
            buf.shape_until_scroll(self.fs, false);
        }
        self.place(buf, x, y, st.color)
    }

    /// Headings wrap to even lines instead of a full line and a stub.
    fn balanced(&mut self, spans: &[Span], x: f32, y: f32, w: f32, st: TextStyle) -> f32 {
        let mut buf = self.shape(spans, st, Some(w), None);
        let lines = line_count(&buf);
        if lines >= 2 {
            let (mut lo, mut hi) = (w * 0.4, w);
            for _ in 0..8 {
                let mid = (lo + hi) / 2.0;
                buf.set_size(Some(mid), None);
                buf.shape_until_scroll(self.fs, false);
                if line_count(&buf) > lines {
                    lo = mid
                } else {
                    hi = mid
                }
            }
            buf.set_size(Some(hi.ceil()), None);
            buf.shape_until_scroll(self.fs, false);
        }
        self.place(buf, x, y, st.color)
    }

    /// A vertical gap of `k` body sizes, scaled by the density setting.
    fn sp(&self, k: f32) -> f32 {
        self.base * k / self.theme.density
    }

    /// Line height with its leading (the part above 1.0) scaled by density.
    fn lead(&self, l: f32) -> f32 {
        1.0 + (l - 1.0) / self.theme.density
    }

    fn line(&self) -> f32 {
        self.lead(if self.dark { 1.48 } else { 1.44 })
    }

    fn body(&self, color: Rgb) -> TextStyle {
        TextStyle {
            size: self.base,
            line: self.line(),
            weight: Weight::NORMAL,
            mono: false,
            heading: false,
            color,
            track: if self.dark { 0.006 } else { 0.0 },
            tnum: false,
        }
    }

    /// The vertical centre of a body line's x-height (or cap height), from its top.
    fn mid(&self, caps: bool) -> f32 {
        self.baseline - self.base * if caps { self.cap } else { self.xh } / 2.0
    }

    fn blocks(&mut self, blocks: &[Block], x: f32, y: f32, w: f32, fg: Rgb, gap: f32) -> f32 {
        let wide = self.wide.take();
        let mut y = y;
        for (i, b) in blocks.iter().enumerate() {
            if i > 0 {
                y += match b {
                    Block::List(..) if gap == self.sp(ITEM_BLOCK_GAP) => self.sp(ITEM_GAP),
                    _ => self.gap(&blocks[i - 1], b, gap),
                };
            }
            y = self.block(b, x, y, w, fg);
        }
        self.wide = wide;
        y
    }

    /// The space between `prev` and `b`, `gap` unless a heading is involved.
    fn gap(&self, prev: &Block, b: &Block, gap: f32) -> f32 {
        match (prev, b) {
            (Block::Heading(HeadingLevel::H1, _), Block::Heading(..)) => self.sp(H3_ABOVE),
            (Block::Heading(HeadingLevel::H1, _), _) => self.sp(H1_BELOW),
            (Block::Heading(HeadingLevel::H2, _), _) => self.sp(H2_BELOW),
            (Block::Heading(..), _) => self.sp(H3_BELOW),
            (_, Block::Heading(l, _)) if *l <= HeadingLevel::H2 => self.sp(H12_ABOVE),
            (_, Block::Heading(..)) => self.sp(H3_ABOVE),
            _ => gap,
        }
    }

    fn block(&mut self, b: &Block, x: f32, y: f32, w: f32, fg: Rgb) -> f32 {
        let base = self.base;
        match b {
            Block::Heading(level, spans) => {
                let scale = HEADING_SCALE[*level as usize - 1];
                let st = TextStyle {
                    size: base * scale,
                    line: self.lead(match level {
                        HeadingLevel::H1 => 1.15,
                        HeadingLevel::H2 => 1.2,
                        _ => 1.3,
                    }),
                    weight: Weight(if *level <= HeadingLevel::H3 {
                        self.theme.heading_weight
                    } else {
                        self.theme.heading_weight.max(600)
                    }),
                    mono: false,
                    heading: true,
                    color: if fg != self.theme.fg {
                        fg
                    } else if *level == HeadingLevel::H6 {
                        self.theme.muted
                    } else {
                        self.theme.heading
                    },
                    track: display_tracking(scale) + if self.dark { 0.004 } else { 0.0 },
                    tnum: false,
                };
                let at = self.origin + y;
                self.out.anchors.entry(slug(spans)).or_insert(at);
                self.out.headings.push(Heading {
                    level: *level,
                    text: spans
                        .iter()
                        .map(|s| s.text.as_str())
                        .collect::<String>()
                        .trim()
                        .to_string(),
                    y: at,
                });
                y + self.balanced(spans, x, y, w, st)
            }
            Block::Paragraph(spans) => y + self.text(spans, x, y, w, self.body(fg)),
            Block::Code(lang, code) => {
                let bg = Some(self.theme.code_bg);
                self.code(code, *lang, x, y, w, bg, fg)
            }
            Block::Html(html) => self.code(html, None, x, y, w, None, self.theme.muted),
            Block::Quote(kind, blocks) => {
                let (bar, title) = match kind {
                    Some(k) => {
                        let (c, title) = alert(*k, &self.theme);
                        (opaque(c), title)
                    }
                    None => (self.theme.quote_bar, ""),
                };
                let inner = x + base * 1.1;
                let mut cy = y;
                if !title.is_empty() {
                    let mut st = self.body([bar[0], bar[1], bar[2]]);
                    st.weight = Weight::SEMIBOLD;
                    let span = Span {
                        text: title.into(),
                        style: Default::default(),
                    };
                    cy += self.text(&[span], inner, cy, w - base * 1.1, st) + base * 0.3;
                }
                let fg = if kind.is_some() { fg } else { self.theme.muted };
                let end = self.blocks(blocks, inner, cy, w - base * 1.1, fg, self.sp(QUOTE_GAP));
                let bw = (base * 0.2).max(3.0);
                self.push(
                    y,
                    end,
                    Item::Rect {
                        x,
                        y,
                        w: bw,
                        h: end - y,
                        r: bw / 2.0,
                        color: bar,
                    },
                );
                end
            }
            Block::List(start, items) => {
                let indent = base * 1.6;
                let mut y = y;
                self.depth += 1;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        y += self.sp(ITEM_GAP);
                    }
                    let lh = (base * self.line()).round();
                    let gutter = indent - base * 0.5;
                    match (item.task, start) {
                        (Some(done), _) => {
                            self.checkbox(x + indent - base * 1.5, y + self.mid(true), done)
                        }
                        (None, None) => {
                            self.bullet(x + gutter, y + self.mid(false));
                        }
                        (None, Some(n)) => {
                            let span = Span {
                                text: format!("{}.", n + i as u64),
                                style: Default::default(),
                            };
                            let mut st = self.body(fg);
                            st.tnum = true;
                            let buf = self.shape(&[span], st, Some(gutter), Some(Align::Right));
                            self.place(buf, x, y, st.color);
                        }
                    }
                    let fg = if item.task == Some(true) {
                        self.theme.muted
                    } else {
                        fg
                    };
                    y = self
                        .blocks(
                            &item.blocks,
                            x + indent,
                            y,
                            w - indent,
                            fg,
                            self.sp(ITEM_BLOCK_GAP),
                        )
                        .max(y + lh);
                }
                self.depth -= 1;
                y
            }
            Block::Rule => {
                let y = y + self.sp(0.4);
                let t = (base / 12.0).max(1.0);
                self.push(
                    y,
                    y + t,
                    Item::Line {
                        x0: x,
                        y0: y,
                        x1: x + w,
                        y1: y,
                        t,
                        color: self.theme.rule,
                    },
                );
                y + t + self.sp(0.4)
            }
            Block::Table(aligns, rows) => self.table(aligns, rows, x, y, w, fg),
            Block::Image(url, alt) => self.image(url, alt, x, y, w),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn code(
        &mut self,
        code: &str,
        lang: Option<Lang>,
        x: f32,
        y: f32,
        w: f32,
        bg: Option<Rgba>,
        fg: Rgb,
    ) -> f32 {
        let pad = if bg.is_some() { self.sp(0.7) } else { 0.0 };
        let st = TextStyle {
            size: self.base * self.code_scale,
            line: self.lead(CODE_LINE),
            weight: Weight::NORMAL,
            mono: true,
            heading: false,
            color: fg,
            track: 0.0,
            tnum: false,
        };
        let span = match lang.and_then(|l| highlight::highlight(l, code)) {
            Some(ranges) => self.highlighted(code, &ranges),
            None => vec![Span {
                text: code.to_string(),
                style: Default::default(),
            }],
        };
        // Code keeps its line structure: it breaks out of the measure, and
        // what still doesn't fit scrolls sideways.
        let buf = self.shape(&span, st, None, None);
        let natural = buf_width(&buf);
        let (x, w) = self.breakout(x, w, natural.ceil() + 2.0 * pad);
        let avail = w - 2.0 * pad;
        let scrolls = natural > avail;
        let bar = (self.base * 0.16).max(2.0).round();
        // A scrolling block gets a lane for its bar below the text.
        let below = if scrolls {
            bar * 2.5 + (bar * 3.0 - pad).max(0.0)
        } else {
            0.0
        };
        let h = buf_height(&buf) + 2.0 * pad + below;
        if let Some(bg) = bg {
            self.out.codes.push(CodeBlock {
                x,
                y: self.origin + y,
                w,
                h,
                text: code.trim_end_matches('\n').to_string(),
            });
            self.push(
                y,
                y + h,
                Item::Rect {
                    x,
                    y,
                    w,
                    h,
                    r: self.base * 0.35,
                    color: bg,
                },
            );
        }
        if scrolls {
            let mut hasher = DefaultHasher::new();
            for s in &span {
                (&s.text, s.style.color).hash(&mut hasher);
            }
            (st.size.to_bits(), st.line.to_bits(), fg).hash(&mut hasher);
            let (sx, sw) = ((x + pad).round(), avail.floor());
            let bar_y = (y + h - (pad + below) / 2.0 - bar / 2.0).round();
            let track = Item::Rect {
                x: sx,
                y: bar_y,
                w: sw,
                h: bar,
                r: bar / 2.0,
                color: [fg[0], fg[1], fg[2], 22],
            };
            self.push(bar_y, bar_y + bar, track);
            self.out.scrollers.push(Scroller {
                x: sx,
                y: self.origin + (y + pad).round(),
                w: sw,
                h: buf_height(&buf).ceil(),
                content_w: natural.ceil(),
                text: hashed(code),
                key: hasher.finish(),
                bar_y: self.origin + bar_y,
                bar,
                buf,
                color: fg,
            });
        } else {
            self.place(buf, x + pad, y + pad, fg);
        }
        y + h
    }

    /// Splits `code` into spans coloured by its highlight ranges.
    fn highlighted(&self, code: &str, ranges: &highlight::Ranges) -> Vec<Span> {
        let mut spans = Vec::with_capacity(ranges.len() * 2 + 1);
        let mut at = 0;
        let mut push = |text: &str, color: Option<Rgb>| {
            if !text.is_empty() {
                spans.push(Span {
                    text: text.to_string(),
                    style: SpanStyle {
                        color,
                        ..Default::default()
                    },
                });
            }
        };
        for (r, i) in ranges {
            if r.start < at || r.end > code.len() {
                continue;
            }
            push(&code[at..r.start], None);
            push(&code[r.clone()], highlight::color(&self.theme.syntax, *i));
            at = r.end;
        }
        push(&code[at..], None);
        spans
    }

    /// Widens a block that needs more than the measure, staying centred on the
    /// column, when it sits at the top level.
    fn breakout(&mut self, x: f32, w: f32, need: f32) -> (f32, f32) {
        match self.wide {
            Some((left, max)) if need > w => {
                self.out.need = self.out.need.max(need);
                let nw = need.min(max);
                let nx = (x + w / 2.0 - nw / 2.0).max(left).round();
                self.min_x = self.min_x.min(nx);
                (nx, nw)
            }
            _ => (x, w),
        }
    }

    /// List bullets, drawn so each level has the same optical weight: a disc,
    /// a ring, then a square, centred on the x-height.
    fn bullet(&mut self, right: f32, cy: f32) {
        let d = self.base * 0.3;
        let (x, y) = (right - d, cy - d / 2.0);
        let color = opaque(self.theme.muted);
        let item = match (self.depth - 1) % 3 {
            0 => Item::Rect {
                x,
                y,
                w: d,
                h: d,
                r: d / 2.0,
                color,
            },
            1 => Item::Stroke {
                x,
                y,
                s: d,
                r: d / 2.0,
                t: (d * 0.22).max(1.0),
                color,
            },
            _ => {
                let s = d * 0.85;
                let (x, y) = (right - s, cy - s / 2.0);
                Item::Rect {
                    x,
                    y,
                    w: s,
                    h: s,
                    r: s * 0.15,
                    color,
                }
            }
        };
        self.push(y, y + d, item);
    }

    fn checkbox(&mut self, x: f32, cy: f32, done: bool) {
        let s = self.base;
        let y = cy - s / 2.0;
        let r = s * 0.25;
        let t = self.theme;
        if !done {
            let color = opaque(t.muted);
            let t = (s * 0.075).max(1.0);
            self.push(
                y,
                y + s,
                Item::Stroke {
                    x,
                    y,
                    s,
                    r,
                    t,
                    color,
                },
            );
            return;
        }
        let color = opaque(t.link);
        self.push(
            y,
            y + s,
            Item::Rect {
                x,
                y,
                w: s,
                h: s,
                r,
                color,
            },
        );
        let lw = (s * 0.13).max(1.5);
        let pts = [(0.26, 0.52), (0.43, 0.7), (0.76, 0.3)].map(|(a, b)| (x + s * a, y + s * b));
        for w in pts.windows(2) {
            let ((x0, y0), (x1, y1)) = (w[0], w[1]);
            let color = opaque(t.page);
            self.push(
                y,
                y + s,
                Item::Line {
                    x0,
                    y0,
                    x1,
                    y1,
                    t: lw,
                    color,
                },
            );
        }
    }

    fn table(
        &mut self,
        aligns: &[Alignment],
        rows: &[Row],
        x: f32,
        y: f32,
        w: f32,
        fg: Rgb,
    ) -> f32 {
        let base = self.base;
        let (px, py) = (base * 0.6, self.sp(0.26));
        let ncols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if ncols == 0 {
            return y;
        }
        let mut cells: Vec<Vec<Shaped>> = Vec::new();
        let mut natural = vec![0.0f32; ncols];
        for (r, row) in rows.iter().enumerate() {
            let mut st = self.body(fg);
            st.tnum = true;
            if r == 0 {
                st.weight = Weight::SEMIBOLD;
            }
            let mut bufs = Vec::new();
            for (c, nat) in natural.iter_mut().enumerate() {
                let spans = row.get(c).map(Vec::as_slice).unwrap_or(&[]);
                let align = match aligns.get(c) {
                    Some(Alignment::Center) => Some(Align::Center),
                    Some(Alignment::Right) => Some(Align::Right),
                    _ => None,
                };
                let buf = self.shape(spans, st, None, align);
                *nat = nat.max(buf_width(&buf).ceil() + 2.0 * px);
                bufs.push(buf);
            }
            cells.push(bufs);
        }
        let (x, w) = self.breakout(x, w, natural.iter().sum::<f32>().ceil());
        let widths = fit_columns(&natural, w, base * 3.0);
        let total_w: f32 = widths.iter().sum();
        let t = (base / 14.0).max(1.0);
        let theme = self.theme;
        let mut cy = y;
        for (r, bufs) in cells.into_iter().enumerate() {
            let mut shaped = Vec::new();
            let mut row_h: f32 = 0.0;
            for (c, mut buf) in bufs.into_iter().enumerate() {
                buf.set_size(Some(widths[c] - 2.0 * px), None);
                buf.shape_until_scroll(self.fs, false);
                row_h = row_h.max(buf_height(&buf));
                shaped.push(buf);
            }
            let rh = row_h + 2.0 * py;
            if r == 0 {
                self.push(
                    cy,
                    cy + rh,
                    Item::Rect {
                        x,
                        y: cy,
                        w: total_w,
                        h: rh,
                        r: 0.0,
                        color: theme.code_bg,
                    },
                );
            }
            let mut cx = x;
            for (c, buf) in shaped.into_iter().enumerate() {
                self.place(buf, cx + px, cy + py, fg);
                cx += widths[c];
            }
            cy += rh;
            if r == 0 || cy > y {
                self.push(
                    cy,
                    cy + t,
                    Item::Line {
                        x0: x,
                        y0: cy,
                        x1: x + total_w,
                        y1: cy,
                        t,
                        color: theme.rule,
                    },
                );
            }
        }
        let line = |s: &mut Self, x0: f32, y0: f32, x1: f32, y1: f32| {
            s.push(
                y0.min(y1),
                y0.max(y1) + t,
                Item::Line {
                    x0,
                    y0,
                    x1,
                    y1,
                    t,
                    color: theme.rule,
                },
            )
        };
        line(self, x, y, x + total_w, y);
        let mut cx = x;
        line(self, cx, y, cx, cy);
        for w in &widths {
            cx += w;
            line(self, cx, y, cx, cy);
        }
        cy + t
    }

    fn image(&mut self, url: &str, alt: &str, x: f32, y: f32, w: f32) -> f32 {
        let path = (!url.contains("://")).then(|| local_path(self.dir, url));
        let found = match path {
            None => None,
            Some(path) if is_svg(&path) => {
                let fonts = self
                    .images
                    .fonts
                    .get_or_insert_with(|| Arc::new(svg_fonts(self.fs.db())));
                let cached = self.images.svg.entry(path.clone()).or_default();
                cached
                    .refresh(&path, || Svg::load(&path, fonts))
                    .and_then(|svg| {
                        let img = svg.picture.draw(self.base / SVG_BODY, w)?;
                        Some((img, hashed((&path, svg.stamp))))
                    })
            }
            Some(path) => {
                let cached = self.images.raster.entry(path.clone()).or_default();
                cached
                    .refresh(&path, || Raster::load(&path))
                    .map(|raster| (raster.picture.fit(w), hashed((&path, raster.stamp))))
            }
        };
        let Some((img, src)) = found else {
            let mut st = self.body(self.theme.muted);
            st.weight = Weight::NORMAL;
            let span = Span {
                text: format!("[image: {}]", if alt.is_empty() { url } else { alt }),
                style: Default::default(),
            };
            return y + self.text(&[span], x, y, w, st);
        };
        let img = if img.width() as f32 > w {
            downscale(&img, w as u32)
        } else {
            img
        };
        let h = img.height() as f32;
        self.push(
            y,
            y + h,
            Item::Image {
                x: x as i32,
                y: y as i32,
                img,
                src,
            },
        );
        y + h
    }
}

fn alert(kind: BlockQuoteKind, theme: &Theme) -> (Rgb, &'static str) {
    let alerts = theme.alerts;
    match kind {
        BlockQuoteKind::Note => (alerts.note, "Note"),
        BlockQuoteKind::Tip => (alerts.tip, "Tip"),
        BlockQuoteKind::Important => (alerts.important, "Important"),
        BlockQuoteKind::Warning => (alerts.warning, "Warning"),
        BlockQuoteKind::Caution => (alerts.caution, "Caution"),
    }
}

/// Shrinks the widest columns first until the table fits in `avail`.
fn fit_columns(natural: &[f32], avail: f32, min: f32) -> Vec<f32> {
    if natural.iter().sum::<f32>() <= avail {
        return natural.to_vec();
    }
    let (mut lo, mut hi) = (0.0f32, natural.iter().copied().fold(0.0, f32::max));
    for _ in 0..30 {
        let cap = (lo + hi) / 2.0;
        let sum: f32 = natural.iter().map(|n| n.min(cap.max(min))).sum();
        if sum > avail { hi = cap } else { lo = cap }
    }
    natural.iter().map(|n| n.min(lo.max(min))).collect()
}

fn measure<'a>(
    fonts: &'a mut Fonts,
    images: &'a mut ImageCache,
    dir: &'a Path,
    theme: Theme,
    width: u32,
    base: f32,
) -> (Ctx<'a>, Geometry) {
    let margin = match theme.measure {
        Measure::Full => (base * 2.8).min(width as f32 * 0.08),
        Measure::Chars(_) => (base * 1.5).min(width as f32 * 0.05),
    }
    .max(base * 0.6);
    let avail = (width as f32 - 2.0 * margin).max(base * 8.0);
    let mut ctx = Ctx {
        fs: &mut fonts.fs,
        spare: &mut fonts.spare,
        reused: &mut fonts.reused,
        images,
        dir,
        theme,
        base,
        dark: luma(theme.page) < 0.5,
        wide: None,
        baseline: 0.0,
        xh: REF_XH,
        cap: 0.727,
        code_scale: CODE_XH,
        min_x: 0.0,
        origin: 0.0,
        depth: 0,
        out: Layout::default(),
    };
    // Sizes and the measure come from the faces themselves.
    let sample = Span {
        text: "The quick brown fox jumps over the lazy dog, then reads the manual.".into(),
        style: Default::default(),
    };
    let sample = std::slice::from_ref(&sample);
    let probe = ctx.shape(sample, ctx.body(theme.fg), None, None);
    if let Some((xh, cap)) = face_metrics(ctx.fs, &probe) {
        ctx.base = base * (REF_XH / xh).clamp(0.9, 1.25);
        (ctx.xh, ctx.cap) = (xh, cap);
    }
    let mono = TextStyle {
        mono: true,
        heading: false,
        ..ctx.body(theme.fg)
    };
    let probe = ctx.shape(sample, mono, None, None);
    if let Some((mxh, _)) = face_metrics(ctx.fs, &probe) {
        ctx.code_scale = CODE_XH * ctx.xh / mxh;
    }
    let base = ctx.base;
    let probe = ctx.shape(sample, ctx.body(theme.fg), None, None);
    let ch = buf_width(&probe) / sample[0].text.chars().count() as f32;
    ctx.baseline = probe.layout_runs().next().map_or(base, |r| r.line_y);
    let col = match theme.measure {
        Measure::Full => avail.round(),
        Measure::Chars(n) => avail.min((ch * n).round()),
    };
    let x = ((width as f32 - col) / 2.0).max(0.0).round();
    let wide = avail.min(col * BREAKOUT);
    let wide_left = ((width as f32 - wide) / 2.0).max(0.0);
    let geometry = Geometry {
        column: col,
        left: x,
        wide,
        wide_left,
    };
    (ctx, geometry)
}

pub fn geometry(fonts: &mut Fonts, theme: Theme, width: u32, base: f32) -> Geometry {
    measure(
        fonts,
        &mut ImageCache::new(),
        Path::new(""),
        theme,
        width,
        base,
    )
    .1
}

/// Lays the document out in a column centred in `width` pixels: a fixed
/// measure, or the whole width less margins for the change bars and rail.
pub fn layout(
    doc: &Doc,
    fonts: &mut Fonts,
    images: &mut ImageCache,
    dir: &Path,
    theme: Theme,
    width: u32,
    base: f32,
) -> Layout {
    images.forget_use();
    let (mut ctx, geometry) = measure(fonts, images, dir, theme, width, base);
    let Geometry {
        column: col,
        left: x,
        wide,
        wide_left,
    } = geometry;
    let base = ctx.base;
    (ctx.out.column, ctx.out.left, ctx.out.wide, ctx.out.base) = (col, x, wide, base);
    ctx.out.tops.reserve(doc.blocks.len());
    let mut y = 0.0;
    for (i, (_, b)) in doc.blocks.iter().enumerate() {
        let gap = match i.checked_sub(1) {
            Some(prev) => ctx.gap(&doc.blocks[prev].1, b, ctx.sp(PARA_GAP)),
            None => base * 1.2,
        };
        y = (y + gap).round();
        let above = if i > 0 { (gap / 2.0).floor() } else { y };
        ctx.out.cuts.push(y - above);
        ctx.out.tops.push(y);
        ctx.wide = Some((wide_left, wide));
        ctx.min_x = x;
        ctx.origin = y;
        let h = ctx.block(b, x, 0.0, col, theme.fg);
        ctx.out.extents.push(Extent {
            top: y,
            h,
            left: ctx.min_x,
        });
        y += h;
        ctx.wide = None;
    }
    ctx.out.height = y + base * 2.0;
    ctx.spare.clear();
    ctx.out
}

/// Draws a shaped buffer with its top-left at (x, y), in canvas coordinates
/// offset by `canvas.y0`.
pub fn draw_text(fonts: &mut Fonts, canvas: &mut Canvas, x: f32, y: f32, buf: &Buffer, color: Rgb) {
    let (top, bottom) = (canvas.y0 as f32, (canvas.y0 + canvas.h) as f32);
    let def = Color::rgb(color[0], color[1], color[2]);
    for run in buf.layout_runs() {
        if y + run.line_top > bottom || y + run.line_top + run.line_height < top {
            continue;
        }
        for g in run.glyphs {
            let (left, right) = (x + g.x - g.font_size, x + g.x + g.w + g.font_size);
            if right < 0.0 || left > canvas.w as f32 {
                continue;
            }
            let pg = g.physical((x, y + run.line_y), 1.0);
            let c = g.color_opt.unwrap_or(def);
            fonts
                .cache
                .with_pixels(&mut fonts.fs, pg.cache_key, c, |dx, dy, c| {
                    canvas.blend(pg.x + dx, pg.y + dy, [c.r(), c.g(), c.b()], c.a())
                });
        }
        let mut p = Painter {
            canvas,
            ox: x.round() as i32,
            oy: y.round() as i32,
        };
        render_decoration(&mut p, &run, def);
    }
}

/// One line of UI text in the body face, cut with an ellipsis to fit `max_w`.
pub fn label(fonts: &mut Fonts, text: &str, size: f32, weight: Weight, max_w: f32) -> Buffer {
    let shape = |fs: &mut FontSystem, t: &str| {
        let mut buf = Buffer::new(fs, Metrics::new(size, (size * 1.3).round()));
        buf.set_wrap(Wrap::None);
        let attrs = Attrs::new().family(Family::SansSerif).weight(weight);
        buf.set_text(t, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(fs, false);
        buf
    };
    let buf = shape(&mut fonts.fs, text);
    if buf_width(&buf) <= max_w {
        return buf;
    }
    let ell = buf_width(&shape(&mut fonts.fs, "…"));
    let cut = buf
        .layout_runs()
        .next()
        .and_then(|run| {
            run.glyphs
                .iter()
                .find(|g| g.x + g.w > max_w - ell)
                .map(|g| g.start)
        })
        .unwrap_or(text.len());
    shape(&mut fonts.fs, &format!("{}…", text[..cut].trim_end()))
}

struct Painter<'a> {
    canvas: &'a mut Canvas,
    ox: i32,
    oy: i32,
}

impl Renderer for Painter<'_> {
    fn rectangle(&mut self, x: i32, y: i32, w: u32, h: u32, c: Color) {
        let (x, y) = ((self.ox + x) as f32, (self.oy + y) as f32);
        self.canvas
            .fill_rect(x, y, w as f32, h as f32, [c.r(), c.g(), c.b(), c.a()]);
    }

    fn glyph(&mut self, _: PhysicalGlyph, _: Color) {}
}

impl Layout {
    /// Whether this layout would come out the same, up to a horizontal shift,
    /// with the geometry of `other`.
    pub fn same_geometry(&self, other: Geometry) -> bool {
        self.column == other.column && self.need.min(self.wide) == self.need.min(other.wide)
    }

    fn within(&self, top: i32, h: i32) -> impl Iterator<Item = &Placed> {
        let (top, bottom) = (top as f32, (top + h) as f32);
        (self.items.iter().chain(&self.marks)).filter(move |placed| {
            placed.origin + placed.bottom >= top && placed.origin + placed.top <= bottom
        })
    }

    pub fn key(&self, top: u32, h: u32, w: u32, bg: Option<Rgb>) -> u64 {
        let mut hasher = DefaultHasher::new();
        (w, h, bg).hash(&mut hasher);
        for placed in self.within(top as i32, h as i32) {
            (top as i32 - placed.origin as i32).hash(&mut hasher);
            placed.item.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Rasterizes everything that intersects the canvas strip.
    pub fn draw(&self, fonts: &mut Fonts, canvas: &mut Canvas) {
        let top = canvas.y0;
        for placed in self.within(top, canvas.h) {
            canvas.y0 = top - placed.origin as i32;
            match &placed.item {
                Item::Rect {
                    x,
                    y,
                    w,
                    h,
                    r,
                    color,
                } => canvas.round_rect(*x, *y, *w, *h, *r, *color),
                Item::Line {
                    x0,
                    y0,
                    x1,
                    y1,
                    t,
                    color,
                } => canvas.line(*x0, *y0, *x1, *y1, *t, *color),
                Item::Stroke {
                    x,
                    y,
                    s,
                    r,
                    t,
                    color,
                } => canvas.square_stroke(*x, *y, *s, *r, *t, *color),
                Item::Image { x, y, img, .. } => canvas.image(*x, *y, img),
                Item::Text { x, y, buf, color } => draw_text(fonts, canvas, *x, *y, buf, *color),
            }
        }
        canvas.y0 = top;
    }

    /// Replaces the change markers: a bar beside each changed block and a
    /// short tick in `removed` where blocks were removed.
    pub fn set_marks(&mut self, changes: &Changes, color: Rgb, removed: Rgb) {
        self.marks.clear();
        let base = self.base.max(6.0);
        let t = (base * 0.14).round().max(2.0);
        let gutter = |left: f32| (left - (base * 0.9).min(left * 0.6)).round();
        let mark = |origin: f32, x: f32, y: f32, h: f32, c: Rgb| {
            let item = Item::Rect {
                x,
                y,
                w: t,
                h,
                r: t / 2.0,
                color: [c[0], c[1], c[2], 255],
            };
            Placed {
                origin,
                top: y,
                bottom: y + h,
                item,
            }
        };
        for &i in &changes.changed {
            if let Some(e) = self.extents.get(i) {
                self.marks
                    .push(mark(e.top, gutter(e.left), 0.0, e.h, color));
            }
        }
        for &i in &changes.deleted {
            let prev = i.checked_sub(1).and_then(|p| self.extents.get(p));
            let (origin, y, left) = match (prev, self.extents.get(i)) {
                (Some(p), Some(n)) => {
                    let gap = n.top - p.top - p.h;
                    (p.top, p.h + gap / 2.0, p.left.min(n.left))
                }
                (Some(p), None) => (p.top, p.h + base * 0.5, p.left),
                (None, Some(n)) => (n.top, -base * 0.5, n.left),
                (None, None) => (0.0, base, self.left),
            };
            let h = base * 0.5;
            self.marks
                .push(mark(origin, gutter(left), y - h / 2.0, h, removed));
        }
    }

    /// Each laid-out line of text, top to bottom; with `blocks`, only those of
    /// the given top-level blocks.
    pub fn text_rows(&self, blocks: Option<&[usize]>) -> Vec<TextRow> {
        let ranges: Option<Vec<(f32, f32)>> = blocks.map(|bs| {
            bs.iter()
                .filter_map(|&b| self.extents.get(b).map(|e| (e.top, e.top + e.h)))
                .collect()
        });
        let mut rows = Vec::new();
        for placed in &self.items {
            let Item::Text { x, y, buf, .. } = &placed.item else {
                continue;
            };
            let (top, bottom) = (placed.origin + placed.top, placed.origin + placed.bottom);
            if let Some(rs) = &ranges
                && !rs.iter().any(|(t, b)| top >= t - 0.5 && bottom <= b + 0.5)
            {
                continue;
            }
            let y = placed.origin + y;
            for run in buf.layout_runs() {
                let (Some(first), Some(last)) = (run.glyphs.first(), run.glyphs.last()) else {
                    continue;
                };
                let start = run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
                let end = run.glyphs.iter().map(|g| g.end).max().unwrap_or(start);
                rows.push(TextRow {
                    top: y + run.line_top,
                    bottom: y + run.line_top + run.line_height,
                    left: x + first.x,
                    right: x + last.x + last.w,
                    text: run.text.get(start..end).unwrap_or_default().to_string(),
                    glyphs: run
                        .glyphs
                        .iter()
                        .map(|g| (g.start - start, x + g.x))
                        .collect(),
                });
            }
        }
        rows.sort_by(|a, b| a.top.total_cmp(&b.top).then(a.left.total_cmp(&b.left)));
        rows
    }

    fn span(&self, i: usize) -> Option<(f32, f32)> {
        let top = *self.tops.get(i)?;
        Some((top, self.tops.get(i + 1).copied().unwrap_or(self.height)))
    }

    pub fn anchor(&self, y: f32) -> Option<Anchor> {
        let block = self.tops.partition_point(|top| *top <= y).checked_sub(1)?;
        let (top, end) = self.span(block)?;
        let frac = if end > top {
            ((y - top) / (end - top)).min(1.0)
        } else {
            0.0
        };
        Some(Anchor { block, frac })
    }

    pub fn resolve(&self, anchor: Anchor) -> Option<f32> {
        let (top, end) = self.span(anchor.block)?;
        Some(top + anchor.frac * (end - top))
    }

    /// Top of top-level block `i`.
    pub fn block_top(&self, i: usize) -> Option<f32> {
        self.extents.get(i).map(|e| e.top)
    }

    pub fn code_at(&self, x: f32, y: f32) -> Option<&CodeBlock> {
        self.codes
            .iter()
            .find(|c| x >= c.x && x < c.x + c.w && y >= c.y && y < c.y + c.h)
    }

    pub fn scroller_at(&self, x: f32, y: f32) -> Option<usize> {
        self.codes
            .iter()
            .find(|c| x >= c.x && x < c.x + c.w && y >= c.y && y < c.y + c.h)
            .and_then(|c| {
                self.scrollers
                    .iter()
                    .position(|s| s.y >= c.y && s.y < c.y + c.h && s.x >= c.x && s.x < c.x + c.w)
            })
    }

    /// Draws scroller `i`'s text into `canvas`, whose coordinates start
    /// `left` pixels right of the scroller's top-left corner.
    pub fn draw_scroller(&self, i: usize, fonts: &mut Fonts, canvas: &mut Canvas, left: u32) {
        let s = &self.scrollers[i];
        draw_text(fonts, canvas, -(left as f32), 0.0, &s.buf, s.color);
    }

    /// Draws every scroller at offset 0, cut at its window (for `--png`).
    pub fn draw_scrollers(&self, fonts: &mut Fonts, canvas: &mut Canvas) {
        for (i, s) in self.scrollers.iter().enumerate() {
            let mut c = Canvas::new(s.w.min(s.content_w) as u32, s.h as u32, 0, None);
            self.draw_scroller(i, fonts, &mut c, 0);
            let (ox, oy) = (s.x as i32, s.y as i32);
            for y in 0..c.h {
                for x in 0..c.w {
                    let p = &c.data[((y * c.w + x) * 4) as usize..][..4];
                    canvas.blend(ox + x, oy + y, [p[0], p[1], p[2]], p[3]);
                }
            }
            s.draw_thumb(canvas, s.x, s.bar_y);
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.hits
            .iter()
            .find(|h| x >= h.x && x < h.x + h.w && y >= h.y && y < h.y + h.h)
            .map(|h| h.link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geom(fonts: &mut Fonts, width: u32) -> Geometry {
        let theme = crate::theme::Config::parse("width = fixed").theme(None, None);
        geometry(fonts, theme, width, 20.0)
    }

    fn at(src: &str, fonts: &mut Fonts, width: u32) -> Layout {
        let theme = crate::theme::Config::parse("width = fixed").theme(None, None);
        let doc = crate::doc::parse(src);
        layout(
            &doc,
            fonts,
            &mut ImageCache::new(),
            Path::new("."),
            theme,
            width,
            20.0,
        )
    }

    #[test]
    fn svg_scales_with_body_size_and_fits_the_column() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-svg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = |w: u32| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="50">
                <rect width="{w}" height="50" fill="#f00"/><text y="20">hi</text></svg>"##
            )
        };
        std::fs::write(dir.join("small.svg"), svg(100)).unwrap();
        std::fs::write(dir.join("wide.SVG"), svg(5000)).unwrap();
        std::fs::write(dir.join("broken.svg"), "<svg").unwrap();
        let mut fonts = Fonts::load(None, None, None);
        let mut images = ImageCache::new();
        let mut sizes = |src: &str, base: f32| -> Vec<(u32, u32)> {
            let theme = crate::theme::Config::parse("width = fixed").theme(None, None);
            let doc = crate::doc::parse(src);
            let l = layout(&doc, &mut fonts, &mut images, &dir, theme, 1200, base);
            let imgs = l.items.iter().filter_map(|p| match &p.item {
                Item::Image { img, .. } => Some(img.dimensions()),
                _ => None,
            });
            imgs.collect()
        };
        assert_eq!(sizes("![a](small.svg)", 16.0), [(100, 50)]);
        assert_eq!(sizes("![a](small.svg)", 32.0), [(200, 100)]);
        let wide = sizes("![a](wide.SVG)", 16.0);
        assert!(wide[0].0 < 1200 && wide[0].1 == (wide[0].0 as f32 / 100.0).round() as u32);
        assert_eq!(sizes("![a](broken.svg)", 16.0), []);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_strip_key_follows_everything_drawn_in_the_strip() {
        let mut fonts = Fonts::load(None, None, None);
        let mut images = ImageCache::new();
        let theme = crate::theme::Config::parse("").theme(None, None);
        let doc = crate::doc::parse("Hello.\n\n```\ncode\n```\n");
        let mut fresh = || {
            layout(
                &doc,
                &mut fonts,
                &mut images,
                Path::new(""),
                theme,
                600,
                20.0,
            )
        };
        let plain = fresh().key(0, 200, 600, None);
        let again = fresh();
        assert_eq!(plain, again.key(0, 200, 600, None));
        assert_ne!(plain, again.key(0, 200, 600, Some([1, 2, 3])));
        assert_ne!(plain, again.key(0, 200, 601, None));
        assert_ne!(plain, again.key(0, 201, 600, None));
        assert_ne!(plain, again.key(1, 200, 600, None));
        let changes: [fn(&mut Item); 7] = [
            |item| {
                if let Item::Text { x, .. } = item {
                    *x += 1.0;
                }
            },
            |item| {
                if let Item::Text { y, .. } = item {
                    *y += 1.0;
                }
            },
            |item| {
                if let Item::Text { color, .. } = item {
                    color[0] ^= 1;
                }
            },
            |item| {
                if let Item::Text { buf, .. } = item {
                    let metrics = buf.metrics();
                    buf.set_metrics(Metrics::new(metrics.font_size + 1.0, metrics.line_height));
                }
            },
            |item| {
                if let Item::Text { buf, .. } = item {
                    buf.set_size(Some(77.0), None);
                }
            },
            |item| {
                if let Item::Rect { h, .. } = item {
                    *h += 1.0;
                }
            },
            |item| {
                if let Item::Rect { color, .. } = item {
                    color[3] ^= 1;
                }
            },
        ];
        for (n, change) in changes.iter().enumerate() {
            let mut l = fresh();
            l.items
                .iter_mut()
                .for_each(|placed| change(&mut placed.item));
            assert_ne!(plain, l.key(0, 200, 600, None), "change {n}");
        }
    }

    #[test]
    fn two_images_of_one_size_have_different_strip_keys() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, shade) in [("a.png", 10), ("b.png", 200)] {
            RgbaImage::from_pixel(80, 40, image::Rgba([shade, shade, shade, 255]))
                .save(dir.join(name))
                .unwrap();
        }
        let mut fonts = Fonts::load(None, None, None);
        let mut images = ImageCache::new();
        let mut key = |src: &str| {
            let theme = crate::theme::Config::parse("").theme(None, None);
            let doc = crate::doc::parse(src);
            layout(&doc, &mut fonts, &mut images, &dir, theme, 600, 20.0).key(0, 100, 600, None)
        };
        let a = key("![x](a.png)");
        assert_eq!(a, key("![x](a.png)"));
        assert_ne!(a, key("![x](b.png)"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn positions_of_later_blocks_are_page_positions() {
        let mut fonts = Fonts::load(None, None, None);
        let mut images = ImageCache::new();
        let theme = crate::theme::Config::parse("").theme(None, None);
        let filler = "Filler.\n\n".repeat(30);
        let wide = "x".repeat(400);
        let src =
            format!("{filler}## Head\n\nSee [here](a.md).\n\n```\ncode\n```\n\n```\n{wide}\n```\n");
        let doc = crate::doc::parse(&src);
        let l = layout(
            &doc,
            &mut fonts,
            &mut images,
            Path::new(""),
            theme,
            600,
            20.0,
        );
        let span = |i: usize| l.tops[i]..l.tops.get(i + 1).copied().unwrap_or(l.height);
        assert!(l.tops[30] > 600.0);
        assert!(span(30).contains(&l.headings[0].y));
        assert_eq!(l.anchors["head"], l.headings[0].y);
        assert!(span(31).contains(&l.hits[0].y));
        assert!(span(32).contains(&l.codes[0].y));
        let s = &l.scrollers[0];
        assert!(span(33).contains(&s.y) && span(33).contains(&s.bar_y));
        let rows = l.text_rows(Some(&[31]));
        assert_eq!(rows.len(), 1);
        assert!(span(31).contains(&rows[0].top));
        let mut strip = Canvas::new(600, 40, l.tops[31] as i32, None);
        l.draw(&mut fonts, &mut strip);
        let mut page = Canvas::new(600, l.height as u32, 0, None);
        l.draw(&mut fonts, &mut page);
        let from = l.tops[31] as usize * 600 * 4;
        assert!(strip.data.iter().any(|b| *b != 0));
        assert!(strip.data == page.data[from..from + strip.data.len()]);
    }

    #[test]
    fn a_fitted_image_is_scaled_once_per_width() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-fit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        RgbaImage::from_pixel(800, 200, image::Rgba([1, 2, 3, 255]))
            .save(dir.join("wide.png"))
            .unwrap();
        let mut fonts = Fonts::load(None, None, None);
        let mut images = ImageCache::new();
        let mut drawn = |width: u32| -> Arc<RgbaImage> {
            let theme = crate::theme::Config::parse("width = fixed").theme(None, None);
            let doc = crate::doc::parse("![a](wide.png)");
            let l = layout(&doc, &mut fonts, &mut images, &dir, theme, width, 20.0);
            let img = l.items.iter().find_map(|p| match &p.item {
                Item::Image { img, .. } => Some(img.clone()),
                _ => None,
            });
            img.unwrap()
        };
        let first = drawn(600);
        assert_eq!(first.dimensions(), (540, 135));
        assert!(Arc::ptr_eq(&first, &drawn(600)));
        assert_eq!(drawn(400).dimensions(), (360, 90));
        assert_eq!(drawn(600).dimensions(), (540, 135));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn anchor_names_a_block_not_a_pixel() {
        let mut fonts = Fonts::load(None, None, None);
        let src = format!("{}\n\n", "word ".repeat(120)).repeat(8);
        let wide = at(&src, &mut fonts, 1500);
        let narrow = at(&src, &mut fonts, 500);
        let mid = |l: &Layout, i: usize| (l.tops[i] + l.tops[i + 1]) / 2.0;
        assert!(mid(&narrow, 5) > mid(&wide, 5) * 1.2);
        let anchor = wide.anchor(mid(&wide, 5)).unwrap();
        assert!((narrow.resolve(anchor).unwrap() - mid(&narrow, 5)).abs() < 0.01);

        let longer = at(&format!("{src}More.\n\nAnd more.\n"), &mut fonts, 1500);
        assert!(longer.height > wide.height);
        let y = wide.tops[3] + 7.0;
        let kept = longer.resolve(wide.anchor(y).unwrap()).unwrap();
        assert!((kept - y).abs() < 0.01, "{kept} != {y}");

        assert_eq!(wide.anchor(wide.tops[0] - 1.0), None);
        let short = at("One.\n\nTwo.", &mut fonts, 1500);
        assert_eq!(short.resolve(wide.anchor(wide.tops[6]).unwrap()), None);
    }

    #[test]
    fn a_layout_from_recycled_buffers_matches_a_cold_one() {
        let full = |src: &str, fonts: &mut Fonts, theme: Theme, (width, base): (u32, f32)| {
            let doc = crate::doc::parse(src);
            highlight::build(&highlight::missing(&doc));
            let dir = Path::new(".");
            layout(&doc, fonts, &mut ImageCache::new(), dir, theme, width, base)
        };
        let pixels = |layout: &Layout, fonts: &mut Fonts, width: u32| {
            let mut page = Canvas::new(width, layout.height.ceil() as u32, 0, None);
            layout.draw(fonts, &mut page);
            let mut code = Canvas::new(4000, 200, 0, None);
            layout.draw_scroller(0, fonts, &mut code, 0);
            (page.data, code.data)
        };
        let src = format!(
            "{}\n\n| a | b |\n|---|--:|\n| one two three four five | 22 |\n| same words | same words |\n\n```\n{}\nend\n```\n",
            include_str!("../examples/sample.md"),
            "wide ".repeat(400)
        );
        let edited = src.replacen("## Lists", "## Lists and more", 1) + "\nA closing line.\n";
        let zooms = [
            (&src, (900, 20.0), &src, (900, 26.0)),
            (&src, (900, 26.0), &src, (700, 17.5)),
        ];
        let widths = [
            (&src, (1400, 20.0), &src, (700, 20.0)),
            (&src, (700, 20.0), &src, (1400, 20.0)),
            (&src, (900, 20.0), &src, (900, 20.0)),
            (&src, (900, 20.0), &edited, (900, 20.0)),
            (&src, (1400, 20.0), &edited, (700, 20.0)),
        ];
        let plain = widths.iter().chain(&zooms).map(|case| ("", *case));
        let serif = zooms.iter().map(|case| ("theme = claude-light", *case));
        for (config, (old, from, new, to)) in plain.chain(serif) {
            let config = crate::theme::Config::parse(config);
            let theme = config.theme(None, None);
            let mut fonts = config.fonts();
            let before = full(old, &mut fonts, theme, from);
            assert!(!fonts.reused);
            fonts.recycle(before);
            let warm = full(new, &mut fonts, theme, to);
            assert!(fonts.reused && fonts.spare.is_empty(), "{from:?} to {to:?}");
            let mut fresh = config.fonts();
            let cold = full(new, &mut fresh, theme, to);
            assert!(!fresh.reused);
            assert_eq!(warm.height, cold.height, "{from:?} to {to:?}");
            assert_eq!(warm.tops, cold.tops, "{from:?} to {to:?}");
            assert_eq!(warm.text_rows(None), cold.text_rows(None));
            let warm = pixels(&warm, &mut fonts, to.0);
            let cold = pixels(&cold, &mut fresh, to.0);
            assert!(warm == cold, "pixels differ, {from:?} to {to:?}");
            assert!(warm.0.iter().any(|b| *b != 0) && warm.1.iter().any(|b| *b != 0));
        }
    }

    #[test]
    fn cached_shaping_lays_out_like_cold_shaping() {
        let src = "# Title\n\nSome *styled* text with `code` and a [link](x).\n\n\
                   **Some styled text**\n\n| a | b |\n|---|--:|\n| 1 | 22 |\n";
        let mut warm = Fonts::load(None, None, None);
        for width in [1200, 500] {
            at(src, &mut warm, width);
            warm.trim();
        }
        let cold = at(src, &mut Fonts::load(None, None, None), 800).text_rows(None);
        assert!(cold.len() >= 6, "{} rows", cold.len());
        assert_eq!(at(src, &mut warm, 800).text_rows(None), cold);
    }

    #[test]
    fn wide_code_scrolls_at_full_size() {
        let mut fonts = Fonts::load(None, None, None);
        let short = at("```\nfn main() {}\n```", &mut fonts, 1200);
        assert!(short.scrollers.is_empty());
        let src = format!("```\n{}\nshort\n```", "x".repeat(300));
        let wide = at(&src, &mut fonts, 1200);
        let s = &wide.scrollers[0];
        assert!(s.content_w > s.w * 2.0);
        assert!(s.h > 40.0, "two unwrapped lines at full size: {}", s.h);
        let c = &wide.codes[0];
        assert_eq!(wide.scroller_at(c.x + 5.0, c.y + 5.0), Some(0));
        assert_eq!(wide.scroller_at(c.x - 5.0, c.y + 5.0), None);
    }

    #[test]
    fn resize_keeps_geometry_unless_breakout_is_used() {
        let mut fonts = Fonts::load(None, None, None);
        let prose = at("# Title\n\nSome text.", &mut fonts, 1500);
        let wider = geom(&mut fonts, 1730);
        assert!(prose.same_geometry(wider));
        assert_eq!(wider.left - prose.left, 115.0);
        let code = format!("```\n{}\n```", "x".repeat(400));
        // A block that breaks out as far as the pane allows reflows when it widens.
        let narrow = at(&code, &mut fonts, 900);
        assert!(!narrow.same_geometry(geom(&mut fonts, 1100)));
        let wider = geom(&mut fonts, 1100);
        assert!(at("# Title", &mut fonts, 900).same_geometry(wider));
        assert!(!prose.same_geometry(geom(&mut fonts, 500)));
    }

    #[test]
    fn columns_fit() {
        let w = fit_columns(&[100.0, 400.0, 50.0], 300.0, 30.0);
        assert!((w.iter().sum::<f32>() - 300.0).abs() < 1.0);
        assert_eq!(w[2], 50.0);
        assert_eq!(fit_columns(&[10.0, 20.0], 100.0, 5.0), vec![10.0, 20.0]);
    }

    #[test]
    fn full_width_follows_the_pane() {
        let mut fonts = Fonts::load(None, None, None);
        let theme = crate::theme::Config::default().theme(None, None);
        let doc = crate::doc::parse("Some prose.");
        let mut at = |w| {
            layout(
                &doc,
                &mut fonts,
                &mut ImageCache::new(),
                Path::new("."),
                theme,
                w,
                20.0,
            )
        };
        let (narrow, wide) = (at(900), at(1600));
        assert!(wide.column - narrow.column > 600.0);
        assert!(!narrow.same_geometry(geometry(&mut fonts, theme, 1600, 20.0)));
    }
}
