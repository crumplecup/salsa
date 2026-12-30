//! Compares eviction policies in workloads that require wall-time measurement.
//!
//! The multi-revision workloads perform enough query computation and allocation
//! to make eviction decisions observable, producing instruction traces that are
//! prohibitively expensive to simulate. The concurrent workload requires real
//! scheduling and contention.
//!
//! Every benchmark includes `NoEviction` as the policy-free baseline for how
//! cheap the workload could be without eviction bookkeeping or capacity-driven
//! recomputation.
//!
//! A plain `main` and one case to a process (a storage is one to a process). The concurrent case uses four workers.

use std::hint::black_box;

use salsa::Database as _;

#[path = "eviction/support.rs"]
mod support;

use support::{Benchmark, Db, Item, Policy, Value, access_all, prewarm, setup, timed};

const PARALLEL_WORKERS: usize = 4;

/// One case to a process, as a storage is one to a process: the case, and the policy (`no_eviction`, `lru` or `sieve`); the mixed
/// cases also take the capacity (64 or 256) and the seed of the trace (17, 42 or 99). The whole process is counted, the set-up with
/// it; `support::timed` is what a profiler can toggle on to count the timed part alone.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let policy = Policy::named(args.get(1).expect("a policy"));
    let number = |at: usize| -> u64 {
        args.get(at)
            .expect("a number")
            .parse()
            .expect("an argument is not a number")
    };
    match args.first().map(String::as_str).expect("a case") {
        "project_check_then_incremental" => project_check_then_incremental(policy),
        "scan_resistance" => scan_resistance(policy),
        "one_hit_wonders" => one_hit_wonders(policy),
        "mixed_access" => mixed_access(policy, number(2) as usize, number(3)),
        "phase_change" => phase_change(policy, number(2) as usize, number(3)),
        "parallel_fast_path" => parallel_fast_path(policy),
        other => panic!("unknown case {other}"),
    }
}

/// Measures a large initial working set followed by small incremental working sets.
///
/// ```text
/// capacity: 256
/// Pn = entry n; repeat(Pn, 64) = 64 consecutive accesses to that entry
///
/// initial revision (1,024 distinct entries):
/// repeat(P0, 64), repeat(P1, 64), ..., repeat(P1023, 64)
///
/// ---- revision boundary ----
///
/// incremental revisions 1-3 (the same 8 entries in every revision):
/// repeat(P0, 64),   repeat(P128, 64), repeat(P256, 64), repeat(P384, 64),
/// repeat(P512, 64), repeat(P640, 64), repeat(P768, 64), repeat(P896, 64)
/// ```
///
/// This resembles checking an entire project once, followed by incremental
/// checks after edits that affect only a few files.
///
/// The initial phase accesses 1,024 entries, far exceeding the cache capacity,
/// and reuses each entry many times before moving to the next one. Later
/// revisions repeatedly access only eight entries. Spreading those entries
/// across the initial access order avoids biasing the result toward the recently
/// accessed tail.
///
/// The initial phase measures admission and eviction while repeated calls hit
/// the current entry. The incremental phases then measure the cost of loading
/// active entries that did not survive and how quickly the policy stabilizes
/// around the smaller working set.
fn project_check_then_incremental(policy: Policy) {
    policy.bench(Project);
}

struct Project;

impl Benchmark for Project {
    fn run<I: Item>(self) {
        const CAPACITY: usize = 256;
        const PROJECT_FILES: usize = 1_024;
        const ACTIVE_FILES: usize = 8;
        const CALLS_PER_FILE: usize = 64;
        const INCREMENTAL_REVISIONS: usize = 3;

        let (mut db, files, mut outside) = setup::<I>(CAPACITY, PROJECT_FILES);
        let active_files = files
            .iter()
            .step_by(PROJECT_FILES / ACTIVE_FILES)
            .copied()
            .collect::<Vec<_>>();
        timed(|| {
            let mut sum = access_each_repeatedly(&mut outside, &db, &files, CALLS_PER_FILE).0;

            for _ in 0..INCREMENTAL_REVISIONS {
                db.synthetic_write(&mut outside, salsa::Durability::LOW);
                sum = sum.wrapping_add(
                    access_each_repeatedly(&mut outside, &db, &active_files, CALLS_PER_FILE).0,
                );
            }

            black_box(Value(sum))
        });
    }
}

