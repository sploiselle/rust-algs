//! The merge joins: two sorted inputs walked side by side, and any number
//! walked at once with a heap. Each runs unchanged on [`logged`] keys and is
//! drawn on tracks.

use algs::join::{merge_join, multiway_merge_join};

use super::Figure;
use super::leapfrog::{accounts, on};
use super::logged::{self, At, Logged};
use crate::model::{
    Diagram, HeapTree, Mark, Rich, Span, Track, Tracks, TracksFrame, actor_span, rich,
};

/// The question's tables: A and B share `k1` and `k4`.
pub(super) fn question() -> (Vec<u64>, Vec<u64>) {
    (vec![0, 1, 2, 4], vec![1, 3, 4])
}

fn name(n: &'static str) -> Span {
    actor_span(n, n)
}

/// The keys every input holds, in order.
fn common(inputs: &[Vec<u64>]) -> Vec<u64> {
    inputs[0]
        .iter()
        .copied()
        .filter(|k| inputs.iter().all(|i| i.contains(k)))
        .collect()
}

/// A comparison per step: the smaller key moves past its row, and equal keys
/// join and both move.
pub(super) fn merge_join_steps() -> Figure {
    let (a, b) = question();
    let inputs = vec![a, b];
    let rows = logged::rows(&inputs);
    let log = logged::record(|| {
        merge_join(&rows[0], &rows[1], |l, r| logged::emitted([l, r]));
    });
    let label = |k: u64| Span::value(format!("k{k}"));
    let names = ["A", "B"];
    let mut d = Tracks::new(
        "A merge join compares the two heads and moves past the smaller",
        names
            .iter()
            .zip(&inputs)
            .map(|(n, k)| Track::input(n, k.clone()))
            .collect(),
    )
    .key_prefix("k");
    d.frame(TracksFrame {
        cursors: on(vec![0, 0]),
        narration: rich![
            "Each input starts at its first key: ",
            name("A"),
            " at ",
            label(inputs[0][0]),
            " and ",
            name("B"),
            " at ",
            label(inputs[1][0]),
            "."
        ],
        ..TracksFrame::default()
    });
    let mut cursors = [0usize, 0];
    let mut joined = Vec::new();
    let mut compared = 0;
    let mut moved_past = 0;
    let mut entries = log.iter().peekable();
    while let Some(e) = entries.next() {
        // Debug builds first check each input is sorted, comparing rows
        // within it; the merge only ever compares the two heads.
        let (a, b, holds) = match *e {
            Logged::Lt { a, b, .. } if a.input == b.input => continue,
            Logged::Lt { a, b, below } => (a, b, below),
            Logged::Eq { a, b, equal } => (a, b, equal),
            _ => panic!("the merge compares and emits, not {e:?}"),
        };
        compared += 1;
        let head = |input| At {
            input,
            row: cursors[input],
        };
        assert_eq!(a, head(a.input), "it compares the heads");
        assert_eq!(b, head(b.input), "it compares the heads");
        if !holds {
            // A run on one side ends, or two heads don't match: nothing moves.
            continue;
        }
        let equal = matches!(e, Logged::Eq { .. });
        let lk = inputs[0][cursors[0]];
        let rk = inputs[1][cursors[1]];
        let moved: Vec<usize> = if equal {
            let l = head(0);
            let r = head(1);
            assert_eq!(
                entries.next(),
                Some(&Logged::Emit(vec![l, r])),
                "equal keys join"
            );
            joined.push(lk);
            vec![0, 1]
        } else {
            vec![a.input]
        };
        moved_past += moved.len();
        let marks = moved
            .iter()
            .map(|&t| Mark::Jump {
                track: t,
                from: cursors[t],
                to: cursors[t] + 1,
            })
            .filter(|m| matches!(m, Mark::Jump { track, to, .. } if *to < inputs[*track].len()))
            .collect();
        for &t in &moved {
            cursors[t] += 1;
        }
        let mut narration = if equal {
            rich![
                label(lk),
                " is in both, so it's joined, and both move past it."
            ]
        } else if a.input == 0 {
            rich![
                label(lk),
                " is below ",
                label(rk),
                ", so ",
                name("A"),
                " moves past it."
            ]
        } else {
            rich![
                label(rk),
                " is below ",
                label(lk),
                ", so ",
                name("B"),
                " moves past it."
            ]
        };
        if let Some(t) = (0..2).find(|&t| cursors[t] == inputs[t].len()) {
            narration = narration
                .then(" ")
                .then(name(names[t]))
                .then(" has no rows left, so the join ends.");
        }
        d.frame(TracksFrame {
            cursors: on(cursors.to_vec()),
            target: equal.then_some((lk, true)),
            marks,
            joined: joined.clone(),
            narration,
            ..TracksFrame::default()
        });
    }
    assert_eq!(joined, common(&inputs));
    assert!(
        compared <= 3 * moved_past,
        "at most three comparisons for each row it moves past"
    );
    assert!(
        cursors.iter().zip(&inputs).any(|(&c, i)| c == i.len()),
        "it stops once an input runs out"
    );
    Figure {
        stem: "merge-join",
        diagram: Diagram::Tracks(d),
    }
}

