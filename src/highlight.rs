//! Syntax colours for fenced code, from tree-sitter grammars. Building a
//! language's highlighter (compiling its query) costs up to ~30 ms, so it is
//! done once per process, on a background thread (`warm`) while the viewer
//! starts; until then that language's code is drawn plain. Highlighting itself
//! is fast and results are cached by block content, so a reload re-highlights
//! only code that changed. Untagged blocks and unknown languages stay plain.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::ops::Range;
use std::os::unix::net::UnixStream;
use std::sync::OnceLock;

use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

use crate::canvas::Rgb;
use crate::doc::{Block, Doc};
use crate::theme::Syntax;

/// Capture names the grammars' queries use; a capture takes the longest
/// name it starts with (`function.method` is `function`).
const NAMES: [&str; 29] = [
    "attribute",
    "boolean",
    "comment",
    "conditional",
    "constant",
    "constant.builtin",
    "constructor",
    "embedded",
    "escape",
    "field",
    "function",
    "function.builtin",
    "function.macro",
    "keyword",
    "label",
    "method",
    "number",
    "operator",
    "preproc",
    "property",
    "punctuation",
    "punctuation.special",
    "repeat",
    "string",
    "string.escape",
    "string.special",
    "tag",
    "type",
    "variable.builtin",
];

/// The colour for capture `NAMES[i]`; None keeps the code's own colour.
pub fn color(s: &Syntax, i: usize) -> Option<Rgb> {
    Some(match NAMES.get(i)? {
        &"attribute" | &"constructor" | &"label" | &"type" => s.kind,
        &"boolean" | &"constant" | &"constant.builtin" | &"number" => s.number,
        &"comment" => s.comment,
        &"escape" | &"string.escape" | &"string.special" => s.escape,
        &"function" | &"function.builtin" | &"method" | &"tag" => s.function,
        &"conditional" | &"function.macro" | &"keyword" | &"preproc" | &"repeat" => s.keyword,
        &"operator" | &"punctuation.special" => s.operator,
        &"field" | &"property" => s.property,
        &"punctuation" => s.punctuation,
        &"string" => s.string,
        &"variable.builtin" => s.builtin,
        _ => return None,
    })
}

const LANGS: [&str; 11] = [
    "rust",
    "bash",
    "python",
    "json",
    "toml",
    "nix",
    "javascript",
    "typescript",
    "tsx",
    "yaml",
    "lua",
];

/// The grammar for a fence tag, as an index into `LANGS`.
fn language(tag: &str) -> Option<usize> {
    Some(match tag {
        "rust" | "rs" => 0,
        "bash" | "sh" | "shell" | "zsh" => 1,
        "python" | "py" | "python3" => 2,
        "json" | "jsonc" => 3,
        "toml" => 4,
        "nix" => 5,
        "javascript" | "js" | "jsx" | "mjs" | "cjs" => 6,
        "typescript" | "ts" | "mts" | "cts" => 7,
        "tsx" => 8,
        "yaml" | "yml" => 9,
        "lua" => 10,
        _ => return None,
    })
}

static CONFIGS: [OnceLock<Option<HighlightConfiguration>>; LANGS.len()] =
    [const { OnceLock::new() }; LANGS.len()];

/// Language `l`'s highlighter: built now if `build`, else only if ready.
fn config(l: usize, build: bool) -> Option<&'static HighlightConfiguration> {
    let cell = &CONFIGS[l];
    if build {
        cell.get_or_init(|| configure(LANGS[l])).as_ref()
    } else {
        cell.get()?.as_ref()
    }
}

