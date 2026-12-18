//! Which top-level blocks changed between two versions of a document.

use crate::doc::Doc;
use crate::layout::Changes;

/// The source text of each top-level block, whitespace-trimmed so that
/// reflowing blank lines alone doesn't count as a change.
pub fn sources(src: &str, doc: &Doc) -> Vec<String> {
    let starts: Vec<usize> = doc.blocks.iter().map(|(s, _)| *s).collect();
    starts
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let end = starts.get(i + 1).copied().unwrap_or(src.len());
            src.get(s..end).unwrap_or("").trim().to_string()
        })
        .collect()
}

/// Blocks of `new` not matched in `old` by a longest common subsequence, and
/// the places where blocks of `old` went missing.
pub fn changes(old: &[String], new: &[String]) -> Changes {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
    let (n, m) = (a.len(), b.len());
    // lcs[i][j]: length of the LCS of a[i..] and b[j..].
    let mut lcs = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[at(i, j)] = if a[i] == b[j] {
                lcs[at(i + 1, j + 1)] + 1
            } else {
                lcs[at(i + 1, j)].max(lcs[at(i, j + 1)])
            };
        }
    }
    let mut out = Changes::default();
    let (mut i, mut j) = (0, 0);
    let mut removed = false;
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            if removed {
                out.deleted.push(head + j);
                removed = false;
            }
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[at(i, j + 1)] >= lcs[at(i + 1, j)]) {
            out.changed.push(head + j);
            removed = false;
            j += 1;
        } else {
            removed = true;
            i += 1;
        }
    }
    if removed {
        out.deleted.push(head + m);
    }
    // Removed beside a changed block means that block was rewritten.
    let changed = &out.changed;
    out.deleted
        .retain(|&p| !changed.contains(&p) && (p == 0 || !changed.contains(&(p - 1))));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn edits_inserts_and_deletes() {
        let old = v(&["a", "b", "c", "d"]);
        assert_eq!(changes(&old, &old), Changes::default());
        let c = changes(&old, &v(&["a", "B", "c", "d"]));
        assert_eq!((c.changed, c.deleted), (vec![1], vec![]));
        let c = changes(&old, &v(&["a", "b", "x", "c", "d"]));
        assert_eq!((c.changed, c.deleted), (vec![2], vec![]));
        let c = changes(&old, &v(&["a", "c", "d"]));
        assert_eq!((c.changed, c.deleted), (vec![], vec![1]));
        let c = changes(&old, &v(&["a", "b", "c"]));
        assert_eq!((c.changed, c.deleted), (vec![], vec![3]));
    }

    #[test]
    fn block_sources() {
        let src = "# T\n\npara one\n\n- a\n- b\n";
        let doc = crate::doc::parse(src);
        assert_eq!(sources(src, &doc), v(&["# T", "para one", "- a\n- b"]));
    }
}
