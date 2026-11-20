//! The inputs the joins run on.
//!
//! Every workload is seeded from its name and an instance number, so
//! filtering, reordering or adding cases never changes another case's rows,
//! and a sorted copy holds exactly the rows of the input it was sorted from.
//! Instances of a workload differ only in their seeds: other rows, in the same
//! counts but for how [`sparse`] splits its rows between inputs. See
//! [`harness::ROTATION_ROWS`]. Every payload is a fresh draw from the workload's
//! generator, so none repeats.
//!
//! Each generator is `#[inline]`, and nothing outside a bench target calls
//! one. So a generator's code is in a binary only if that binary's group
//! uses it. What the generators share (the generator of numbers, the
//! structs, the sort and the count) is ordinary code in every binary.
//!
//! [`harness::ROTATION_ROWS`]: crate::harness::ROTATION_ROWS

use std::ops::Deref;

use crate::{Row, mix};

/// The keys [`dense`] and [`sparse`] spread across their inputs, about one row
/// each, so the input size stays put as `k` grows. [`half_shared`] spreads as
/// many rows.
pub const MULTIWAY_ROWS: usize = 1 << 20;

/// How many rows further into its allocation each input of a [`Multi`] starts
/// than the one before: 4,160 bytes, a quarter of a page and a cache line.
///
/// A large `Vec` starts on a page boundary, so inputs made a `Vec` each all
/// start at the same offset in a page, and inputs of one size sit a whole
/// number of pages apart. A join that walks `k` of them in step then reads
/// `k` addresses that differ only in their high bits, and its time per row
/// grows with `k` for no reason in the join: [`dense_aligned`] keeps that
/// layout, to measure it. In runs made to pick this, any distance from about
/// 4 KiB up did as well as any other, for both joins.
pub const STAGGER: usize = 260;

/// Rows on the large side of [`small_side`], however many the small side has.
const LARGE_SIDE: usize = 1 << 16;

/// SplitMix64: a counter stepped by the golden ratio, scrambled by [`mix`].
/// The state never repeats within 2^64 steps and `mix` is a bijection, so no
/// two outputs of one generator are equal.
pub struct Rng(u64);

impl Rng {
    /// A generator seeded with the FNV-1a hash of `name`.
    pub fn seeded(name: &str) -> Self {
        let hash = name.bytes().fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3)
        });
        Self(hash)
    }

    /// The next number.
    pub fn next_u64(&mut self) -> u64 {
        let out = mix(self.0);
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        out
    }

    /// A number in `0..n`, by scaling rather than `%`, which needs no division.
    pub fn below(&mut self, n: u64) -> u64 {
        ((u128::from(self.next_u64()) * u128::from(n)) >> 64) as u64
    }

    /// The generator for instance `instance` of the workload called `name`.
    /// Instance 0's seed is the name alone.
    fn instance(name: &str, instance: usize) -> Self {
        match instance {
            0 => Self::seeded(name),
            _ => Self::seeded(&format!("{name}#{instance}")),
        }
    }

    /// Puts `xs` in a uniformly random order (Fisher–Yates).
    pub fn shuffle<T>(&mut self, xs: &mut [T]) {
        for i in (1..xs.len()).rev() {
            let j = self.below(i as u64 + 1) as usize;
            xs.swap(i, j);
        }
    }
}

/// Two inputs, as generated and sorted by key, and how many pairs they join to.
#[derive(Debug, PartialEq, Eq)]
pub struct Binary {
    pub left: Vec<Row>,
    pub right: Vec<Row>,
    /// `left` sorted by key, made before any timing: it stands for an index.
    pub left_sorted: Vec<Row>,
    pub right_sorted: Vec<Row>,
    /// How many pairs an inner join of the two emits.
    pub expected: u64,
}

impl Binary {
    fn new(left: Vec<Row>, right: Vec<Row>) -> Self {
        let (left_sorted, right_sorted) = (sorted(left.clone()), sorted(right.clone()));
        let expected = matches(&[&left_sorted, &right_sorted]);
        Self {
            left,
            right,
            left_sorted,
            right_sorted,
            expected,
        }
    }
}