/// Measures resistance to cache pollution from an interleaved one-shot scan.
///
/// ```text
/// H = next recurring entry; Sr = next scan entry from round r
///
/// warmup:     [H H H S0 S0] x 64
///                         |
///                      revision
///                         v
/// rounds 1..4: [H H H Sr Sr] x 64  (revision after each round)
///                         |
///                         v
/// probe:       [H] x 192
/// ```
///
/// Each mixed round accesses the same 192 recurring entries exactly once and
/// interleaves 128 entries that are never used again. The recurring set leaves
/// 64 free slots in a cache of 256, so each 128-entry scan must displace cached
/// entries. Every round uses the same access order and provides no same-revision
/// frequency signal. After an untimed mixed round establishes cache state, four
/// measured rounds test which recurring entries survive the scans. A final
/// recurring-only round charges for entries displaced by the last scan.
/// `NoEviction` shows the cost when recurring values are never displaced.
fn scan_resistance(policy: Policy) {
    policy.bench(Recurring::Scan);
}

/// Measures whether a policy retains popular queries over one-hit wonders.
///
/// ```text
/// round 0 (untimed): H0 C0 H0 | H1 C1 H1 | ... | H63 C63 H63 | C64 ... C191
///                                      |
///                                   revision
///                                      v
/// round 1:           H0 C192 H0 | H1 C193 H1 | ... | H63 C255 H63 | C256 ... C383
///                                      |
///                                   revision
///                                      v
/// round 2:           H0 C384 H0 | H1 C385 H1 | ... | H63 C447 H63 | C448 ... C575
///                                      |
///                                     ...
///                                      |
///                                   revision
///                                      v
/// final probe:       H0 H1 ... H63
/// ```
///
/// Each round accesses 64 popular entries twice, with a one-hit wonder between
/// each pair, then admits 128 more entries that are never used again. That final
/// cold tail fills the capacity, so LRU sees every one-hit wonder as more recent
/// than the popular entries and evicts the values needed by the next round.
/// A frequency-aware policy can use the second popular access to distinguish
/// reusable entries from one-hit wonders.
///
/// Round 0 establishes policy state outside the timed region. Four measured
/// rounds charge for previous eviction decisions, and the final probe charges
/// for popular entries displaced by the last one-hit-wonder batch. `NoEviction`
/// provides the computation baseline; retaining cold entries cannot create hits
/// because they are never accessed again.
fn one_hit_wonders(policy: Policy) {
    policy.bench(Recurring::OneHitWonders);
}

enum Recurring {
    Scan,
    OneHitWonders,
}

impl Recurring {
    fn round<I: Copy>(&self, hot: &[I], cold: &[I]) -> Vec<I> {
        let mut reads = Vec::with_capacity(320);
        match self {
            Self::Scan => {
                for (hot, cold) in hot.as_chunks::<3>().0.iter().zip(cold.as_chunks::<2>().0) {
                    reads.extend_from_slice(hot);
                    reads.extend_from_slice(cold);
                }
            }
            Self::OneHitWonders => {
                for (&hot, &cold) in hot.iter().zip(cold) {
                    reads.extend([hot, cold, hot]);
                }
                reads.extend_from_slice(&cold[hot.len()..]);
            }
        }
        reads
    }
}

impl Benchmark for Recurring {
    fn run<I: Item>(self) {
        let (capacity, hot_count, cold_per_round) = match self {
            Self::Scan => (256, 192, 128),
            Self::OneHitWonders => (128, 64, 192),
        };
        let (mut db, items, mut outside) = setup::<I>(capacity, hot_count + 5 * cold_per_round);
        let (hot, cold) = items.split_at(hot_count);
        let mut rounds = cold
            .chunks_exact(cold_per_round)
            .map(|cold| self.round(hot, cold));
        prewarm(&mut outside, &db, &rounds.next().unwrap());
        // The final probe charges for hot entries displaced by the last round.
        let rounds = rounds.chain([hot.to_vec()]).collect::<Vec<_>>();
        timed(|| {
            let mut sum = 0u64;
            for round in &rounds {
                db.synthetic_write(&mut outside, salsa::Durability::LOW);
                sum = sum.wrapping_add(access_all(&mut outside, &db, round.iter().copied()).0);
            }
            black_box(Value(sum))
        });
    }
}

