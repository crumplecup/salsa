#![cfg(all(feature = "persistence", feature = "accumulator"))]

//! The work that keeping the results of a flip does grows with the size of what was read, and not with how many results read it.
//!
//! A chain of queries, each reading the one before and making a tracked output, has every result read a longer prefix of the same
//! inputs. Keeping the results by what they read walked and encoded that prefix again for each: the work of the chain was the square
//! of its length, where the same number of results that share one leaf did work in proportion to their number.
//!
//! The work is counted in serializations of an input value, as the number that matters across builds and machines.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Storage};
use serde::{Deserialize, Serialize};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Input>
    + salsa::Has<Output<'static>>
    + salsa::Has<Diagnostic>
    + salsa::Has<native>
{
}

impl Needs for Db {}

static SERIALIZATIONS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Value(usize);

impl Serialize for Value {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SERIALIZATIONS.fetch_add(1, Ordering::Relaxed);
        self.0.serialize(serializer)
    }
}

#[salsa::input(persist)]
struct Input {
    value: Value,
    previous: Option<salsa::Detached<Input, Db>>,
}

#[salsa::tracked(persist)]
struct Output<'db> {
    #[tracked]
    value: usize,
}

/// Registered and never emitted to: its being registered is what makes results that make outputs eligible to be kept.
#[salsa::accumulator]
#[derive(Debug)]
struct Diagnostic;

#[salsa::tracked(returns(copy))]
fn native<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<usize, salsa::Stopped> {
    let input = query.slotted(input);
    let previous = match *Input::previous_in(input, query) {
        Some(previous) => *{
            let arg = query.attach(previous).unwrap();
            native::in_query(query, arg)
        }?,
        None => 0,
    };
    let output = {
        let arg = previous + Input::value_in(input, query).0;
        Output::new_in(query, arg)
    };
    Ok(*Output::value_in(output.slotted(), query))
}

/// What `native` gives for the input.
fn native_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    input: salsa::Detached<Input, Db>,
) -> usize {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(input).unwrap();
                native::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

#[salsa::db(jars(Input, Output<'static>, Diagnostic, native))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl Database for Db {}

/// How many times an input value is serialized while the results of `count` inputs are kept: a chain, or inputs that all read the first.
fn serializations_keeping(count: usize, chain: bool) -> usize {
    keeping(count, chain).0
}

/// What keeping the results of `count` inputs does: encodings, and what else the pass counts.
fn keeping(count: usize, chain: bool) -> (usize, salsa::plumbing::KeepWork) {
    let (mut db, mut outside) = Db::open();
    let mut inputs = Vec::new();
    for _ in 0..count {
        let previous = if chain { inputs.last() } else { inputs.first() }.copied();
        inputs.push(
            outside
                .session(&db, |session| {
                    let made = Input::new_in(session, Value(1), previous).key();
                    session.detach(made)
                })
                .unwrap(),
        );
    }
    db.record_memo_layer(&mut outside);
    for (index, input) in inputs.iter().enumerate() {
        let expected = if chain {
            index + 1
        } else {
            usize::from(index > 0) + 1
        };
        assert_eq!(native_of(&mut outside, &db, *input), expected);
    }
    SERIALIZATIONS.store(0, Ordering::Relaxed);
    let pass = salsa::plumbing::KeepPass::begin();
    salsa::PersistenceExt::keep_variants_in(&db, &mut outside, &pass);
    let serializations = SERIALIZATIONS.load(Ordering::Relaxed);
    let _ = db.end_memo_layer(&mut outside);
    assert_eq!(salsa::PersistenceExt::kept_idle_since(&db).len(), count);
    (serializations, pass.work())
}

/// What of a pass's work the tests ask about.
struct KeepNumbers {
    contributor_nodes: u64,
    snapshot_headers: u64,
    read_nodes: u64,
}

impl KeepNumbers {
    fn of((contributor_nodes, snapshot_headers, read_nodes): (u64, u64, u64)) -> Self {
        KeepNumbers {
            contributor_nodes,
            snapshot_headers,
            read_nodes,
        }
    }
}

/// Two for each input: its value and the input it reads are read as two fields, and the number of an input is of the whole input.
const PER_INPUT: usize = 2;

#[test]
fn the_values_that_keeping_reads_are_encoded_once_however_many_results_read_them() {
    const TEST: &str =
        "the_values_that_keeping_reads_are_encoded_once_however_many_results_read_them";
    // Each case counts on a storage of its own, so each is in a process of its own.
    let mut cases = Vec::new();
    for count in [16, 32, 64, 128] {
        cases.push((count, true));
        cases.push((count, false));
    }
    let counted = process::each(TEST, &cases, |&(count, chain)| {
        serializations_keeping(count, chain)
    });
    for count in [16, 32, 64, 128] {
        // A chain has every result read the prefix before it, and a star has every result read one leaf; each read value is encoded
        // for the pass, and so the work does not depend on how the results share it.
        let at = |chain: bool| {
            let case = cases.iter().position(|&c| c == (count, chain)).unwrap();
            counted[case]
        };
        assert_eq!(at(true), PER_INPUT * count, "a chain of {count}");
        assert_eq!(at(false), PER_INPUT * count, "a star of {count}");
    }
}

/// Keeps the results of one shape and size, for a profile: `KEEP_CHAIN=1 KEEP_COUNT=256`. Ignored: it measures, and checks nothing.
#[test]
#[ignore = "a probe for a profile of one case; see docs/planning/variant-retention-sharing.md"]
fn probe_keeping_one_case() {
    let count = std::env::var("KEEP_COUNT")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(256);
    let chain = std::env::var("KEEP_CHAIN").is_ok_and(|chain| chain != "0");
    eprintln!(
        "PROBE chain={chain} count={count} encodings={}",
        serializations_keeping(count, chain)
    );
}

#[test]
fn the_queries_that_results_forward_to_are_resolved_once_however_many_results_read_them() {
    const TEST: &str =
        "the_queries_that_results_forward_to_are_resolved_once_however_many_results_read_them";
    // Each case counts on a storage of its own, so each is in a process of its own.
    let mut cases = Vec::new();
    for count in [16, 32, 64, 128, 256] {
        cases.push((count, true));
        cases.push((count, false));
    }
    let work = process::each(TEST, &cases, |&(count, chain)| {
        let work = keeping(count, chain).1;
        (
            work.contributor_nodes,
            work.snapshot_headers,
            work.read_nodes,
        )
    });
    for count in [16, 32, 64, 128, 256] {
        let of = |chain: bool| {
            let case = cases.iter().position(|&c| c == (count, chain)).unwrap();
            work[case]
        };
        let chain = KeepNumbers::of(of(true));
        let star = KeepNumbers::of(of(false));
        // Each query that is read through is resolved once for the pass: a chain has one for each result but the last, and in a star the one
        // leaf that every result reads is one.
        assert_eq!(
            chain.contributor_nodes,
            count as u64 - 1,
            "a chain of {count}"
        );
        assert_eq!(star.contributor_nodes, 1, "a star of {count}");
        // Each result's memo is read once to build its node, however many results read it.
        assert_eq!(chain.snapshot_headers, count as u64, "a chain of {count}");
        assert_eq!(star.snapshot_headers, count as u64, "a star of {count}");
        // What a query that is not saved read is worked out once for the pass: a chain has one for each result but the last, and a star one.
        assert_eq!(chain.read_nodes, count as u64 - 1, "a chain of {count}");
        assert_eq!(star.read_nodes, 1, "a star of {count}");
    }
}