/// One input's rows, `lead` rows into the allocation that holds them.
#[derive(Debug, PartialEq, Eq)]
pub struct Input {
    buffer: Vec<Row>,
    lead: usize,
}

impl Input {
    /// `rows` as they are if `lead` is 0, and otherwise copied in after `lead`
    /// rows of padding.
    fn new(rows: Vec<Row>, lead: usize) -> Self {
        if lead == 0 {
            return Self { buffer: rows, lead };
        }
        let mut buffer = Vec::with_capacity(lead + rows.len());
        buffer.resize(lead, (0, 0));
        buffer.extend(rows);
        Self { buffer, lead }
    }
}

impl Deref for Input {
    type Target = [Row];

    fn deref(&self) -> &[Row] {
        &self.buffer[self.lead..]
    }
}

/// Inputs to an n-way join, each sorted by key, and how many tuples they join
/// to.
#[derive(Debug, PartialEq, Eq)]
pub struct Multi {
    pub inputs: Vec<Input>,
    pub expected: u64,
}

impl Multi {
    /// The inputs, each [`STAGGER`] rows further into its allocation than the
    /// one before.
    fn new(inputs: Vec<Vec<Row>>) -> Self {
        Self::laid_out(inputs, STAGGER)
    }

    /// The inputs, input `i` starting `i * stagger` rows into its allocation.
    fn laid_out(inputs: Vec<Vec<Row>>, stagger: usize) -> Self {
        let sorted: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
        let expected = matches(&sorted);
        let inputs = inputs
            .into_iter()
            .enumerate()
            .map(|(i, rows)| Input::new(rows, i * stagger))
            .collect();
        Self { inputs, expected }
    }
}

/// Two inputs of `n` rows that share half their keys: `n / 2` keys in both,
/// and `n / 2` more in each alone, from `0..3n / 2`, each input shuffled. A
/// shared key joins to one pair, so they join to `n / 2` pairs.
#[inline]
pub fn one_to_one(n: usize, instance: usize) -> Binary {
    let mut rng = Rng::instance(&format!("one_to_one/{n}"), instance);
    let (mut left, mut right) = two_sides(&mut rng, n, n / 2);
    rng.shuffle(&mut left);
    rng.shuffle(&mut right);
    let left = with_payloads(&mut rng, left);
    let right = with_payloads(&mut rng, right);
    Binary::new(left, right)
}

/// `m` rows against 65,536, each of the `m` keys one of the 65,536, both
/// sides shuffled: so few rows on one side that a nested loop compares each
/// row of the other only `m` times, where a hash join looks each one up once.
#[inline]
pub fn small_side(m: usize, instance: usize) -> Binary {
    let mut rng = Rng::instance(&format!("small_side/{m}"), instance);
    let mut keys: Vec<u64> = (0..LARGE_SIDE as u64).collect();
    rng.shuffle(&mut keys);
    let small = with_payloads(&mut rng, keys[..m].to_vec());
    // Again, so the small side's keys aren't the first the large side holds.
    rng.shuffle(&mut keys);
    let large = with_payloads(&mut rng, keys);
    Binary::new(small, large)
}

/// `k` inputs that each hold every key in `0..2^20 / k` once: every key is in
/// every input, so every key joins.
#[inline]
pub fn dense(k: usize, instance: usize) -> Multi {
    Multi::new(dense_rows(k, instance))
}

/// [`dense`]'s rows, each input at the start of an allocation of its own, as
/// a `Vec` an input lays them out: see [`STAGGER`].
#[inline]
pub fn dense_aligned(k: usize, instance: usize) -> Multi {
    Multi::laid_out(dense_rows(k, instance), 0)
}

/// The rows of [`dense`]'s inputs.
#[inline]
fn dense_rows(k: usize, instance: usize) -> Vec<Vec<Row>> {
    let mut rng = Rng::instance(&format!("dense/{k}"), instance);
    let keys = (MULTIWAY_ROWS / k) as u64;
    (0..k)
        .map(|_| with_payloads(&mut rng, (0..keys).collect()))
        .collect()
}

