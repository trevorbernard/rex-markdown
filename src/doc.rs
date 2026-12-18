use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};

#[derive(Clone, Copy, Default, PartialEq)]
pub struct SpanStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: Option<usize>,
    /// Overrides the text colour (syntax highlighting).
    pub color: Option<[u8; 3]>,
}

#[derive(Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: SpanStyle,
}

pub type Row = Vec<Vec<Span>>;

#[derive(PartialEq)]
pub enum Block {
    Heading(u8, Vec<Span>),
    Paragraph(Vec<Span>),
    /// Language from the fence's info string, and the code.
    Code(Option<String>, String),
    Quote(Option<BlockQuoteKind>, Vec<Block>),
    List(Option<u64>, Vec<Item>),
    Rule,
    Table(Vec<Alignment>, Vec<Row>),
    Image(String, String),
    Html(String),
}

#[derive(PartialEq)]
pub struct Item {
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Default)]
pub struct Doc {
    /// Top-level blocks, each with the byte offset where it starts in the source.
    pub blocks: Vec<(usize, Block)>,
    pub links: Vec<String>,
}

enum Frame {
    Root,
    Quote(Option<BlockQuoteKind>),
    List(Option<u64>, Vec<Item>),
    Item(Option<bool>),
    Footnote(String),
}

struct Builder {
    stack: Vec<(Frame, Vec<Block>)>,
    top_starts: Vec<usize>,
    spans: Vec<Span>,
    bold: u32,
    italic: u32,
    strike: u32,
    link_stack: Vec<usize>,
    links: Vec<String>,
    image: Option<(String, String)>,
    images: Vec<(String, String)>,
    heading: Option<u8>,
    code: Option<String>,
    lang: Option<String>,
    html: Option<String>,
    table: Option<(Vec<Alignment>, Vec<Row>)>,
    row: Vec<Vec<Span>>,
    offset: usize,
}

impl Builder {
    fn push_block(&mut self, b: Block) {
        if self.stack.len() == 1 {
            self.top_starts.push(self.offset);
        }
        self.stack.last_mut().unwrap().1.push(b);
    }

    fn text(&mut self, t: &str, code: bool) {
        if let Some((_, alt)) = &mut self.image {
            alt.push_str(t);
            return;
        }
        if let Some(c) = &mut self.code {
            c.push_str(t);
            return;
        }
        if let Some(h) = &mut self.html {
            h.push_str(t);
            return;
        }
        let style = SpanStyle {
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            code,
            link: self.link_stack.last().copied(),
            color: None,
        };
        match self.spans.last_mut() {
            Some(last) if last.style == style && !code => last.text.push_str(t),
            _ => self.spans.push(Span {
                text: t.to_string(),
                style,
            }),
        }
    }

    fn take_spans(&mut self) -> Vec<Span> {
        let mut spans = std::mem::take(&mut self.spans);
        if let Some(first) = spans.first_mut() {
            let trimmed = first.text.trim_start().to_string();
            first.text = trimmed;
        }
        if let Some(last) = spans.last_mut() {
            let trimmed = last.text.trim_end().to_string();
            last.text = trimmed;
        }
        spans.retain(|s| !s.text.is_empty());
        spans
    }

    /// Emits any pending inline text as a paragraph (tight list items have no
    /// paragraph events), followed by images collected from it.
    fn flush(&mut self) {
        let spans = self.take_spans();
        if !spans.is_empty() {
            self.push_block(Block::Paragraph(spans));
        }
        for (url, alt) in std::mem::take(&mut self.images) {
            self.push_block(Block::Image(url, alt));
        }
    }

    fn close_frame(&mut self) {
        self.flush();
        let (frame, blocks) = self.stack.pop().unwrap();
        match frame {
            Frame::Quote(kind) => self.push_block(Block::Quote(kind, blocks)),
            Frame::Footnote(label) => {
                let mut blocks = blocks;
                let label = Span {
                    text: format!("[{label}] "),
                    style: SpanStyle::default(),
                };
                match blocks.first_mut() {
                    Some(Block::Paragraph(spans)) => spans.insert(0, label),
                    _ => blocks.insert(0, Block::Paragraph(vec![label])),
                }
                self.push_block(Block::Quote(None, blocks))
            }
            Frame::Item(task) => {
                if let Some((Frame::List(_, items), _)) = self.stack.last_mut() {
                    items.push(Item { task, blocks });
                }
            }
            Frame::List(start, items) => self.push_block(Block::List(start, items)),
            Frame::Root => unreachable!(),
        }
    }
}

