//! Which top-level blocks changed between two versions of a document.

use std::collections::HashMap;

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
    let mut out = Changes::default();
    let (mut i, mut j) = (0, 0);
    for (next_i, next_j) in matches(a, b).into_iter().chain([(a.len(), b.len())]) {
        if next_j > j {
            out.changed.extend(head + j..head + next_j);
        } else if next_i > i {
            out.deleted.push(head + j);
        }
        (i, j) = (next_i + 1, next_j + 1);
    }
    out
}

struct Match {
    old: usize,
    new: usize,
    before: Option<usize>,
}

/// The pairs of a longest common subsequence, by the Hunt–Szymanski algorithm:
/// https://en.wikipedia.org/wiki/Hunt%E2%80%93Szymanski_algorithm
fn matches(a: &[String], b: &[String]) -> Vec<(usize, usize)> {
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, block) in b.iter().enumerate() {
        places.entry(block).or_default().push(j);
    }
    let mut found: Vec<Match> = Vec::new();
    let (mut ends, mut ends_at): (Vec<usize>, Vec<usize>) = Default::default();
    for (old, block) in a.iter().enumerate() {
        let places = places.get(block.as_str()).map_or(&[][..], Vec::as_slice);
        let mut len = (places.last()).map_or(0, |new| ends.partition_point(|end| end < new));
        for &new in places.iter().rev() {
            while len > 0 && ends[len - 1] >= new {
                len -= 1;
            }
            if ends.get(len) == Some(&new) {
                continue;
            }
            let before = len.checked_sub(1).map(|shorter| ends_at[shorter]);
            if len == ends.len() {
                ends.push(new);
                ends_at.push(found.len());
            } else {
                (ends[len], ends_at[len]) = (new, found.len());
            }
            found.push(Match { old, new, before });
        }
    }
    let last = ends_at.last().copied();

    let mut pairs: Vec<(usize, usize)> = std::iter::successors(last, |&at| found[at].before)
        .map(|at| (found[at].old, found[at].new))
        .collect();
    pairs.reverse();
    pairs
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

    fn by_table(old: &[String], new: &[String]) -> Changes {
        let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let tail = old[head..]
            .iter()
            .rev()
            .zip(new[head..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let (a, b) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
        let (n, m) = (a.len(), b.len());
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
        let changed = &out.changed;
        out.deleted
            .retain(|&p| !changed.contains(&p) && (p == 0 || !changed.contains(&(p - 1))));
        out
    }

    #[test]
    fn as_much_is_kept_as_by_comparing_every_pair() {
        let mut seed = 7u64;
        let mut random = |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for round in 0..4000 {
            let kinds = 1 + random(12);
            let doc = |random: &mut dyn FnMut(u64) -> u64| -> Vec<String> {
                (0..random(14)).map(|_| random(kinds).to_string()).collect()
            };
            let (old, new) = (doc(&mut random), doc(&mut random));
            let (got, want) = (changes(&old, &new), by_table(&old, &new));
            assert_eq!(
                got.changed.len(),
                want.changed.len(),
                "{round}: {old:?} {new:?}"
            );
            let mut left = old.iter();
            let kept = (0..new.len()).filter(|j| !got.changed.contains(j));
            for j in kept {
                assert!(
                    left.any(|block| *block == new[j]),
                    "{round}: {old:?} {new:?}"
                );
            }
            for p in &got.deleted {
                assert!(!got.changed.contains(p) && (*p == 0 || !got.changed.contains(&(p - 1))));
            }
        }
    }

    #[test]
    fn a_unique_block_is_matched_as_by_comparing_every_pair() {
        let old: Vec<String> = (0..60).map(|i| i.to_string()).collect();
        for step in 2..9 {
            let new: Vec<String> = (0..60)
                .filter(|i| i % step != 0)
                .map(|i| {
                    if i % 7 == 3 {
                        format!("new {i}")
                    } else {
                        i.to_string()
                    }
                })
                .collect();
            assert_eq!(changes(&old, &new), by_table(&old, &new));
        }
    }
}