/// `k` inputs that share only every 1,024th key in `0..2^20`. Each of the
/// rest is in one input, drawn uniformly, so the inputs interleave and only
/// 1,024 keys join. Each input's size is drawn too, so instances differ in
/// how the rows split between inputs, but not in how many there are in all.
#[inline]
pub fn sparse(k: usize, instance: usize) -> Multi {
    let mut rng = Rng::instance(&format!("sparse/{k}"), instance);
    let mut inputs = vec![Vec::new(); k];
    for key in 0..MULTIWAY_ROWS as u64 {
        if key % 1024 == 0 {
            for input in &mut inputs {
                input.push((key, rng.next_u64()));
            }
        } else {
            let input = rng.below(k as u64) as usize;
            inputs[input].push((key, rng.next_u64()));
        }
    }
    Multi::new(inputs)
}

/// `k` inputs of `2^20 / k` rows each. Half of an input's keys are in every
/// input and the other half are its own: [`one_to_one`], for `k` inputs. So
/// every join of them keeps half an input's rows, and they join to
/// `2^19 / k` tuples. The keys are `0..`, shuffled: the shared ones, then
/// each input's own.
///
/// Every size is exact rather than drawn, as [`selective`]'s are, so a
/// binary plan's Vecs grow the same way in every instance.
#[inline]
pub fn half_shared(k: usize, instance: usize) -> Multi {
    let mut rng = Rng::instance(&format!("half_shared/{k}"), instance);
    let rows = MULTIWAY_ROWS / k;
    let shared = rows / 2;
    let own = rows - shared;
    let mut keys: Vec<u64> = (0..(shared + k * own) as u64).collect();
    rng.shuffle(&mut keys);
    let (both, rest) = keys.split_at(shared);
    let inputs = rest
        .chunks(own)
        .map(|own| sorted(with_payloads(&mut rng, [both, own].concat())))
        .collect();
    Multi::new(inputs)
}

/// Three inputs, in an order that's bad for a binary plan. A and B have `n`
/// rows each and share `3n / 4` keys, so A⋈B is `3n / 4` pairs. C has
/// `n / 4096` of those keys, so all three join to `n / 4096` tuples, one for
/// each row of C.
///
/// Every size is exact rather than drawn, so where A⋈B falls against the
/// powers of two a binary plan's Vecs grow through, halfway from `n / 2` to
/// `n`, doesn't change from one `n` to the next.
#[inline]
pub fn selective(n: usize, instance: usize) -> Multi {
    let mut rng = Rng::instance(&format!("selective/{n}"), instance);
    let (a, b) = two_sides(&mut rng, n, 3 * n / 4);
    // A's keys start with the shared ones, in a random order.
    let c = sorted(with_payloads(&mut rng, a[..n / 4096].to_vec()));
    let a = sorted(with_payloads(&mut rng, a));
    let b = sorted(with_payloads(&mut rng, b));
    Multi::new(vec![a, b, c])
}

/// Keys for two inputs of `n` rows that share `shared` of them, from
/// `0..2n - shared`: the shared keys, in a random order, then each input's
/// own.
fn two_sides(rng: &mut Rng, n: usize, shared: usize) -> (Vec<u64>, Vec<u64>) {
    let mut keys: Vec<u64> = (0..(2 * n - shared) as u64).collect();
    rng.shuffle(&mut keys);
    let (both, own) = keys.split_at(shared);
    let (left, right) = own.split_at(n - shared);
    ([both, left].concat(), [both, right].concat())
}

/// Gives each key a random payload, in order.
fn with_payloads(rng: &mut Rng, keys: Vec<u64>) -> Vec<Row> {
    keys.into_iter().map(|key| (key, rng.next_u64())).collect()
}

/// `rows` sorted by key.
fn sorted(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_unstable_by_key(|row| row.0);
    rows
}