pub fn parse(src: &str) -> Doc {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM;
    let mut b = Builder {
        stack: vec![(Frame::Root, Vec::new())],
        top_starts: Vec::new(),
        spans: Vec::new(),
        bold: 0,
        italic: 0,
        strike: 0,
        link_stack: Vec::new(),
        links: Vec::new(),
        image: None,
        images: Vec::new(),
        heading: None,
        code: None,
        lang: None,
        html: None,
        table: None,
        row: Vec::new(),
        offset: 0,
    };
    for (ev, range) in Parser::new_ext(src, opts).into_offset_iter() {
        if b.stack.len() == 1 {
            b.offset = range.start;
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => b.flush(),
                Tag::Heading { level, .. } => {
                    b.flush();
                    b.heading = Some(heading_level(level));
                }
                Tag::BlockQuote(kind) => {
                    b.flush();
                    b.stack.push((Frame::Quote(kind), Vec::new()));
                }
                Tag::FootnoteDefinition(label) => {
                    b.flush();
                    b.stack
                        .push((Frame::Footnote(label.to_string()), Vec::new()));
                }
                Tag::CodeBlock(kind) => {
                    b.flush();
                    b.code = Some(String::new());
                    b.lang = match kind {
                        CodeBlockKind::Fenced(info) => info
                            .split([',', ' ', '{'])
                            .next()
                            .filter(|l| !l.is_empty())
                            .map(str::to_ascii_lowercase),
                        CodeBlockKind::Indented => None,
                    };
                }
                Tag::HtmlBlock => {
                    b.flush();
                    b.html = Some(String::new());
                }
                Tag::List(start) => {
                    b.flush();
                    b.stack.push((Frame::List(start, Vec::new()), Vec::new()));
                }
                Tag::Item => b.stack.push((Frame::Item(None), Vec::new())),
                Tag::Table(aligns) => {
                    b.flush();
                    b.table = Some((aligns, Vec::new()));
                }
                Tag::TableHead | Tag::TableRow => b.row.clear(),
                Tag::TableCell => b.spans.clear(),
                Tag::Emphasis => b.italic += 1,
                Tag::Strong => b.bold += 1,
                Tag::Strikethrough => b.strike += 1,
                Tag::Link { dest_url, .. } => {
                    b.links.push(dest_url.to_string());
                    b.link_stack.push(b.links.len() - 1);
                }
                Tag::Image { dest_url, .. } => {
                    b.image = Some((dest_url.to_string(), String::new()))
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => b.flush(),
                TagEnd::Heading(_) => {
                    let level = b.heading.take().unwrap_or(1);
                    let spans = b.take_spans();
                    b.push_block(Block::Heading(level, spans));
                    b.flush();
                }
                TagEnd::BlockQuote(_)
                | TagEnd::Item
                | TagEnd::List(_)
                | TagEnd::FootnoteDefinition => b.close_frame(),
                TagEnd::CodeBlock => {
                    let mut code = b.code.take().unwrap_or_default();
                    if code.ends_with('\n') {
                        code.pop();
                    }
                    let lang = b.lang.take();
                    b.push_block(Block::Code(lang, code));
                }
                TagEnd::HtmlBlock => {
                    let html = b.html.take().unwrap_or_default();
                    let html = html.trim_end();
                    if !html.is_empty() && !is_html_comment(html) {
                        b.push_block(Block::Html(html.to_string()));
                    }
                }
                TagEnd::TableCell => {
                    let cell = b.take_spans();
                    b.row.push(cell);
                }
                TagEnd::TableHead | TagEnd::TableRow => {
                    let row = std::mem::take(&mut b.row);
                    if let Some((_, rows)) = &mut b.table {
                        rows.push(row);
                    }
                }
                TagEnd::Table => {
                    if let Some((aligns, rows)) = b.table.take() {
                        b.push_block(Block::Table(aligns, rows));
                    }
                }
                TagEnd::Emphasis => b.italic = b.italic.saturating_sub(1),
                TagEnd::Strong => b.bold = b.bold.saturating_sub(1),
                TagEnd::Strikethrough => b.strike = b.strike.saturating_sub(1),
                TagEnd::Link => {
                    b.link_stack.pop();
                }
                TagEnd::Image => {
                    if let Some(img) = b.image.take() {
                        b.images.push(img);
                    }
                }
                _ => {}
            },
            Event::Text(t) => b.text(&t, false),
            Event::Code(t) => b.text(&t, true),
            Event::InlineMath(t) | Event::DisplayMath(t) => b.text(&t, true),
            Event::Html(t) => b.text(&t, false),
            Event::InlineHtml(t) => {
                if t.trim_start_matches('<')
                    .trim_start_matches('/')
                    .starts_with("br")
                {
                    b.text("\n", false);
                }
            }
            Event::SoftBreak => b.text(" ", false),
            Event::HardBreak => b.text("\n", false),
            Event::FootnoteReference(label) => b.text(&format!("[{label}]"), false),
            Event::Rule => {
                b.flush();
                b.push_block(Block::Rule);
            }
            Event::TaskListMarker(checked) => {
                if let Some((Frame::Item(task), _)) = b.stack.last_mut() {
                    *task = Some(checked);
                }
            }
        }
    }
    b.flush();
    while b.stack.len() > 1 {
        b.close_frame();
    }
    let blocks = b.stack.pop().unwrap().1;
    Doc {
        blocks: b.top_starts.into_iter().zip(blocks).collect(),
        links: b.links,
    }
}

