use std::hash::{DefaultHasher, Hash, Hasher};

use cosmic_text::{
    Align, Attrs, Buffer, Ellipsize, FontSystem, Hinting, LayoutLine, LayoutRun, Metrics,
    ShapeBuffer, ShapeLine, Shaping, Wrap,
};

const TAB: u16 = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    pub body: Metrics,
    pub code: f32,
}

struct Line {
    text: String,
    shape: ShapeLine,
    align: Option<Align>,
    laid: Vec<LayoutLine>,
}

pub struct Text {
    key: u64,
    lines: Vec<Line>,
    wrap: Wrap,
    sizes: Sizes,
    width: Option<f32>,
}

pub fn code_sized(attrs: Attrs<'_>) -> Attrs<'_> {
    attrs.metrics(Metrics::new(1.0, 1.0))
}

pub fn key(pieces: &[(&str, Attrs)], defaults: &Attrs, align: Option<Align>) -> u64 {
    let mut hasher = DefaultHasher::new();
    align.map(|a| std::mem::discriminant(&a)).hash(&mut hasher);
    defaults.hash(&mut hasher);
    pieces.hash(&mut hasher);
    hasher.finish()
}

impl Text {
    pub fn shape(
        fs: &mut FontSystem,
        pieces: Vec<(&str, Attrs)>,
        defaults: &Attrs,
        align: Option<Align>,
        wrap: Wrap,
        sizes: Sizes,
        width: Option<f32>,
    ) -> Self {
        let key = key(&pieces, defaults, align);
        let mut buf = Buffer::new_empty(sizes.body);
        buf.set_rich_text(pieces, defaults, Shaping::Advanced, align);
        let lines = std::mem::take(&mut buf.lines)
            .into_iter()
            .map(|line| Line {
                shape: ShapeLine::new(fs, line.text(), line.attrs_list(), Shaping::Advanced, TAB),
                align: line.align(),
                text: line.into_text(),
                laid: Vec::new(),
            })
            .collect();
        let mut text = Text {
            key,
            lines,
            wrap,
            sizes,
            width: width.map(|w| w.max(0.0)),
        };
        text.size_code();
        text.lay_out();
        text
    }

    pub fn key(&self) -> u64 {
        self.key
    }

    pub fn sizes(&self) -> Sizes {
        self.sizes
    }

    pub fn wrap_width(&self) -> Option<f32> {
        self.width
    }

    pub fn resize(&mut self, sizes: Sizes, width: Option<f32>) {
        let width = width.map(|w| w.max(0.0));
        if (sizes, width) == (self.sizes, self.width) {
            return;
        }
        let resized = sizes != self.sizes;
        (self.sizes, self.width) = (sizes, width);
        if resized {
            self.size_code();
        }
        self.lay_out();
    }

    pub fn rewrap(&mut self, width: f32) {
        self.resize(self.sizes, Some(width));
    }

    fn size_code(&mut self) {
        let code = Metrics::new(self.sizes.code, self.sizes.body.line_height);
        let spans = self.lines.iter_mut().flat_map(|l| &mut l.shape.spans);
        let glyphs = spans.flat_map(|s| &mut s.words).flat_map(|w| &mut w.glyphs);
        for metrics in glyphs.filter_map(|g| g.metrics_opt.as_mut()) {
            *metrics = code;
        }
    }

    fn lay_out(&mut self) {
        let mut scratch = ShapeBuffer::default();
        for line in &mut self.lines {
            line.shape.layout_to_buffer(
                &mut scratch,
                self.sizes.body.font_size,
                self.width,
                self.wrap,
                Ellipsize::None,
                line.align,
                &mut line.laid,
                None,
                Hinting::Disabled,
            );
        }
    }

    pub fn runs(&self) -> impl Iterator<Item = LayoutRun<'_>> {
        let rows = self.lines.iter().enumerate();
        let rows = rows.flat_map(|(i, line)| line.laid.iter().map(move |laid| (i, line, laid)));
        let mut top = 0.0;
        rows.map(move |(line_i, line, laid)| {
            let line_height = laid.line_height_opt.unwrap_or(self.sizes.body.line_height);
            let line_top = top;
            top += line_height;
            let centering = (line_height - (laid.max_ascent + laid.max_descent)) / 2.0;
            LayoutRun {
                line_i,
                text: &line.text,
                rtl: line.shape.rtl,
                glyphs: &laid.glyphs,
                decorations: &laid.decorations,
                line_y: line_top + centering + laid.max_ascent,
                line_top,
                line_height,
                line_w: laid.w,
            }
        })
    }

    pub fn height(&self) -> f32 {
        self.runs()
            .last()
            .map_or(0.0, |r| r.line_top + r.line_height)
    }

    pub fn width(&self) -> f32 {
        self.runs().map(|r| r.line_w).fold(0.0, f32::max)
    }

    pub fn line_count(&self) -> usize {
        self.lines.iter().map(|l| l.laid.len()).sum()
    }
}