/// A heap entry: an input's next key, and the input.
type Entry = (u64, usize);

/// What each heap operation compared, as pairs of entries.
type Compared = Vec<(Entry, Entry)>;

/// The sift down a min-heap does from `hole`: at each level the smaller
/// child, then the entry against it. Returns where the entry ends up.
fn sift_down(heap: &mut [Entry], mut hole: usize, compared: &mut Compared) -> usize {
    let end = heap.len();
    let mut child = 2 * hole + 1;
    while child + 2 <= end {
        compared.push((heap[child], heap[child + 1]));
        if heap[child + 1] <= heap[child] {
            child += 1;
        }
        compared.push((heap[hole], heap[child]));
        if heap[hole] <= heap[child] {
            return hole;
        }
        heap.swap(hole, child);
        hole = child;
        child = 2 * hole + 1;
    }
    if child + 1 == end {
        compared.push((heap[hole], heap[child]));
        if heap[child] < heap[hole] {
            heap.swap(hole, child);
            hole = child;
        }
    }
    hole
}

/// `BinaryHeap::from` a vector: every entry that has a child sifts down, the
/// last of them first.
fn heapify(heap: &mut [Entry], compared: &mut Compared) {
    for hole in (0..heap.len() / 2).rev() {
        sift_down(heap, hole, compared);
    }
}

/// The pairs, each smaller first, sorted: what was compared, whichever
/// order each comparison took its operands in.
fn pairs(c: &[(Entry, Entry)]) -> Vec<(Entry, Entry)> {
    let mut p: Vec<_> = c.iter().map(|&(x, y)| (x.min(y), x.max(y))).collect();
    p.sort();
    p
}