/// How many tuples an inner join of `inputs` emits: how many keys of the
/// first every other input holds. It looks each one up rather than running
/// any join under test.
///
/// # Panics
///
/// If an input isn't sorted by key, or holds a key twice: the joins take
/// neither.
fn matches(inputs: &[&[Row]]) -> u64 {
    for rows in inputs {
        assert!(
            rows.is_sorted_by(|a, b| a.0 < b.0),
            "an input's keys don't strictly increase"
        );
    }
    let Some((first, others)) = inputs.split_first() else {
        return 0;
    };
    let held = |rows: &[Row], key| rows.binary_search_by_key(&key, |row| row.0).is_ok();
    first
        .iter()
        .filter(|row| others.iter().all(|rows| held(rows, row.0)))
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashSet};

    fn keys(rows: &[Row]) -> BTreeSet<u64> {
        rows.iter().map(|row| row.0).collect()
    }

    /// Whether no two of `rows` share a key.
    fn unique(rows: &[Row]) -> bool {
        keys(rows).len() == rows.len()
    }

    /// The keys every input has.
    fn shared<T: Deref<Target = [Row]>>(inputs: &[T]) -> BTreeSet<u64> {
        let mut sets = inputs.iter().map(|rows| keys(rows));
        let first = sets.next().unwrap();
        sets.fold(first, |all, set| &all & &set)
    }

    #[test]
    fn one_to_one_shares_half_its_keys() {
        let n = 1 << 12;
        let w = one_to_one(n, 0);
        assert!(unique(&w.left) && unique(&w.right));
        assert_eq!((w.left.len(), w.right.len()), (n, n));
        let both = shared(&[w.left.clone(), w.right.clone()]);
        assert_eq!(both.len(), n / 2);
        assert_eq!(w.expected, n as u64 / 2);
        // Shuffled: the shared keys aren't bunched at either end.
        let first_half = w.left[..n / 2].iter().filter(|row| both.contains(&row.0));
        let count = first_half.count();
        assert!(
            count.abs_diff(n / 4) < n / 16,
            "{count} shared keys in the first half"
        );
    }

    #[test]
    fn small_side_matches_every_key_once() {
        for m in [1, 2, 4, 16, 64] {
            let w = small_side(m, 0);
            assert!(unique(&w.left) && unique(&w.right));
            assert_eq!((w.left.len(), w.right.len()), (m, LARGE_SIDE));
            assert!(keys(&w.left).is_subset(&keys(&w.right)));
            assert_eq!(w.expected, m as u64);
        }
    }

    #[test]
    fn the_same_name_gives_the_same_rows() {
        assert_eq!(one_to_one(1 << 10, 0), one_to_one(1 << 10, 0));
        assert_eq!(sparse(4, 3), sparse(4, 3));
    }

    #[test]
    fn instances_hold_other_rows() {
        let (a, b) = (one_to_one(1 << 10, 0), one_to_one(1 << 10, 1));
        assert_ne!(a.left, b.left);
        assert_ne!(a.right, b.right);
        let (a, b) = (small_side(4, 0), small_side(4, 1));
        assert_ne!(a.left, b.left);
        assert_ne!(a.right, b.right);
        assert_ne!(dense(4, 0), dense(4, 1));
        assert_ne!(sparse(4, 0), sparse(4, 1));
        assert_ne!(selective(1 << 12, 0), selective(1 << 12, 1));
    }

    #[test]
    fn sorted_and_unsorted_hold_the_same_rows() {
        for w in [one_to_one(1 << 12, 0), small_side(64, 0)] {
            let (mut left, mut left_sorted) = (w.left.clone(), w.left_sorted.clone());
            left.sort_unstable();
            left_sorted.sort_unstable();
            assert_eq!(left, left_sorted);
            let (mut right, mut right_sorted) = (w.right.clone(), w.right_sorted.clone());
            right.sort_unstable();
            right_sorted.sort_unstable();
            assert_eq!(right, right_sorted);
        }
    }

    #[test]
    fn payloads_never_repeat() {
        for w in [one_to_one(1 << 16, 0), small_side(64, 0)] {
            let payloads: HashSet<u64> = w.left.iter().chain(&w.right).map(|row| row.1).collect();
            assert_eq!(payloads.len(), w.left.len() + w.right.len());
        }
    }

    #[test]
    fn dense_inputs_share_every_key() {
        let w = dense(4, 0);
        let all: BTreeSet<u64> = (0..MULTIWAY_ROWS as u64 / 4).collect();
        assert!(
            w.inputs
                .iter()
                .all(|rows| unique(rows) && keys(rows) == all)
        );
        assert_eq!(w.expected, MULTIWAY_ROWS as u64 / 4);
    }

    /// At 64 inputs of 256 KiB each, every input is an allocation that starts
    /// on a page boundary, or the same few bytes past one.
    #[test]
    fn no_two_inputs_start_on_the_same_cache_line_of_a_page() {
        let w = dense(64, 0);
        let lines: BTreeSet<usize> = w
            .inputs
            .iter()
            .map(|rows| rows.as_ptr() as usize % 16_384 / 64)
            .collect();
        assert_eq!(lines.len(), 64);
    }

    #[test]
    fn dense_aligned_holds_denses_rows_at_the_start_of_each_allocation() {
        let (aligned, staggered) = (dense_aligned(8, 0), dense(8, 0));
        assert_eq!(aligned.expected, staggered.expected);
        for (a, s) in aligned.inputs.iter().zip(&staggered.inputs) {
            assert_eq!(**a, **s);
            assert_eq!(a.as_ptr(), a.buffer.as_ptr());
        }
        let offsets: BTreeSet<usize> = aligned
            .inputs
            .iter()
            .map(|rows| rows.as_ptr() as usize % 16_384)
            .collect();
        assert_eq!(offsets.len(), 1);
    }

    #[test]
    fn half_shared_inputs_share_half_of_each_inputs_keys() {
        let w = half_shared(4, 0);
        let rows = MULTIWAY_ROWS / 4;
        assert!(
            w.inputs
                .iter()
                .all(|input| unique(input) && input.len() == rows)
        );
        let shared = shared(&w.inputs);
        assert_eq!(shared.len(), rows / 2);
        assert_eq!(w.expected, rows as u64 / 2);
        // A key that isn't in every input is in one.
        let mut own = BTreeSet::new();
        for input in &w.inputs {
            for key in keys(input).difference(&shared) {
                assert!(own.insert(*key), "{key} is in two inputs, not all");
            }
        }
        assert_ne!(half_shared(4, 0), half_shared(4, 1));
    }

    #[test]
    fn sparse_inputs_share_only_every_1024th_key() {
        let w = sparse(4, 0);
        assert!(w.inputs.iter().all(|rows| unique(rows)));
        let every_1024th: BTreeSet<u64> = (0..MULTIWAY_ROWS as u64).step_by(1024).collect();
        assert_eq!(shared(&w.inputs), every_1024th);
        assert_eq!(w.expected, 1024);
        // Between them, the inputs hold every key.
        let rows: usize = w.inputs.iter().map(|rows| rows.len()).sum();
        assert_eq!(rows, MULTIWAY_ROWS + 3 * 1024);
    }

    #[test]
    fn selective_joins_far_more_two_at_a_time_than_all_three() {
        let n = 1 << 16;
        let w = selective(n, 0);
        assert!(w.inputs.iter().all(|rows| unique(rows)));
        let lens: Vec<usize> = w.inputs.iter().map(|rows| rows.len()).collect();
        assert_eq!(lens, [n, n, n / 4096]);
        assert_eq!(matches(&[&w.inputs[0], &w.inputs[1]]), 3 * n as u64 / 4);
        assert_eq!(w.expected, n as u64 / 4096);
    }

    #[test]
    #[should_panic(expected = "an input's keys don't strictly increase")]
    fn refuses_an_input_that_repeats_a_key() {
        matches(&[&[(1, 10), (1, 11)], &[(1, 20)]]);
    }
}
