//! Shared sequence alignment helpers for preamble, document, table, list, and
//! math comparison.

use std::hash::Hash;
use std::ops::Range;
use std::time::Duration;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::time::Instant;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use similar::Instant;
use similar::{Algorithm, DiffOp, DiffTag};

/// Each call of the diff algorithm may use at most one twentieth of the
/// total budget, which is 500 ms at the 10-second default.
const PER_CALL_SHARE: u32 = 20;

/// Two items are only paired if their similarity is at least this high.
/// Otherwise the old item is shown as deleted and the new one as added.
const PAIR_THRESHOLD: f64 = 0.4;

/// The largest number of item pairs whose similarity is computed in one
/// changed region. Larger regions are shown as deleted and then added.
const MAX_PAIRS: usize = 10_000;

/// Time budget for all alignment searches in one comparison.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    deadline: Option<Instant>,
    per_call: Option<Duration>,
}

impl Budget {
    /// Starts a budget of `time_limit`, or an unlimited budget when
    /// `time_limit` is `None`.
    pub fn new(time_limit: Option<Duration>) -> Self {
        let Some(limit) = time_limit else {
            return Self {
                deadline: None,
                per_call: None,
            };
        };
        let Some(deadline) = Instant::now().checked_add(limit) else {
            return Self {
                deadline: None,
                per_call: None,
            };
        };
        Self {
            deadline: Some(deadline),
            per_call: Some(limit / PER_CALL_SHARE),
        }
    }

    /// A budget whose deadline has already passed, for tests.
    #[cfg(test)]
    pub fn expired() -> Self {
        let past = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        Self {
            deadline: Some(past),
            per_call: Some(Duration::ZERO),
        }
    }

    /// Returns the budget for the line-by-line comparison of the preamble.
    /// It may take twice the usual share of one call, which is one second at
    /// the 10-second default, as the preamble had before the limit became
    /// configurable. The overall deadline still applies.
    pub fn for_preamble(self) -> Self {
        Self {
            per_call: self.per_call.map(|share| share.saturating_mul(2)),
            ..self
        }
    }

    /// Returns true once the overall deadline has passed.
    pub fn is_expired(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() > d)
    }

    /// Returns the deadline for one call of the diff algorithm, combining
    /// the overall deadline and the per-call share.
    fn call_deadline(&self) -> Option<Instant> {
        let call = self.per_call.and_then(|d| Instant::now().checked_add(d));
        match (self.deadline, call) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }
}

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

/// Runs `algorithm` on `old` and `new`, bounded by `budget`.
pub fn diff_slices<T: Hash + Eq>(
    algorithm: Algorithm,
    old: &[T],
    new: &[T],
    budget: Budget,
) -> Vec<DiffOp> {
    similar::capture_diff_slices_deadline(algorithm, old, new, budget.call_deadline())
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
    // The lengths are added as floating-point numbers, which cannot
    // overflow.
    let total = old_len as f64 + new_len as f64;
    if total == 0.0 {
        return 1.0;
    }
    let equal: usize = ops
        .iter()
        .filter(|op| op.tag() == DiffTag::Equal)
        .map(|op| op.new_range().len())
        .sum();
    2.0 * equal as f64 / total
}

pub fn key_similarity<T: Hash + Eq>(old: &[T], new: &[T], budget: Budget) -> f64 {
    if budget.is_expired() {
        return 0.0;
    }
    let (shorter, longer) = (old.len().min(new.len()), old.len().max(new.len()));
    if longer == 0 {
        return 1.0;
    }
    // Each matched key counts twice in the similarity. If the shorter list
    // cannot reach the threshold even when fully matched, skip the diff.
    let best_possible = 2.0 * shorter as f64 / (shorter as f64 + longer as f64);
    if best_possible < PAIR_THRESHOLD {
        return 0.0;
    }
    let ops = diff_slices(Algorithm::Myers, old, new, budget);
    similarity(&ops, old.len(), new.len())
}

/// Returns true if pairing every old item with every new item would mean
/// more than [`MAX_PAIRS`] pairs. The product saturates, so that huge
/// lengths count as too many instead of wrapping around to a small number.
fn too_many_pairs(old_len: usize, new_len: usize) -> bool {
    old_len.saturating_mul(new_len) > MAX_PAIRS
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
    if too_many_pairs(old_len, new_len) || old_len == 0 || new_len == 0 {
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
    fn the_preamble_gets_one_second_at_the_default() {
        let budget = Budget::new(Some(Duration::from_secs(10)));
        assert_eq!(budget.per_call, Some(Duration::from_millis(500)));
        let preamble = budget.for_preamble();
        assert_eq!(preamble.per_call, Some(Duration::from_secs(1)));
        assert_eq!(preamble.deadline, budget.deadline);
        // No limit stays no limit.
        let unlimited = Budget::new(None).for_preamble();
        assert_eq!((unlimited.deadline, unlimited.per_call), (None, None));
    }

    #[test]
    fn huge_regions_count_as_too_many_pairs_instead_of_overflowing() {
        assert!(!too_many_pairs(100, 100));
        assert!(too_many_pairs(100, 101));
        // These products wrap around to zero or one without saturation.
        assert!(too_many_pairs(
            1 << (usize::BITS / 2),
            1 << (usize::BITS / 2)
        ));
        assert!(too_many_pairs(usize::MAX, usize::MAX));
        assert_eq!(similarity(&[], usize::MAX, usize::MAX), 0.0);
    }

    #[test]
    fn unpaired_old_items_come_first() {
        let pairs = align(1, 1, |_, _| 0.0);
        assert_eq!(pairs, vec![Pair::Old(0), Pair::New(0)]);
    }

    #[test]
    fn budget_scales_per_call_share_and_handles_unbounded_and_overflow() {
        let unlimited = Budget::new(None);
        assert!(unlimited.deadline.is_none());
        assert!(unlimited.per_call.is_none());
        assert!(!unlimited.is_expired());
        assert!(unlimited.call_deadline().is_none());

        let ten = Budget::new(Some(Duration::from_secs(10)));
        assert_eq!(ten.per_call, Some(Duration::from_millis(500)));
        assert!(!ten.is_expired());
        assert!(ten.call_deadline().unwrap() < ten.deadline.unwrap());

        let two = Budget::new(Some(Duration::from_secs(2)));
        assert_eq!(two.per_call, Some(Duration::from_millis(100)));

        // When the overall deadline is closer than the per-call share,
        // call_deadline caps at the overall deadline.
        let soon = Instant::now() + Duration::from_millis(50);
        let capped = Budget {
            deadline: Some(soon),
            per_call: Some(Duration::from_secs(5)),
        };
        assert_eq!(capped.call_deadline(), Some(soon));

        let overflow = Budget::new(Some(Duration::MAX));
        assert!(overflow.deadline.is_none());
        assert!(overflow.per_call.is_none());

        let expired = Budget::expired();
        assert!(expired.is_expired());
        assert_eq!(key_similarity(&["a", "b"], &["a", "b"], expired), 0.0);
    }
}