fn is_html_comment(s: &str) -> bool {
    s.starts_with("<!--") && s.ends_with("-->")
}

fn heading_level(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// GitHub-style heading anchor.
pub fn slug(spans: &[Span]) -> String {
    let text: String = spans.iter().map(|s| s.text.as_str()).collect();
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top(src: &str) -> Vec<Block> {
        parse(src).blocks.into_iter().map(|(_, b)| b).collect()
    }

    #[test]
    fn tight_list_items_become_paragraphs() {
        let blocks = top("- a\n- [x] b\n  - c\n");
        let Block::List(None, items) = &blocks[0] else {
            panic!()
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].task, Some(true));
        assert!(matches!(items[1].blocks[0], Block::Paragraph(_)));
        assert!(matches!(items[1].blocks[1], Block::List(..)));
    }

    #[test]
    fn spans_carry_styles_and_links() {
        let doc = parse("a **b** `c` [d](http://x)\n");
        let (_, Block::Paragraph(spans)) = &doc.blocks[0] else {
            panic!()
        };
        assert!(spans[1].style.bold);
        assert!(spans[3].style.code);
        assert_eq!(spans[5].style.link, Some(0));
        assert_eq!(doc.links, vec!["http://x"]);
    }

    #[test]
    fn table_rows_include_header() {
        let blocks = top("| a | b |\n|---|--:|\n| 1 | 2 |\n");
        let Block::Table(aligns, rows) = &blocks[0] else {
            panic!()
        };
        assert_eq!(aligns.len(), 2);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn top_level_offsets() {
        let doc = parse("# h\n\npara\n\n```\ncode\n```\n");
        let offs: Vec<usize> = doc.blocks.iter().map(|(o, _)| *o).collect();
        assert_eq!(offs, vec![0, 5, 11]);
    }

    #[test]
    fn images_follow_paragraph() {
        let blocks = top("see ![alt](a.png) here\n");
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
        assert!(matches!(&blocks[1], Block::Image(u, a) if u == "a.png" && a == "alt"));
    }

    #[test]
    fn slugs() {
        let doc = parse("# Hello, World! v2\n");
        let (_, Block::Heading(_, s)) = &doc.blocks[0] else {
            panic!()
        };
        assert_eq!(slug(s), "hello-world-v2");
    }
}
