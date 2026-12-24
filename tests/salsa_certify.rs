#![cfg(feature = "persistence")]

//! Bulk certification shows only what verification would have shown, and spares the walk of it.
//!
//! `certify_unchanged_memos` marks a memo verified, without running a query, when every input it read last changed no later than it was
//! verified and every query it read is shown so in turn. The claim to prove is that this changes nothing a reader can see:
//!
//! 1. every query gives the answer it gives with no certification,
//! 2. runs exactly the queries it runs with none (a certified memo that had to run would be a wrong answer; one that ran
//!    though verification would have spared it would be a lost saving that a reader sees as a changed schedule), and
//! 3. verifies no more memos than it does with none.
//!
//! The proof is a differential test: a subject database, certified at random points, and an oracle that never is, are given the same random
//! program and the same random sequence of writes, touches and reads, and compared at every read. A program is a graph of queries over
//! every kind of dependency a memo has (inputs, queries, tracked fields of structs a query makes, keyed entries, interned values), made
//! to give equal values often so that queries backdate, and each query is persisted or not. A failure prints the seed, the program and the
//! operations that replay it.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use salsa::{Database, Durability, Setter, Storage};

/// Values are kept small so that what a query computes is often what it computed: backdating, which is what verification has to be able to
/// see through and certification must not mistake.
const MODULUS: usize = 3;
const CELLS: usize = 4;
const KEYS: usize = 3;

#[salsa::input(persist)]
struct Cell {
    #[returns(copy)]
    value: usize,
}

/// The cells of the program, by number.
#[salsa::input(persist, singleton)]
struct World {
    #[returns(ref)]
    cells: Vec<Cell>,
}

/// An input that rarely changes: what a saved state keeps as one edge for every memo that read it.
#[salsa::input(persist, singleton)]
struct Library {
    #[returns(copy)]
    value: usize,
}

/// A node of the program, by number, interned for good.
#[salsa::interned(revisions = usize::MAX, persist)]
struct Slot<'db> {
    n: usize,
}

/// An interned value that is not kept for good: it expires when a revision passes it by, and a reader has to keep it alive.
#[salsa::interned]
struct Expiring<'db> {
    n: usize,
}

/// A struct a query makes, with a field that is a dependency of its own.
#[salsa::tracked]
struct Made<'db> {
    id: usize,
    #[tracked]
    #[returns(copy)]
    weight: usize,
}

/// One thing a node reads.
#[derive(Clone, Debug)]
enum Read {
    Cell(usize),
    /// Another node, a lower one, and whether it is the persisted query.
    Node(usize, bool),
    Keyed(usize),
    Library,
    Interned(usize),
    /// An interned value that is another each time the cell is, so that new values are interned as the program goes on.
    InternedByCell(usize),
    Made(usize),
}

/// What each node reads, and whether it is asked for as the persisted query.
#[derive(Clone, Debug, Default)]
struct Program(Vec<(bool, Vec<Read>)>);

thread_local! {
    static PROGRAM: RefCell<Program> = RefCell::new(Program::default());
    /// What each keyed entry holds, outside the database, as the keyed ingredient is used.
    static KEYED: RefCell<[usize; KEYS]> = const { RefCell::new([0; KEYS]) };
}

/// What a database ran, as the events say it, for each read.
#[derive(Clone, Default)]
struct Ran(Arc<Mutex<Vec<String>>>);

/// Says which queries run and counts the interned slots that are reused.
struct Watch {
    ran: Ran,
    reused: Arc<std::sync::atomic::AtomicU64>,
}

