//! Shared sequence alignment helpers for document, table, list, and math
//! comparison.

use std::hash::Hash;
use std::ops::Range;
use std::time::{Duration, Instant};

use similar::{Algorithm, DiffOp, DiffTag};

/// How long one call of the diff algorithm may run before it returns a
/// result that is correct but not minimal.
const TIME_LIMIT: Duration = Duration::from_millis(500);

/// Two items are only paired if their similarity is at least this high.
/// Otherwise the old item is shown as deleted and the new one as added.
const PAIR_THRESHOLD: f64 = 0.4;

/// The largest number of item pairs whose similarity is computed in one
/// changed region. Larger regions are shown as deleted and then added.
const MAX_PAIRS: usize = 10_000;

/// Wraps an optional comparison key so that items without a key never
/// compare equal to any other item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Keyed<K> {
    Key(K),
    UniqueOld(usize),
    UniqueNew(usize),
}

impl<K> Keyed<K> {
    pub fn old(index: usize, key: Option<K>) -> Self {
        key.map_or(Self::UniqueOld(index), Self::Key)
    }

    pub fn new(index: usize, key: Option<K>) -> Self {
        key.map_or(Self::UniqueNew(index), Self::Key)
    }
}

/// Runs `algorithm` on `old` and `new`, bounded by both `deadline` and the
/// per-call [`TIME_LIMIT`].
pub fn diff_slices<T: Hash + Eq>(
    algorithm: Algorithm,
    old: &[T],
    new: &[T],
    deadline: Instant,
) -> Vec<DiffOp> {
    let deadline = deadline.min(Instant::now() + TIME_LIMIT);
    similar::capture_diff_slices_deadline(algorithm, old, new, Some(deadline))
}

/// A stretch of the old and new sequences that is either equal or changed.
pub enum Region {
    Equal {
        old: Range<usize>,
        new: Range<usize>,
    },
    Change {
        old: Range<usize>,
        new: Range<usize>,
    },
}

/// Groups diff operations into alternating equal and changed regions.
pub fn regions(ops: &[DiffOp]) -> Vec<Region> {
    let mut regions = Vec::new();
    let mut pending: Option<(Range<usize>, Range<usize>)> = None;
    for op in ops {
        if op.tag() == DiffTag::Equal {
            if let Some((old, new)) = pending.take() {
                regions.push(Region::Change { old, new });
            }
            regions.push(Region::Equal {
                old: op.old_range(),
                new: op.new_range(),
            });
        } else {
            let (old, new) = (op.old_range(), op.new_range());
            pending = Some(match pending {
                Some((o, n)) => (o.start..old.end, n.start..new.end),
                None => (old, new),
            });
        }
    }
    if let Some((old, new)) = pending {
        regions.push(Region::Change { old, new });
    }
    regions
}

/// The fraction of the two sequences that the diff found equal, from 0 to 1.
pub fn similarity(ops: &[DiffOp], old_len: usize, new_len: usize) -> f64 {
    if old_len + new_len == 0 {
        return 1.0;
    }
    let equal: usize = ops
        .iter()
        .filter(|op| op.tag() == DiffTag::Equal)
        .map(|op| op.new_range().len())
        .sum();
    2.0 * equal as f64 / (old_len + new_len) as f64
}

pub fn key_similarity<T: Hash + Eq>(old: &[T], new: &[T], deadline: Instant) -> f64 {
    if Instant::now() >= deadline {
        return 0.0;
    }
    let (shorter, longer) = (old.len().min(new.len()), old.len().max(new.len()));
    if longer == 0 {
        return 1.0;
    }
    // Each matched key counts twice in the similarity. If the shorter list
    // cannot reach the threshold even when fully matched, skip the diff.
    let best_possible = 2.0 * shorter as f64 / (shorter + longer) as f64;
    if best_possible < PAIR_THRESHOLD {
        return 0.0;
    }
    let ops = diff_slices(Algorithm::Myers, old, new, deadline);
    similarity(&ops, old.len(), new.len())
}

/// One step of an alignment between old and new items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pair {
    Old(usize),
    New(usize),
    Both(usize, usize),
}

/// Pairs old items with new items, keeping their order and maximising the
/// total similarity. Pairs below [`PAIR_THRESHOLD`] are not formed. Where an
/// old and a new item are both unpaired, the old one comes first.
pub fn align(old_len: usize, new_len: usize, score: impl Fn(usize, usize) -> f64) -> Vec<Pair> {
    if old_len * new_len > MAX_PAIRS || old_len == 0 || new_len == 0 {
        let olds = (0..old_len).map(Pair::Old);
        return olds.chain((0..new_len).map(Pair::New)).collect();
    }

    // `best[i][j]` is the highest total similarity when aligning the first
    // `i` old items with the first `j` new items. `step[i][j]` records the
    // last step of that alignment.
    let width = new_len + 1;
    let mut best = vec![0.0f64; (old_len + 1) * width];
    let mut step = vec![Pair::Old(0); (old_len + 1) * width];
    for i in 0..=old_len {
        for j in 0..=new_len {
            let here = i * width + j;
            if i == 0 && j == 0 {
                continue;
            }
            // Prefer taking a new item on the way back, so that unpaired
            // old items come first in the result.
            let mut choice = if j > 0 {
                (best[here - 1], Pair::New(j - 1))
            } else {
                (f64::NEG_INFINITY, Pair::New(0))
            };
            if i > 0 && best[here - width] > choice.0 {
                choice = (best[here - width], Pair::Old(i - 1));
            }
            if i > 0 && j > 0 {
                let s = score(i - 1, j - 1);
                if s >= PAIR_THRESHOLD && best[here - width - 1] + s > choice.0 {
                    choice = (best[here - width - 1] + s, Pair::Both(i - 1, j - 1));
                }
            }
            (best[here], step[here]) = choice;
        }
    }

    let mut pairs = Vec::with_capacity(old_len + new_len);
    let (mut i, mut j) = (old_len, new_len);
    while i > 0 || j > 0 {
        let pair = step[i * width + j];
        match pair {
            Pair::Old(_) => i -= 1,
            Pair::New(_) => j -= 1,
            Pair::Both(..) => {
                i -= 1;
                j -= 1;
            }
        }
        pairs.push(pair);
    }
    pairs.reverse();
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_similar_items_and_keeps_order() {
        let scores = [[0.9, 0.0], [0.0, 0.0]];
        let pairs = align(2, 2, |i, j| scores[i][j]);
        assert_eq!(pairs, vec![Pair::Both(0, 0), Pair::Old(1), Pair::New(1)]);
    }

    #[test]
    fn unpaired_old_items_come_first() {
        let pairs = align(1, 1, |_, _| 0.0);
        assert_eq!(pairs, vec![Pair::Old(0), Pair::New(0)]);
    }
}