/// A comparison as the panel shows it, `6 C > 0 B`, ordered as the heap
/// orders entries.
fn compared_line(names: &[&'static str], (x, y): (Entry, Entry)) -> Rich {
    let entry = |(k, t): Entry| {
        rich![
            Span::value(format!("{k} ")),
            Span::value(names[t]).also("actor").with("actor", names[t])
        ]
    };
    let sign = if x < y { " < " } else { " > " };
    entry(x).then(Span::value(sign)).then(entry(y))
}

/// The leapfrog inputs joined with a heap, a step per turn of its loop. While
/// the top is below the largest next key, the top's input moves up to it and
/// its new key sifts down. When the top is the largest, the key joins, every
/// input moves on a row and their next keys make a new heap.
///
/// The drawn heap is one the figure keeps for itself, and the log holds it to
/// the code: every turn starts with the code comparing the drawn top with the
/// drawn largest, every row an input moves over is one the code compared with
/// the largest, every comparison the drawn heap makes is one the code made
/// then, and the code emits what the figure joins.
pub(super) fn heap_merge() -> Figure {
    let (names, inputs) = accounts();
    let k = inputs.len();
    let rows = logged::rows(&inputs);
    let slices: Vec<&[_]> = rows.iter().map(Vec::as_slice).collect();
    let mut log = logged::record(|| {
        multiway_merge_join(&slices, |tuple| logged::emitted(tuple.iter().copied()));
    });
    // The heap holds a clone of each key it compares. The figure draws the
    // comparisons, which name the row a key is a clone of.
    log.retain(|entry| !matches!(entry, Logged::Clone(_)));
    let entry = |at: At| -> Entry { (inputs[at.input][at.row], at.input) };
    // The comparisons through `cmp` from `i`, and where they end. Among them
    // are the heap's; the rest check an input's order or look for the largest.
    let cmps = |i: usize| -> (Compared, usize) {
        let mut c = Vec::new();
        let mut j = i;
        while let Some(Logged::Cmp { a, b, .. }) = log.get(j) {
            c.push((entry(*a), entry(*b)));
            j += 1;
        }
        (c, j)
    };
    let made_all = |drawn: &Compared, made: &Compared| {
        let made = pairs(made);
        pairs(drawn).iter().all(|pair| made.contains(pair))
    };
    let panel = |drawn: &Compared| -> Vec<Rich> {
        drawn.iter().map(|&c| compared_line(&names, c)).collect()
    };
    let key_of = |t: usize, row: usize| Span::value(inputs[t][row].to_string());

    let mut d = Tracks::new(
        "A heap join moves the input furthest behind up to the largest next key",
        names
            .iter()
            .zip(&inputs)
            .map(|(n, keys)| Track::input(n, keys.clone()))
            .collect(),
    );
    let mut cursors = vec![0; k];
    let mut heap: Vec<Entry> = (0..k).map(|t| (inputs[t][0], t)).collect();
    let mut drawn = Vec::new();
    heapify(&mut heap, &mut drawn);
    let (made, mut i) = cmps(0);
    assert!(
        made_all(&drawn, &made),
        "making the heap compares what the drawn heap does"
    );
    // `Iterator::max` keeps the last of equal keys.
    let mut largest = (0..k)
        .map(|t| At { input: t, row: 0 })
        .max_by_key(|&at| entry(at).0)
        .unwrap();
    d.frame(TracksFrame {
        cursors: on(cursors.clone()),
        target: Some((entry(largest).0, false)),
        heap: Some(HeapTree {
            entries: heap.clone(),
            new: None,
        }),
        panel: panel(&drawn),
        narration: rich![
            "The heap starts with each input's first key, smallest on top. The largest of them is ",
            name(names[largest.input]),
            "'s ",
            key_of(largest.input, largest.row),
            ", and no smaller key can be in every input."
        ],
        ..TracksFrame::default()
    });

    let mut joined = Vec::new();
    loop {
        let Some(&Logged::Lt { a, b, below }) = log.get(i) else {
            panic!("a turn starts by asking whether the top is below the largest");
        };
        i += 1;
        assert_eq!(
            entry(a),
            heap[0],
            "the drawn top is the one the code asks about"
        );
        assert_eq!(
            b, largest,
            "the drawn largest is the one the code compares it with"
        );
        let target = entry(largest).0;
        if below {
            // The top's input moves to the first key at or past the largest,
            // a row at a time: each row is compared with the largest, and a
            // debug build checks the next row against it.
            let t = a.input;
            let from = cursors[t];
            let ended = loop {
                match log.get(i) {
                    Some(&Logged::Lt { a, b, below }) if a.input == t && b == largest => {
                        assert_eq!(a.row, cursors[t], "the row compared is the input's next");
                        i += 1;
                        if !below {
                            break false;
                        }
                        cursors[t] += 1;
                    }
                    Some(Logged::Cmp { a, b, .. }) if a.input == t && b.input == t => i += 1,
                    None => break true,
                    other => panic!("moving {} up to {target}: {other:?}", names[t]),
                }
            };
            assert!(
                cursors[t] - from <= 8,
                "this figure's inputs are never galloped over"
            );
            if ended {
                assert_eq!(cursors[t], inputs[t].len());
                d.frame(TracksFrame {
                    cursors: on(cursors.clone()),
                    target: Some((target, false)),
                    joined: joined.clone(),
                    heap: Some(HeapTree {
                        entries: heap.clone(),
                        new: None,
                    }),
                    narration: rich![
                        "The top, ",
                        name(names[t]),
                        "'s ",
                        key_of(t, from),
                        ", is below ",
                        Span::value(target.to_string()),
                        ", but ",
                        name(names[t]),
                        " runs out before it gets there. No later key is in every input, and the join ends."
                    ],
                    ..TracksFrame::default()
                });
                break;
            }
            largest = At {
                input: t,
                row: cursors[t],
            };
            heap[0] = entry(largest);
            let mut drawn = Vec::new();
            let new = sift_down(&mut heap, 0, &mut drawn);
            let (made, j) = cmps(i);
            assert!(
                made_all(&drawn, &made),
                "the sift compares what the drawn heap does"
            );
            i = j;
            let mut narration = rich![
                "The top, ",
                name(names[t]),
                "'s ",
                key_of(t, from),
                ", is below ",
                Span::value(target.to_string()),
                ", so ",
                name(names[t]),
                " can't match before it. It moves straight to its first key at or past ",
                Span::value(target.to_string()),
                ", which is ",
                key_of(t, cursors[t]),
                "."
            ];
            narration = if new == 0 {
                narration.then(" That key goes in at the top and stays there.")
            } else {
                let (rk, rt) = heap[0];
                narration
                    .then(" That key goes in at the top and sifts down below ")
                    .then(name(names[rt]))
                    .then("'s ")
                    .then(Span::value(rk.to_string()))
                    .then(".")
            };
            d.frame(TracksFrame {
                cursors: on(cursors.clone()),
                target: Some((entry(largest).0, false)),
                joined: joined.clone(),
                heap: Some(HeapTree {
                    entries: heap.clone(),
                    new: Some(new),
                }),
                panel: panel(&drawn),
                narration,
                ..TracksFrame::default()
            });
            continue;
        }

        // The top is the largest, so every input is at it.
        let Some(Logged::Emit(emitted)) = log.get(i) else {
            panic!("with the top at the largest, the key joins");
        };
        i += 1;
        let here: Vec<At> = cursors
            .iter()
            .enumerate()
            .map(|(input, &row)| At { input, row })
            .collect();
        assert_eq!(emitted, &here, "the code joins the rows the figure is at");
        joined.push(target);
        // Every input moves on a row, in the order the heap's array holds
        // them, and the first to run out ends the join.
        let before = heap.clone();
        let mut ended = None;
        for e in &mut heap {
            let t = e.1;
            cursors[t] += 1;
            if cursors[t] == inputs[t].len() {
                ended = Some(t);
                break;
            }
            e.0 = inputs[t][cursors[t]];
            if e.0 > entry(largest).0 {
                largest = At {
                    input: t,
                    row: cursors[t],
                };
            }
        }
        let (made, j) = cmps(i);
        i = j;
        let narration = rich![
            "The top, ",
            name(names[a.input]),
            "'s ",
            Span::value(target.to_string()),
            ", is the largest next key, so every input is at ",
            Span::value(target.to_string()),
            " and it's joined."
        ];
        if let Some(t) = ended {
            d.frame(TracksFrame {
                cursors: on(cursors.clone()),
                target: Some((target, true)),
                joined: joined.clone(),
                heap: Some(HeapTree {
                    entries: before,
                    new: None,
                }),
                narration: narration
                    .then(" Each input moves on a row, and ")
                    .then(name(names[t]))
                    .then(" has none left. No later key is in every input, and the join ends."),
                ..TracksFrame::default()
            });
            break;
        }
        let mut drawn = Vec::new();
        heapify(&mut heap, &mut drawn);
        assert!(
            made_all(&drawn, &made),
            "making the heap again compares what the drawn heap does"
        );
        let mut narration = narration.then(" Each input moves on a row, and their next keys, ");
        for (n, t) in (0..k).enumerate() {
            let sep = match n {
                0 => "",
                n if n + 1 == k => " and ",
                _ => ", ",
            };
            narration = narration.then(sep).then(key_of(t, cursors[t]));
        }
        narration = narration
            .then(", make a new heap. The largest is ")
            .then(name(names[largest.input]))
            .then("'s ")
            .then(key_of(largest.input, largest.row))
            .then(".");
        d.frame(TracksFrame {
            cursors: on(cursors.clone()),
            target: Some((target, true)),
            joined: joined.clone(),
            heap: Some(HeapTree {
                entries: heap.clone(),
                new: None,
            }),
            panel: panel(&drawn),
            narration,
            ..TracksFrame::default()
        });
    }
    assert_eq!(i, log.len(), "the figure draws everything the code did");
    assert_eq!(joined, common(&inputs));
    Figure {
        stem: "heap-merge",
        diagram: Diagram::Tracks(d),
    }
}
