//! The typing reveal: after a reload, the edited lines of changed blocks
//! appear left to right as if typed. The new pixels are uploaded once; each
//! frame only places the revealed part of the tiles, so it costs a few
//! placement commands rather than an upload.

use std::time::{Duration, Instant};

use crate::layout::TextRow;

const CHARS_PER_SEC: f32 = 600.0;
const MIN_SECS: f32 = 0.12;
const MAX_SECS: f32 = 1.0;

/// A band of rows being typed: typing starts at `from` (text left of it was
/// already there) and ends at `right`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    top: f32,
    bottom: f32,
    from: f32,
    right: f32,
}

pub struct Reveal {
    rows: Vec<Row>,
    total: f32,
    start: Instant,
    dur: Duration,
}

/// A horizontal band of the page, `[top, bottom)` in page pixels, shown left
/// of `cut` (`f32::INFINITY`: all of it).
pub type Segment = (u32, u32, f32);

/// Where typing starts in `new`, or None if the row is unchanged: rows at
/// the same place in the old layout keep their common prefix.
fn typing_from(old: &[TextRow], new: &TextRow) -> Option<f32> {
    let same = old
        .iter()
        .find(|o| (o.top - new.top).abs() < 0.5 && (o.left - new.left).abs() < 0.5);
    let Some(o) = same else {
        return Some(new.left);
    };
    if o.text == new.text {
        return None;
    }
    let prefix: usize = o
        .text
        .chars()
        .zip(new.text.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    new.glyphs
        .iter()
        .find(|(start, _)| *start >= prefix)
        .map(|(_, x)| *x)
}

impl Reveal {
    /// Types the rows of `new` (the changed blocks' rows) that differ from
    /// `old` (every row of the previous layout). `ch` is an average character
    /// width, for the typing speed. None if there is nothing to type.
    pub fn new(old: &[TextRow], new: &[TextRow], ch: f32) -> Option<Self> {
        let mut rows: Vec<Row> = new
            .iter()
            .filter_map(|n| {
                let from = typing_from(old, n)?;
                (n.right > from).then_some(Row {
                    top: n.top,
                    bottom: n.bottom,
                    from,
                    right: n.right,
                })
            })
            .collect();
        rows.sort_by(|a, b| a.top.total_cmp(&b.top).then(a.from.total_cmp(&b.from)));
        // Rows sharing a band (table cells) are typed as one sweep.
        let mut merged: Vec<Row> = Vec::new();
        for r in rows {
            match merged.last_mut() {
                Some(m) if r.top < m.bottom - 1.0 => {
                    m.bottom = m.bottom.max(r.bottom);
                    m.from = m.from.min(r.from);
                    m.right = m.right.max(r.right);
                }
                _ => merged.push(r),
            }
        }
        let total: f32 = merged.iter().map(|r| r.right - r.from).sum();
        if total <= 0.0 {
            return None;
        }
        let secs = (total / ch.max(1.0) / CHARS_PER_SEC).clamp(MIN_SECS, MAX_SECS);
        Some(Reveal {
            rows: merged,
            total,
            start: Instant::now(),
            dur: Duration::from_secs_f32(secs),
        })
    }

    pub fn done(&self, now: Instant) -> bool {
        now.duration_since(self.start) >= self.dur
    }

    /// The bands covering page rows `[top, bottom)` at time `now`.
    pub fn segments(&self, top: u32, bottom: u32, now: Instant) -> Vec<Segment> {
        let t = now.duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32();
        self.segments_at(self.total * t.min(1.0), top, bottom)
    }

    /// The bands covering `[top, bottom)` once `revealed` pixels are typed.
    fn segments_at(&self, revealed: f32, top: u32, bottom: u32) -> Vec<Segment> {
        let mut out: Vec<Segment> = Vec::new();
        let mut push = |s: Segment| match out.last_mut() {
            Some(l) if l.2 == f32::INFINITY && s.2 == f32::INFINITY && l.1 == s.0 => l.1 = s.1,
            _ if s.1 > s.0 => out.push(s),
            _ => {}
        };
        let (mut y, mut left) = (top, revealed);
        for r in &self.rows {
            let w = r.right - r.from;
            let cut = if left >= w {
                f32::INFINITY
            } else {
                r.from + left.max(0.0)
            };
            left -= w;
            let (a, b) = (
                r.top.round().max(0.0) as u32,
                r.bottom.round().max(0.0) as u32,
            );
            if b <= y || a >= bottom {
                continue;
            }
            if a > y {
                push((y, a, f32::INFINITY));
            }
            let e = b.min(bottom);
            push((a.max(y), e, cut));
            y = y.max(e);
        }
        if y < bottom {
            push((y, bottom, f32::INFINITY));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(top: f32, left: f32, text: &str) -> TextRow {
        TextRow {
            top,
            bottom: top + 20.0,
            left,
            right: left + 10.0 * text.len() as f32,
            text: text.into(),
            glyphs: (0..text.len())
                .map(|i| (i, left + 10.0 * i as f32))
                .collect(),
        }
    }

    #[test]
    fn types_only_what_changed() {
        let old = [row(0.0, 0.0, "same"), row(20.0, 0.0, "hello world")];
        let new = [
            row(0.0, 0.0, "same"),
            row(20.0, 0.0, "hello there"),
            row(40.0, 0.0, "new"),
        ];
        let r = Reveal::new(&old, &new, 10.0).unwrap();
        // "hello " is kept: typing starts at x = 60; the new row types from 0.
        assert_eq!(r.rows[0].from, 60.0);
        assert_eq!(r.rows[1].from, 0.0);
        assert_eq!(r.total, 50.0 + 30.0);
        assert!(Reveal::new(&old, &old, 10.0).is_none());
    }

    #[test]
    fn segments_cut_the_typed_row() {
        let old = [row(20.0, 0.0, "hello world")];
        let new = [row(20.0, 0.0, "hello there"), row(40.0, 0.0, "new")];
        let r = Reveal::new(&old, &new, 10.0).unwrap();
        let inf = f32::INFINITY;
        assert_eq!(
            r.segments_at(0.0, 0, 100),
            vec![(0, 20, inf), (20, 40, 60.0), (40, 60, 0.0), (60, 100, inf)]
        );
        assert_eq!(
            r.segments_at(70.0, 0, 100),
            vec![(0, 40, inf), (40, 60, 20.0), (60, 100, inf)]
        );
        assert_eq!(r.segments_at(80.0, 0, 100), vec![(0, 100, inf)]);
        assert_eq!(
            r.segments_at(0.0, 30, 50),
            vec![(30, 40, 60.0), (40, 50, 0.0)]
        );
    }
}
