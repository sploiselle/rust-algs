//! Joining any number of sorted inputs on one key: all at once with a binary
//! heap, the same while skipping what can't match, or two at a time.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::collections::binary_heap::PeekMut;

use super::merge::merge_join;

/// Joins any number of inputs sorted by key: for each key every input holds,
/// in key order, calls `emit` with a slice whose `i`-th row is input `i`'s row
/// with that key. With two inputs it is [`merge_join`]; with none it emits
/// nothing.
///
/// It is a k-way merge: a min-heap of each input's next key says which input
/// is furthest behind in O(log k), and its working memory is O(k). Unsorted
/// inputs lose matches. An input that repeats a key can also put its second
/// row at that key in another input's slot, emitting a tuple that isn't a
/// match. Debug builds panic on either, in the rows the merge reads.
///
/// The heap holds a clone of each input's next key, not a reference to it. A
/// sift compares its way down the heap, and each comparison's outcome picks
/// the next entry to read. Through a reference, every one of those steps
/// reads the entry and then the key it points to; with the key in the entry,
/// it reads the entry alone. So it suits keys that are cheap to clone.
pub fn multiway_merge_join<K: Ord + Clone, V>(
    inputs: &[&[(K, V)]],
    mut emit: impl FnMut(&[&(K, V)]),
) {
    let k = inputs.len();
    let mut rest = inputs.to_vec();
    let mut picked = Vec::with_capacity(k);
    // Each input's next key and the input it came from, smallest key on top.
    let mut heads = BinaryHeap::with_capacity(k);
    for (i, rows) in rest.iter().enumerate() {
        if let Some((key, _)) = rows.first() {
            heads.push(Reverse((key.clone(), i)));
        }
    }
    // Once any input runs out, no later key is in all of them.
    while k > 0 && heads.len() == k {
        let key = heads.peek().unwrap().0.0.clone();
        // Take the row at `key` from each input whose next key it is. Ties on
        // the key come off the heap by input, so `picked` is in input order.
        picked.clear();
        while let Some(mut top) = heads.peek_mut()
            && top.0.0 == key
        {
            let i = top.0.1;
            let rows = rest[i];
            picked.push(&rows[0]);
            rest[i] = &rows[1..];
            match rest[i].first() {
                Some((next, _)) => {
                    debug_assert!(*next > key, "input {i}'s keys don't strictly increase");
                    // Replace the top in place: one sift down, when `top` drops.
                    *top = Reverse((next.clone(), i));
                }
                None => drop(PeekMut::pop(top)),
            }
        }
        // Only a key every input has joins.
        if picked.len() == k {
            emit(&picked);
        }
    }
}

/// Rows [`multiway_skip_join`] steps over one at a time before it gallops:
/// the row it wants is usually near.
const STEPS: usize = 8;

/// [`multiway_merge_join`], skipping what can't match: it emits the same
/// tuples in the same order, and needs its inputs sorted with no key twice,
/// as that join does.
///
/// Beside the heap of each input's next key, it holds the largest of those
/// keys. No smaller key can be in every input, and that changes both of the
/// heap's cases:
///
/// - While the heap's top is below the largest, the top's input can't match
///   until it reaches it. So the input moves straight there, and the heap
///   sifts once however many rows that passes, where the merge sifts once a
///   row.
/// - When the top is the largest, every input is at that key. It joins, every
///   input moves on a row, and the `k` new keys are made a heap again in
///   O(k), where the merge sifts `k` times, O(k log k).
///
/// It doesn't visit every key, so unlike the merge it can't be made to emit
/// the keys only some inputs hold.
pub fn multiway_skip_join<K: Ord + Clone, V>(
    inputs: &[&[(K, V)]],
    mut emit: impl FnMut(&[&(K, V)]),
) {
    let k = inputs.len();
    let mut rest = inputs.to_vec();
    if k == 0 || rest.iter().any(|rows| rows.is_empty()) {
        return;
    }
    let mut picked = Vec::with_capacity(k);
    // Each input's next key and the input it came from, smallest key on top.
    let mut heads: BinaryHeap<_> = rest
        .iter()
        .enumerate()
        .map(|(i, rows)| Reverse((rows[0].0.clone(), i)))
        .collect();
    // The largest of those keys: no smaller key is in every input.
    let mut largest = rest.iter().map(|rows| &rows[0].0).max().unwrap().clone();
    loop {
        let Reverse((smallest, i)) = heads.peek().unwrap();
        if *smallest < largest {
            // Input `i` can't match before `largest`: move it there.
            let i = *i;
            rest[i] = seek(rest[i], &largest);
            // Once any input runs out, no later key is in all of them.
            let Some((next, _)) = rest[i].first() else {
                return;
            };
            // It is at `largest` or past it, so its key is the largest now.
            largest = next.clone();
            // Replace the top's key in place: one sift down.
            heads.peek_mut().unwrap().0.0 = next.clone();
            continue;
        }
        // The smallest next key is the largest, so every input is at it.
        picked.clear();
        picked.extend(rest.iter().map(|rows| &rows[0]));
        emit(&picked);
        // Every input moves on a row, and their next keys make a new heap.
        let mut entries = std::mem::take(&mut heads).into_vec();
        for Reverse((key, i)) in &mut entries {
            rest[*i] = &rest[*i][1..];
            let Some((next, _)) = rest[*i].first() else {
                return;
            };
            debug_assert!(next > key, "input {i}'s keys don't strictly increase");
            *key = next.clone();
            if *key > largest {
                largest = key.clone();
            }
        }
        heads = BinaryHeap::from(entries);
    }
}