impl<Db> salsa::EventSink<Db> for Watch {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: salsa::Database,
    {
        match event.kind {
            salsa::EventKind::WillExecute { database_key } => {
                self.ran
                    .0
                    .lock()
                    .expect("a lock")
                    .push(format!("{database_key:?}"));
            }
            salsa::EventKind::DidReuseInternedValue { .. } => {
                self.reused
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

/// The database of a subject, made twice: a storage is the only one of its type alive, and the subject and its oracle are alive together.
macro_rules! database_and_subject {
    ($Db:ident, $Subject:ident, $queries:ident) => {
    /// The queries of the program, of this database: what a query makes is named by the database that it is made in.
    mod $queries {
        use super::*;

        pub(super) trait Needs:
            salsa::Database
            + salsa::Identity<Is = $Db>
            + salsa::Has<Cell>
            + salsa::Has<World>
            + salsa::Has<Library>
            + salsa::Has<Slot<'static>>
            + salsa::Has<Expiring<'static>>
            + salsa::Has<Made<'static>>
            + salsa::Has<transient>
            + salsa::Has<kept>
            + salsa::Has<made>
        {
        }

        impl Needs for $Db {}

        fn cell<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>, n: usize) -> usize {
            let world = World::get_in(query).unwrap();
            let cell = World::cells_in(world, query)[n % CELLS];
            Cell::value_in(query.adopt_slot(cell).unwrap(), query)
        }

        fn run<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>, node: usize) -> usize {
            let reads = PROGRAM.with(|program| program.borrow().0[node].1.clone());
            let mut total = node;
            for read in reads {
                total += match read {
                    Read::Cell(n) => cell(query, n),
                    Read::Library => Library::value_in(Library::get_in(query).unwrap(), query),
                    Read::Node(n, true) => *kept::in_query(query, Slot::new_in(query, n).key()),
                    Read::Node(n, false) => {
                        *transient::in_query(query, Slot::new_in(query, n).key())
                    }
                    Read::Keyed(k) => {
                        let scope = Slot::new_in(query, usize::MAX).key().id();
                        let key = Slot::new_in(query, usize::MAX - 1 - k).key().id();
                        salsa::keyed::read(query, scope, key, Durability::LOW);
                        KEYED.with(|keyed| keyed.borrow()[k % KEYS])
                    }
                    Read::Interned(k) => *Expiring::n_in(Expiring::new_in(query, k), query),
                    // Many values, so that some are in the shard of the one whose slot is wanted: a slot is reused only within its shard.
                    Read::InternedByCell(c) => (0..64)
                        .map(|i| {
                            let n = 1000 + 64 * cell(query, c) + i;
                            *Expiring::n_in(Expiring::new_in(query, n), query)
                        })
                        .sum(),
                    Read::Made(k) => {
                        let made = *made::in_query(query, Slot::new_in(query, k).key());
                        let made = query.slotted(query.attach::<Made<'static>>(made).unwrap());
                        Made::weight_in(made, query)
                    }
                };
            }
            total % MODULUS
        }

        #[salsa::tracked(returns(copy))]
        pub(super) fn transient<'db, 'b>(
            query: &salsa::Query<'db, 'b, impl Needs>,
            node: salsa::Branded<'db, 'b, Slot<'db>>,
        ) -> usize {
            run(query, *Slot::n_in(query.slotted(node), query))
        }

        #[salsa::tracked(returns(copy), persist)]
        pub(super) fn kept<'db, 'b>(
            query: &salsa::Query<'db, 'b, impl Needs>,
            node: salsa::Branded<'db, 'b, Slot<'db>>,
        ) -> usize {
            run(query, *Slot::n_in(query.slotted(node), query))
        }

        #[salsa::tracked]
        pub(super) fn made<'db, 'b>(
            query: &salsa::Query<'db, 'b, impl Needs>,
            slot: salsa::Branded<'db, 'b, Slot<'db>>,
        ) -> salsa::Detached<Made<'static>, $Db> {
            let n = *Slot::n_in(query.slotted(slot), query);
            let weight = cell(query, n);
            query.detach(Made::new_in(query, n, weight).slotted().key())
        }
    }

    #[salsa::db(jars(Cell, World, Library, Slot<'static>, Expiring<'static>, Made<'static>, $queries::transient, $queries::kept, $queries::made), events(Watch))]
    #[derive(Clone)]
    struct $Db {
        storage: Storage<Self>,
    }

    impl Database for $Db {}

    struct $Subject {
        db: $Db,
        ran: Ran,
        /// How many interned slots were given to a new value.
        reused: Arc<std::sync::atomic::AtomicU64>,
        cells: Vec<Cell>,
    }

    impl $Subject {
        /// An empty database that says what it runs and which interned slots it reuses.
        fn empty(ran: &Ran, reused: &Arc<std::sync::atomic::AtomicU64>) -> $Db {
            $Db {
                storage: Storage::new(Watch {
                    ran: ran.clone(),
                    reused: Arc::clone(reused),
                }),
            }
        }

        fn new() -> Self {
            let ran = Ran::default();
            let reused = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let db = Self::empty(&ran, &reused);
            let cells: Vec<Cell> = salsa::with_session(&db, |session| {
                let cells: Vec<Cell> = (0..CELLS)
                    .map(|n| {
                        session
                            .detach(Cell::new_in(session, n % MODULUS).key())
                            .to_db(&db).unwrap()
                    })
                    .collect();
                World::new_in(session, cells.clone());
                Library::builder(0)
                    .durability(Durability::HIGH)
                    .new_in(session);
                cells
            })
            .unwrap();
            Self {
                db,
                ran,
                reused,
                cells,
            }
        }

        fn write_library(&mut self, value: usize) {
            let library = salsa::with_session(&self.db, |session| {
                session
                    .detach(Library::get_in(session).unwrap().key())
                    .to_db(&self.db).unwrap()
            })
            .unwrap();
            library
                .set_value(&mut self.db)
                .with_durability(Durability::HIGH)
                .to(value);
        }

        /// Save the database and restore it, as a run that is saved and a run that restores it do: what is persisted comes back as the
        /// memos a state held, with their dependencies as shared sets, and what is not comes back as nothing.
        fn round_trip(self) -> Self {
            let Self {
                mut db,
                ran,
                reused,
                cells,
            } = self;
            // Every persisted memo is verified before a save, as cordial does: a memo saved out of date would be restored with its dependencies
            // flattened to what they read, and would run again for a change that its own dependencies backdated.
            salsa::PersistenceExt::verify_persisted_memos(&db);
            let saved = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db))
                .expect("serializing");
            // A storage is the only one of its type alive, so the saved one ends before the restored one begins.
            drop(db);
            let mut restored = Self::empty(&ran, &reused);
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .expect("deserializing");
            // A tracked function is set up the first time it is called, and a restored memo is verified before anything has called it.
            Self {
                db: restored,
                ran,
                reused,
                cells,
            }
        }

        fn write(&mut self, cell: usize, value: usize) {
            self.cells[cell % CELLS].set_value(&mut self.db).to(value);
        }

        fn touch(&mut self, key: usize) {
            self.db.synthetic_write(Durability::LOW);
            let key = salsa::with_session(&self.db, |session| {
                Slot::new_in(session, usize::MAX - 1 - key % KEYS).key().id()
            })
            .unwrap();
            salsa::keyed::touch(&self.db, key);
        }

        /// The answer for a node, what ran to give it (sorted), and how many memos were verified by walking.
        fn read(&mut self, node: usize, persisted: bool) -> (usize, Vec<String>, u64) {
            self.ran.0.lock().expect("a lock").clear();
            #[cfg(feature = "statistics")]
            let before = salsa::deep_verifications().0;
            let answer = salsa::with_session(&self.db, |session| {
                let slot = Slot::new_in(session, node).key();
                if persisted {
                    $queries::kept::in_session(session, slot)
                } else {
                    $queries::transient::in_session(session, slot)
                }
            })
            .unwrap();
            // Without the counts every read says it verified nothing, and the comparison of what was walked is left out.
            #[cfg(feature = "statistics")]
            let verified = salsa::deep_verifications().0 - before;
            #[cfg(not(feature = "statistics"))]
            let verified = 0;
            let mut ran = std::mem::take(&mut *self.ran.0.lock().expect("a lock"));
            ran.sort();
            (answer, ran, verified)
        }
    }
    };
}

