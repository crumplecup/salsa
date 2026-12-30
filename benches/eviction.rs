//! Compares eviction policies across cache-hit overhead and eviction cost.
//!
//! Large multi-revision workloads and concurrent hit-path contention are
//! measured by `eviction_walltime`, letting these bounded workloads use CPU and
//! memory instrumentation.
//!
//! Every benchmark includes `NoEviction` as the policy-free baseline for how
//! cheap the workload could be without eviction bookkeeping or capacity-driven
//! recomputation.
//!
//! A plain `main` and one case to a process (a storage is one to a process).

use std::hint::black_box;

use salsa::Database as _;

#[path = "eviction/support.rs"]
mod support;

use support::{Benchmark, Item, Policy, access_all, prewarm, setup, timed};

/// One case to a process, as a storage is one to a process: the case, and the policy (`no_eviction`, `lru` or `sieve`). The whole
/// process is counted, the set-up with it; `support::timed` is what a profiler can toggle on to count the timed part alone.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let policy = Policy::named(args.get(1).expect("a policy"));
    match args.first().map(String::as_str).expect("a case") {
        "fast_path" => fast_path(policy),
        "disabled_eviction" => disabled_eviction(policy),
        "fast_path_and_sweep" => fast_path_and_sweep(policy),
        "fill_and_evict" => fill_and_evict(policy),
        other => panic!("unknown case {other}"),
    }
}

/// Measures the overhead each eviction policy adds to repeated cache hits.
///
/// ```text
/// prewarm: A B C ... (1,024 entries)
/// timed:   A B C ... | A B C ... | ...
/// ```
///
/// Hot query results are often reused many times within one revision, so even
/// small per-hit costs can add up. Every result remains resident, which isolates
/// hit-path bookkeeping. `NoEviction` shows the tracked-query cost without an
/// eviction policy.
fn fast_path(policy: Policy) {
    policy.bench(Hits { capacity: 1_024 });
}

/// Measures cache-hit overhead after disabling eviction at runtime.
///
/// ```text
/// capacity: 0
/// prewarm:  A B C ... (1,024 entries)
/// timed:    A B C ... | A B C ... | ...
/// ```
///
/// Setting capacity to zero disables an eviction policy without changing the
/// tracked function. This measures the remaining disabled-policy branch on the
/// hit path. `NoEviction` is the policy-free reference for how cheap this path
/// could be.
fn disabled_eviction(policy: Policy) {
    policy.bench(Hits { capacity: 0 });
}

/// Measures the cost of enforcing capacity when the working set already fits.
///
/// ```text
/// prewarm: A B C ... (1,024 entries)
/// timed:   A B C ... -> enforce capacity 1,024 -> no victim
/// ```
///
/// A capacity check should be cheap when no victim is needed. The benchmark
/// reads a fully resident working set and then triggers a sweep, separating
/// steady-state sweep bookkeeping from victim selection and destruction.
fn fast_path_and_sweep(policy: Policy) {
    policy.bench(Sweep::Prewarmed);
}

/// Measures the cost of exceeding capacity and evicting the excess entries.
///
/// ```text
/// timed: empty -> A B C ... (320 entries) -> enforce capacity 256
///                                             `-> evict 64
/// ```
///
/// The cache starts empty, admits 320 entries into a capacity of 256, and then
/// enforces that capacity. This includes admission, eager or lazy victim
/// selection, and value destruction. `NoEviction` provides the computation
/// baseline; setup and final database destruction remain outside timing.
fn fill_and_evict(policy: Policy) {
    policy.bench(Sweep::Cold);
}

struct Hits {
    capacity: usize,
}

impl Benchmark for Hits {
    fn run<I: Item>(self) {
        let (db, items, mut outside) = setup::<I>(self.capacity, 1_024);
        prewarm(&mut outside, &db, &items);
        timed(|| black_box(access_all(&mut outside, &db, items.iter().copied())));
    }
}

enum Sweep {
    Prewarmed,
    Cold,
}

impl Benchmark for Sweep {
    fn run<I: Item>(self) {
        let (mut db, items, mut outside) = match self {
            Self::Cold => setup::<I>(256, 320),
            Self::Prewarmed => {
                let (db, items, mut outside) = setup::<I>(1_024, 1_024);
                prewarm(&mut outside, &db, &items);
                (db, items, outside)
            }
        };
        timed(|| {
            let result = access_all(&mut outside, &db, items.iter().copied());
            db.trigger_lru_eviction(&mut outside);
            black_box(result)
        });
    }
}