/// `rows` from the first row whose key is at least `target`: a row at a time
/// for [`STEPS`] rows, then galloping 1, 2, 4, … rows ahead and
/// binary-searching the last stride, as [`leapfrog_join`](super::leapfrog_join)
/// seeks.
fn seek<'a, K: Ord, V>(mut rows: &'a [(K, V)], target: &K) -> &'a [(K, V)] {
    for _ in 0..STEPS {
        match rows.first() {
            Some((key, _)) if key < target => rows = &rows[1..],
            _ => return rows,
        }
    }
    // Every row before `bound / 2` is below `target`, and `rows[bound]`, if
    // there is one, isn't.
    let mut bound = 1;
    while bound < rows.len() && rows[bound].0 < *target {
        bound *= 2;
    }
    let start = bound / 2;
    let end = rows.len().min(bound);
    &rows[start + rows[start..end].partition_point(|row| row.0 < *target)..]
}

/// Joins the inputs the way a left-deep plan of binary merge joins does when
/// it materializes each result, the last one too: the first two, then that
/// result with the third, and so on, copying every row of every tuple it
/// makes and emitting only once every join is done. It emits what
/// [`multiway_merge_join`] emits, in the same order, but how big the
/// intermediate results get depends on the order of `inputs`.
///
/// # Panics
///
/// If rows are zero-sized: it finds a tuple by where its first row is.
pub fn cascade_merge_join<K: Ord + Clone, V: Clone>(
    inputs: &[&[(K, V)]],
    mut emit: impl FnMut(&[&(K, V)]),
) {
    let Some((first, others)) = inputs.split_first() else {
        return;
    };
    // The result so far, a column per input joined: tuple `t` is row `t` of
    // every column. Each column is in key order, so the first is the result's
    // keys for the next merge.
    let mut columns = vec![first.to_vec()];
    for input in others {
        let mut next = vec![Vec::new(); columns.len() + 1];
        merge_join(&columns[0], input, |l, r| {
            // `l` is a row of the first column, so where it sits is its tuple.
            let t = columns[0].element_offset(l).unwrap();
            for (column, next) in columns.iter().zip(&mut next) {
                next.push(column[t].clone());
            }
            next[columns.len()].push(r.clone());
        });
        columns = next;
    }
    let mut picked = Vec::with_capacity(columns.len());
    for t in 0..columns[0].len() {
        picked.clear();
        picked.extend(columns.iter().map(|column| &column[t]));
        emit(&picked);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::join::testing::{Row, every_matching_tuple, many, sorted, tuples, two};
    use crate::test_util::{Counted, comparisons};
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(crate::test_util::config())]

        #[test]
        fn agrees_with_every_matching_tuple(inputs in many()) {
            let inputs: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
            let joined = tuples(|emit| multiway_merge_join(&inputs, emit));
            prop_assert_eq!(joined, every_matching_tuple(&inputs));
        }

        #[test]
        fn with_two_inputs_it_is_a_merge_join((left, right) in two()) {
            let left = sorted(left);
            let right = sorted(right);
            let joined = tuples(|emit| multiway_merge_join(&[&left, &right], emit));
            let merged = tuples(|emit| merge_join(&left, &right, |l, r| emit(&[l, r])));
            prop_assert_eq!(joined, merged);
        }

        /// Row `i` of every tuple comes from input `i`, whatever order the
        /// inputs' keys run out in.
        #[test]
        fn each_slot_holds_a_row_of_its_own_input(inputs in many()) {
            let labelled: Vec<Vec<Row>> = inputs
                .iter()
                .enumerate()
                .map(|(i, rows)| rows.iter().map(|&(key, _)| (key, i as u8)).collect())
                .collect();
            let labelled: Vec<&[Row]> = labelled.iter().map(Vec::as_slice).collect();
            for tuple in tuples(|emit| multiway_merge_join(&labelled, emit)) {
                for (i, row) in tuple.iter().enumerate() {
                    prop_assert_eq!(usize::from(row.1), i);
                }
            }
        }

        #[test]
        fn skipping_agrees_with_every_matching_tuple(inputs in many()) {
            let inputs: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
            let joined = tuples(|emit| multiway_skip_join(&inputs, emit));
            prop_assert_eq!(joined, every_matching_tuple(&inputs));
        }

        #[test]
        fn the_cascade_agrees_with_every_matching_tuple(inputs in many()) {
            let inputs: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
            let joined = tuples(|emit| cascade_merge_join(&inputs, emit));
            prop_assert_eq!(joined, every_matching_tuple(&inputs));
        }
    }

    #[test]
    fn with_one_input_it_emits_every_row() {
        let rows = [(1, 'a'), (2, 'b'), (4, 'c')];
        let mut merged = Vec::new();
        let mut cascaded = Vec::new();
        let mut skipped = Vec::new();
        multiway_merge_join(&[&rows], |tuple| merged.push(*tuple[0]));
        multiway_skip_join(&[&rows], |tuple| skipped.push(*tuple[0]));
        cascade_merge_join(&[&rows], |tuple| cascaded.push(*tuple[0]));
        assert_eq!(merged, rows);
        assert_eq!(skipped, rows);
        assert_eq!(cascaded, rows);
    }

    #[test]
    fn with_no_inputs_it_emits_nothing() {
        let none: [&[Row]; 0] = [];
        multiway_merge_join(&none, |_| panic!("emitted a tuple of no rows"));
        multiway_skip_join(&none, |_| panic!("emitted a tuple of no rows"));
        cascade_merge_join(&none, |_| panic!("emitted a tuple of no rows"));
    }

    #[test]
    fn an_empty_input_joins_to_nothing() {
        let rows: [Row; 3] = [(1, 0), (2, 1), (3, 2)];
        let inputs: [&[Row]; 3] = [&rows, &[], &rows];
        multiway_merge_join(&inputs, |_| panic!("an input had no rows"));
        multiway_skip_join(&inputs, |_| panic!("an input had no rows"));
        cascade_merge_join(&inputs, |_| panic!("an input had no rows"));
    }

    /// It stops as soon as one input runs out: the short input's ten keys,
    /// not the long inputs' 65,536, bound the work.
    #[test]
    fn stops_once_any_input_runs_out() {
        let short: Vec<(Counted, ())> = (0..10).map(|i| (Counted(i), ())).collect();
        let long: Vec<(Counted, ())> = (0..65_536).map(|i| (Counted(i), ())).collect();
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(&[&short, &long, &long], |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 10);
        assert!(made < 200, "{made} comparisons");
    }

    /// Ten keys spread through the middle input: the skipping join moves the
    /// other two from one to the next, where the merge reads every key of
    /// both up to the last of them.
    #[test]
    fn skipping_reads_what_can_match_and_little_else() {
        let all: Vec<(Counted, ())> = (0..65_536).map(|i| (Counted(i), ())).collect();
        let ten: Vec<(Counted, ())> = (0..10).map(|i| (Counted(i * 6_553 + 17), ())).collect();
        let inputs: [&[(Counted, ())]; 3] = [&all, &ten, &all];
        let (skipped, from_skipping) = comparisons(|| {
            let mut emitted = 0;
            multiway_skip_join(&inputs, |_| emitted += 1);
            emitted
        });
        let (merged, from_merging) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(&inputs, |_| emitted += 1);
            emitted
        });
        assert_eq!(from_skipping, 10);
        assert_eq!(from_merging, 10);
        assert!(skipped < 2_000, "skipping made {skipped} comparisons");
        assert!(merged > 250_000, "the merge made only {merged} comparisons");
    }

    /// When every input has every key there is nothing to skip, and a round
    /// costs a comparison or two an input, not a sift each.
    #[test]
    fn a_round_every_input_is_in_costs_a_few_comparisons_an_input() {
        let rows: Vec<(Counted, ())> = (0..1_024).map(|i| (Counted(i), ())).collect();
        let inputs = vec![rows.as_slice(); 64];
        let (skipped, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_skip_join(&inputs, |_| emitted += 1);
            emitted
        });
        let (merged, _) = comparisons(|| multiway_merge_join(&inputs, |_| {}));
        assert_eq!(emitted, 1_024);
        let per_row = |made: u64| made as f64 / (64.0 * 1_024.0);
        assert!(
            per_row(skipped) < 4.0,
            "{} comparisons a row",
            per_row(skipped)
        );
        assert!(
            per_row(merged) > 8.0,
            "the merge made only {} a row",
            per_row(merged)
        );
    }

    /// Unchecked, input 0's second row would take input 1's slot, and the
    /// join would emit a tuple for a key input 1 doesn't hold.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "input 0's keys don't strictly increase")]
    fn refuses_a_repeated_key_in_debug_builds() {
        let inputs: [&[Row]; 2] = [&[(1, 0), (1, 1)], &[(2, 16)]];
        multiway_merge_join(&inputs, |_| {});
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "input 1's keys don't strictly increase")]
    fn refuses_an_unsorted_input_in_debug_builds() {
        let inputs: [&[Row]; 2] = [&[(1, 0), (2, 1)], &[(1, 2), (0, 3)]];
        multiway_merge_join(&inputs, |_| {});
    }
}