database_and_subject!(Db, Subject, subject_queries);
database_and_subject!(OracleDb, Oracle, oracle_queries);

/// A repeatable sequence of numbers.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
}

/// A program of `nodes` nodes, each reading a few things, the nodes it reads lower than itself. A program that is saved and restored reads no
/// interned value that is not saved and makes no struct, which a state cannot hold.
fn program(random: &mut Sequence, nodes: usize, saved: bool) -> Program {
    let mut program = Program::default();
    for node in 0..nodes {
        let mut reads = Vec::new();
        for _ in 0..1 + random.below(4) {
            reads.push(match random.below(8) {
                0 | 1 => Read::Cell(random.below(CELLS)),
                2 | 3 if node > 0 => Read::Node(random.below(node), random.below(2) == 0),
                4 => Read::Keyed(random.below(KEYS)),
                5 if !saved => Read::Interned(random.below(12)),
                6 if !saved => Read::Made(random.below(3)),
                7 => Read::Library,
                _ => Read::Cell(random.below(CELLS)),
            });
        }
        program.0.push((random.below(2) == 0, reads));
    }
    program
}

#[derive(Clone, Debug)]
enum Op {
    Write(usize, usize),
    Touch(usize, usize),
    Read(usize),
    Certify,
    WriteLibrary(usize),
    /// Save and restore both databases.
    RoundTrip,
}

fn operations(random: &mut Sequence, nodes: usize, count: usize, saved: bool) -> Vec<Op> {
    (0..count)
        .map(|_| match random.below(14) {
            0..=2 => Op::Write(random.below(CELLS), random.below(MODULUS)),
            3 => Op::Touch(random.below(KEYS), random.below(MODULUS)),
            4 | 5 => Op::Certify,
            6 => Op::WriteLibrary(random.below(MODULUS)),
            7 if saved => Op::RoundTrip,
            _ => Op::Read(random.below(nodes)),
        })
        .collect()
}