/// Languages `doc`'s code uses whose highlighters aren't built yet.
pub fn missing(doc: &Doc) -> Vec<usize> {
    fn walk<'a>(blocks: impl IntoIterator<Item = &'a Block>, out: &mut Vec<usize>) {
        for b in blocks {
            match b {
                Block::Code(Some(tag), _) => {
                    if let Some(l) = language(tag)
                        && CONFIGS[l].get().is_none()
                        && !out.contains(&l)
                    {
                        out.push(l);
                    }
                }
                Block::Quote(_, inner) => walk(inner, out),
                Block::List(_, items) => {
                    for item in items {
                        walk(&item.blocks, out);
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(doc.blocks.iter().map(|(_, b)| b), &mut out);
    out
}

/// Builds `langs`' highlighters on background threads. The returned socket
/// becomes readable once they are ready.
pub fn warm(langs: Vec<usize>) -> Option<UnixStream> {
    if langs.is_empty() {
        return None;
    }
    let (ready, mut done) = UnixStream::pair().ok()?;
    std::thread::spawn(move || {
        // One thread per language: the wait is the slowest, not the sum.
        let builders: Vec<_> = langs
            .into_iter()
            .map(|l| std::thread::spawn(move || config(l, true).is_some()))
            .collect();
        for b in builders {
            let _ = b.join();
        }
        let _ = done.write_all(&[1]);
    });
    Some(ready)
}

/// Waits up to `limit` for a `warm` to finish; true if it did.
pub fn wait(ready: &UnixStream, limit: std::time::Duration) -> bool {
    use std::io::Read;
    let _ = ready.set_read_timeout(Some(limit.max(std::time::Duration::from_micros(1))));
    let done = (&*ready).read(&mut [0]).is_ok_and(|n| n == 1);
    let _ = ready.set_read_timeout(None);
    done
}

/// Builds `langs`' highlighters now, for rendering without an event loop.
pub fn build(langs: &[usize]) {
    for &l in langs {
        config(l, true);
    }
}

fn configure(lang: &str) -> Option<HighlightConfiguration> {
    use tree_sitter_javascript as js;
    use tree_sitter_typescript as ts;
    // TypeScript's query only adds to JavaScript's; its own patterns go first
    // so they win. JavaScript's grammar parses JSX too.
    let javascript = || format!("{}\n{}", js::HIGHLIGHT_QUERY, js::JSX_HIGHLIGHT_QUERY);
    let typescript = || format!("{}\n{}", ts::HIGHLIGHTS_QUERY, js::HIGHLIGHT_QUERY);
    let (language, query): (tree_sitter::Language, std::borrow::Cow<str>) = match lang {
        "rust" => (
            tree_sitter_rust::LANGUAGE.into(),
            tree_sitter_rust::HIGHLIGHTS_QUERY.into(),
        ),
        "bash" => (
            tree_sitter_bash::LANGUAGE.into(),
            tree_sitter_bash::HIGHLIGHT_QUERY.into(),
        ),
        "python" => (
            tree_sitter_python::LANGUAGE.into(),
            tree_sitter_python::HIGHLIGHTS_QUERY.into(),
        ),
        "json" => (
            tree_sitter_json::LANGUAGE.into(),
            tree_sitter_json::HIGHLIGHTS_QUERY.into(),
        ),
        "toml" => (
            tree_sitter_toml_ng::LANGUAGE.into(),
            tree_sitter_toml_ng::HIGHLIGHTS_QUERY.into(),
        ),
        "nix" => (
            tree_sitter_nix::LANGUAGE.into(),
            tree_sitter_nix::HIGHLIGHTS_QUERY.into(),
        ),
        "javascript" => (js::LANGUAGE.into(), javascript().into()),
        "typescript" => (ts::LANGUAGE_TYPESCRIPT.into(), typescript().into()),
        "tsx" => (
            ts::LANGUAGE_TSX.into(),
            format!("{}\n{}", typescript(), js::JSX_HIGHLIGHT_QUERY).into(),
        ),
        "yaml" => (
            tree_sitter_yaml::LANGUAGE.into(),
            tree_sitter_yaml::HIGHLIGHTS_QUERY.into(),
        ),
        "lua" => (
            tree_sitter_lua::LANGUAGE.into(),
            tree_sitter_lua::HIGHLIGHTS_QUERY.into(),
        ),
        _ => return None,
    };
    let mut config = HighlightConfiguration::new(language, lang, &query, "", "").ok()?;
    config.configure(&NAMES);
    Some(config)
}

/// Byte ranges of the code and the capture (index into `NAMES`) each has.
pub type Ranges = Vec<(Range<usize>, usize)>;

#[derive(Default)]
struct State {
    highlighter: Option<Highlighter>,
    cache: HashMap<u64, Ranges>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Results kept before the cache is dropped and rebuilt.
const CACHE_MAX: usize = 512;

/// Highlights `code` from a block tagged `tag`; None for unknown languages,
/// ones not built yet, or code the grammar can't take.
pub fn highlight(tag: &str, code: &str) -> Option<Ranges> {
    let lang = language(tag)?;
    let mut hasher = DefaultHasher::new();
    (lang, code).hash(&mut hasher);
    let key = hasher.finish();
    STATE.with_borrow_mut(|st| {
        if let Some(r) = st.cache.get(&key) {
            return Some(r.clone());
        }
        let State { highlighter, cache } = st;
        let config = config(lang, false)?;
        let highlighter = highlighter.get_or_insert_with(Highlighter::new);
        let events = highlighter
            .highlight(config, code.as_bytes(), None, None, |_| None)
            .ok()?;
        let (mut out, mut stack) = (Vec::new(), Vec::new());
        for event in events {
            match event.ok()? {
                HighlightEvent::HighlightStart(h) => stack.push(h.0),
                HighlightEvent::HighlightEnd => {
                    stack.pop();
                }
                HighlightEvent::Source { start, end } => {
                    if let Some(&h) = stack.last() {
                        out.push((start..end, h));
                    }
                }
            }
        }
        if cache.len() >= CACHE_MAX {
            cache.clear();
        }
        cache.insert(key, out.clone());
        Some(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(tag: &str, code: &str) -> Vec<(String, &'static str)> {
        build(&(0..LANGS.len()).collect::<Vec<_>>());
        highlight(tag, code)
            .unwrap()
            .into_iter()
            .map(|(r, i)| (code[r].to_string(), NAMES[i]))
            .collect()
    }

    #[test]
    fn every_language_highlights() {
        let samples = [
            ("rust", "fn main() { let x = 1; }", "fn"),
            ("sh", "echo \"hi\" # note", "# note"),
            ("py", "def f(): return 'a'", "def"),
            ("json", "{\"a\": true}", "true"),
            ("toml", "[a]\nb = 1", "1"),
            ("nix", "{ pkgs, ... }: pkgs.hello", "hello"),
            ("js", "const a = 'x'; // c", "const"),
            ("ts", "let n: number = 1;", "number"),
            ("tsx", "const e = <div>{n}</div>;", "div"),
            ("yml", "key: [1, true]", "true"),
            ("lua", "local function f() return nil end", "function"),
        ];
        for (tag, code, word) in samples {
            let got = names(tag, code);
            assert!(got.iter().any(|(t, _)| t == word), "{tag}: {got:?}");
        }
        assert!(highlight("cobol", "x").is_none());
    }

    #[test]
    fn warms_in_the_background() {
        use std::io::Read;
        let doc = crate::doc::parse("> ```toml\n> a = 1\n> ```\n\n- ```nix\n  x\n  ```\n");
        let langs = missing(&doc);
        assert!(langs.iter().all(|l| [4, 5].contains(l)), "{langs:?}");
        if let Some(mut ready) = warm(langs) {
            let mut b = [0];
            ready.read_exact(&mut b).unwrap();
        }
        assert!(missing(&doc).is_empty());
        assert!(highlight("toml", "a = 1").is_some());
    }

    #[test]
    fn rust_captures() {
        let got = names("rust", "// hi\nfn f() -> u8 { 1 }");
        assert!(got.contains(&("// hi".into(), "comment")));
        assert!(got.contains(&("fn".into(), "keyword")));
        assert!(got.contains(&("u8".into(), "type")));
        assert!(
            got.iter()
                .any(|(t, n)| t == "1" && (n.starts_with("constant") || *n == "number"))
        );
    }
}