const REVISIONS: usize = 8;
const KEYS: usize = 1_024;
const POPULAR: usize = 128;
const READS: usize = 2_048;

/// Each revision performs 2,048 reads. Each read has an 80% chance of choosing
/// one of the 128 popular keys and a 20% chance of choosing one of the other
/// 896 keys. Keys can repeat, even on consecutive reads. The popular set fits
/// at capacity 256 but exceeds capacity 64.
fn mixed_access(policy: Policy, capacity: usize, seed: u64) {
    policy.bench(Mixed {
        capacity,
        seed,
        switch: false,
    });
}

/// The first four revisions read the same keys in the same order as
/// `mixed_access`. Starting in revision 5, 128 previously uncommon keys become
/// the popular set. The old popular keys join the group of 896 keys chosen with
/// 20% probability.
fn phase_change(policy: Policy, capacity: usize, seed: u64) {
    policy.bench(Mixed {
        capacity,
        seed,
        switch: true,
    });
}

struct Mixed {
    capacity: usize,
    seed: u64,
    switch: bool,
}

impl Mixed {
    fn rounds<I: Item>(
        &self,
        mut keys: Vec<salsa::Detached<I, Db>>,
        seed: u64,
    ) -> Vec<Vec<salsa::Detached<I, Db>>> {
        let mut rng = fastrand::Rng::with_seed(seed);
        rng.shuffle(&mut keys);
        let mut rounds = Vec::with_capacity(REVISIONS);
        for revision in 0..REVISIONS {
            if self.switch && revision == REVISIONS / 2 {
                keys[..2 * POPULAR].rotate_left(POPULAR);
            }
            let reads = (0..READS)
                .map(|_| {
                    let range = if rng.u32(..100) < 80 {
                        0..POPULAR
                    } else {
                        POPULAR..KEYS
                    };
                    keys[rng.usize(range)]
                })
                .collect();
            rounds.push(reads);
        }
        rounds
    }
}

impl Benchmark for Mixed {
    fn run<I: Item>(self) {
        // Start the trace with a fresh database. Charge each revision for
        // its sweep, including the last. Sequence generation is untimed.
        let (mut db, items, mut outside) = setup::<I>(self.capacity, KEYS);
        let rounds = self.rounds(items, self.seed);
        timed(|| {
            for round in &rounds {
                black_box(access_all(&mut outside, &db, round.iter().copied()));
                db.synthetic_write(&mut outside, salsa::Durability::LOW);
            }
        });
    }
}

/// Measures synchronization overhead on concurrent cache hits.
///
/// ```text
/// worker 0: A A A ... (4,096 accesses)
/// worker 1: B B B ...
/// worker 2: C C C ...
/// worker 3: D D D ...
/// ```
///
/// Each worker repeatedly accesses a different prewarmed query, avoiding both
/// misses and contention on the query itself. This isolates contention in the
/// eviction policy's hit bookkeeping; `NoEviction` provides the baseline.
/// Divan synchronizes the workers before each timed sample, avoiding variance
/// from Rayon task dispatch and workers joining the workload at different times.
fn parallel_fast_path(policy: Policy) {
    policy.bench(Parallel);
}

struct Parallel;

impl Benchmark for Parallel {
    fn run<I: Item>(self) {
        const ACCESSES_PER_WORKER: usize = 4_096;

        let (db, items, mut outside) = setup::<I>(PARALLEL_WORKERS, PARALLEL_WORKERS);
        prewarm(&mut outside, &db, &items);

        // Each worker has a handle of the one storage, and its own item.
        let workers: Vec<_> = (0..PARALLEL_WORKERS)
            .map(|worker| (db.clone(), outside.another(), items[worker % items.len()]))
            .collect();
        timed(|| {
            std::thread::scope(|scope| {
                for (db, mut outside, item) in workers {
                    scope.spawn(move || {
                        black_box(access_all(
                            &mut outside,
                            &db,
                            std::iter::repeat_n(item, ACCESSES_PER_WORKER),
                        ))
                    });
                }
            });
        });
    }
}

fn access_each_repeatedly<I: Item>(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    items: &[salsa::Detached<I, Db>],
    count: usize,
) -> Value {
    access_all(
        outside,
        db,
        items
            .iter()
            .copied()
            .flat_map(|item| std::iter::repeat_n(item, count)),
    )
}