/// What a run of operations saw: how many certified memos, and how much walking was spared.
#[derive(Default, Debug)]
struct Saved {
    certified: u64,
    verified_with: u64,
    verified_without: u64,
}

/// Run one program and sequence on a subject and an oracle, and say where they differ.
fn differ(
    seed: u64,
    nodes: usize,
    count: usize,
    kept: bool,
    saved: &mut Saved,
) -> Result<(), String> {
    let mut random = Sequence(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let program = program(&mut random, nodes, kept);
    let ops = operations(&mut random, nodes, count, kept);
    match run_case(
        &format!("seed {seed}"),
        &program,
        &ops,
        &mut Saved::default(),
    ) {
        Ok(()) => run_case(&format!("seed {seed}"), &program, &ops, saved),
        Err(_) => {
            // The smallest replay: each operation that is not needed to fail is dropped.
            let mut minimal = ops.clone();
            let mut at = 0;
            while at < minimal.len() {
                let mut without = minimal.clone();
                without.remove(at);
                if run_case("shrinking", &program, &without, &mut Saved::default()).is_err() {
                    minimal = without;
                } else {
                    at += 1;
                }
            }
            run_case(
                &format!("seed {seed} (shrunk from {} operations)", ops.len()),
                &program,
                &minimal,
                &mut Saved::default(),
            )
        }
    }
}

/// Run a program and a sequence of operations on a subject and an oracle, and say where they differ.
fn run_case(name: &str, program: &Program, ops: &[Op], saved: &mut Saved) -> Result<(), String> {
    PROGRAM.with(|held| *held.borrow_mut() = program.clone());
    KEYED.with(|keyed| *keyed.borrow_mut() = [0; KEYS]);
    let (mut subject, mut oracle) = (Subject::new(), Oracle::new());
    let replay = |at: usize, what: &str| {
        format!(
            "{name}: {what} at operation {at}\n  program: {program:?}\n  operations: {:?}",
            &ops[..=at]
        )
    };
    for (at, op) in ops.iter().enumerate() {
        match op {
            Op::Write(cell, value) => {
                subject.write(*cell, *value);
                oracle.write(*cell, *value);
            }
            Op::Touch(key, value) => {
                KEYED.with(|keyed| keyed.borrow_mut()[*key % KEYS] = *value);
                subject.touch(*key);
                oracle.touch(*key);
            }
            Op::WriteLibrary(value) => {
                subject.write_library(*value);
                oracle.write_library(*value);
            }
            Op::RoundTrip => {
                subject = subject.round_trip();
                oracle = oracle.round_trip();
            }
            Op::Certify => {
                let report = salsa::Database::certify_unchanged_memos(&mut subject.db);
                saved.certified += report.certified;
            }
            Op::Read(node) => {
                let persisted = program.0[*node].0;
                let (answer, ran, verified) = subject.read(*node, persisted);
                let (expected, expected_ran, expected_verified) = oracle.read(*node, persisted);
                if answer != expected {
                    return Err(replay(
                        at,
                        &format!("a query gave {answer} where it gives {expected}"),
                    ));
                }
                if ran != expected_ran {
                    return Err(replay(
                        at,
                        &format!("ran {ran:?} where it runs {expected_ran:?}"),
                    ));
                }
                if verified > expected_verified {
                    return Err(replay(
                        at,
                        &format!("verified {verified} memos where it verifies {expected_verified}"),
                    ));
                }
                if name.starts_with("the reuse") && at + 1 == ops.len() {
                    // Not vacuous: slots were given to new values, and the memo that read one of them ran again.
                    let reused = oracle.reused.load(std::sync::atomic::Ordering::Relaxed);
                    if reused == 0 || expected_ran.is_empty() {
                        return Err(replay(
                            at,
                            &format!(
                                "an interned slot was reused {reused} times, and the last read ran {expected_ran:?}"
                            ),
                        ));
                    }
                }
                saved.verified_with += verified;
                saved.verified_without += expected_verified;
            }
        }
    }
    Ok(())
}

// These tests compare deltas of process-wide verification counters. Keep their
// database operations from contributing to another test's measurements.
static VERIFICATION_COUNTER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn certification_changes_no_answer_no_query_that_runs_and_verifies_no_more() {
    let _measurement = VERIFICATION_COUNTER_LOCK.lock().unwrap();
    let mut saved = Saved::default();
    for seed in 1..=600 {
        if let Err(failure) = differ(seed, 14, 60, false, &mut saved) {
            panic!("{failure}");
        }
    }
    assert!(
        saved.certified > 0,
        "not vacuous: certification showed memos valid: {saved:?}"
    );
    #[cfg(feature = "statistics")]
    assert!(
        saved.verified_with < saved.verified_without,
        "not vacuous: certification spared walking: {saved:?}"
    );
}

/// An interned value that a revision passes by for long enough has its slot given to a new value, and a memo that read the old one is out
/// of date though nothing else it read changed. Certification asks the interned value, as verification does, and leaves such a memo.
#[test]
fn a_memo_that_read_an_interned_value_whose_slot_was_reused_is_not_certified() {
    let _measurement = VERIFICATION_COUNTER_LOCK.lock().unwrap();
    let program = Program(vec![
        (false, vec![Read::Cell(0), Read::Interned(1)]),
        (false, vec![Read::InternedByCell(1)]),
    ]);
    let mut ops = vec![Op::Read(0)];
    // Revisions pass that neither the first node nor what it read is asked in.
    for value in 10..20 {
        ops.push(Op::Write(1, value));
        ops.push(Op::Read(1));
    }
    ops.extend([Op::Certify, Op::Read(0)]);
    let mut saved = Saved::default();
    if let Err(failure) = run_case("the reuse of an interned slot", &program, &ops, &mut saved) {
        panic!("{failure}");
    }
}

/// The same over memos that were saved and restored, whose dependencies are shared sets and, for an input that rarely changes, one edge:
/// what a restored run of cordial verifies, and what certification is for.
#[test]
fn certification_over_restored_memos_changes_no_answer_and_no_query_that_runs() {
    let _measurement = VERIFICATION_COUNTER_LOCK.lock().unwrap();
    let mut saved = Saved::default();
    for seed in 1..=600 {
        if let Err(failure) = differ(seed, 14, 70, true, &mut saved) {
            panic!("{failure}");
        }
    }
    assert!(
        saved.certified > 0,
        "not vacuous: certification showed memos valid: {saved:?}"
    );
    #[cfg(feature = "statistics")]
    assert!(
        saved.verified_with < saved.verified_without,
        "not vacuous: certification spared walking: {saved:?}"
    );
}

/// What certification costs a memo: the pass is linear in the memos. It replaces a walk of every memo after a write, which is what the walk costs; a
/// pass whose cost for each memo grows with how many there are would be no use. A graph of many queries over a few inputs, one unrelated write, and
/// one pass, at two sizes: the cost of a memo is about the same for four times as many, whatever else the machine is doing.
fn pass_over(nodes: usize) -> salsa::CertifyReport {
    let mut random = Sequence(7);
    let mut program = Program::default();
    for node in 0..nodes {
        let mut reads = vec![Read::Cell(random.below(CELLS))];
        if node > 0 {
            reads.push(Read::Node(
                random.below(node.min(40)).max(node.saturating_sub(40)),
                false,
            ));
            reads.push(Read::Node(random.below(node), false));
        }
        if random.below(4) == 0 {
            reads.push(Read::Keyed(random.below(KEYS)));
        }
        program.0.push((false, reads));
    }
    PROGRAM.with(|held| *held.borrow_mut() = program);
    KEYED.with(|keyed| *keyed.borrow_mut() = [0; KEYS]);
    let mut subject = Subject::new();
    // Deep chains are read from the bottom up, as a program of queries is built.
    for node in 0..nodes {
        subject.read(node, false);
    }
    // A write nothing reads: every memo is out of date by durability, and none by what it read.
    subject.db.synthetic_write(Durability::LOW);
    salsa::Database::certify_unchanged_memos(&mut subject.db)
}

#[test]
fn a_pass_over_many_memos_costs_about_the_same_for_each_whatever_their_number() {
    let _measurement = VERIFICATION_COUNTER_LOCK.lock().unwrap();
    let (few, many) = (5_000, 20_000);
    // Best of three at each size, so that a moment of a busy machine does not decide it.
    let cost = |nodes: usize| {
        (0..3)
            .map(|_| {
                let report = pass_over(nodes);
                assert!(
                    report.certified as usize >= nodes,
                    "every memo is shown valid: {report:?}"
                );
                report.micros as f64 * 1000.0 / report.memos.max(1) as f64
            })
            .fold(f64::INFINITY, f64::min)
    };
    let (small, large) = (cost(few), cost(many));
    assert!(
        large <= small * 3.0 + 200.0,
        "a memo cost {small:.0} ns among {few} and {large:.0} ns among {many}: the pass is not linear in the memos"
    );
}
