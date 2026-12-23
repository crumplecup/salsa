#![recursion_limit = "2048"]
//! Query paths across many distinct query types.
//!
//! The other benchmarks use a handful of tracked functions, so everything they run fits in the
//! instruction cache and a few lines of ingredient state. A program has hundreds of tracked
//! functions, and each one has its own copy of the generic code that runs a query, and its own
//! ingredient. These benchmarks run the same three paths over `types` different functions, so
//! that what is repeated for each of them shows up as the number of types grows.
//!
//! Each function reads one field of one input, so what differs between the benchmarks is the
//! path taken, and between the arguments only how many functions take it.

use std::hint::black_box;

use salsa::Setter;

/// Keys each function is run for.
const ROWS: usize = 64;

/// Times `cached` goes over every memo.
const PASSES: usize = 64;

fn main() {
    divan::main();
}

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: u32,
}

/// Which functions the parents read, and a stamp that is changed to run the parents again.
#[salsa::input(singleton)]
struct Config {
    #[returns(copy)]
    types: usize,
    #[returns(copy)]
    stamp: u32,
}

/// Reads the first `Config::types` functions, which are cached unless they are the first to run, so
/// that what a parent does is the fetches that a query makes while it runs.
#[salsa::tracked(returns(copy))]
fn parent(db: &impl Needs, cell: Cell) -> u32 {
    let config = Config::get(db);
    let _ = config.stamp(db);
    let types = config.types(db);
    queries(db)[..types]
        .iter()
        .fold(0_u32, |sum, query| sum.wrapping_add(query(db, cell)))
}

/// Changed to start a revision in which no `Cell` changed.
#[salsa::input]
struct Other {
    #[returns(copy)]
    value: u32,
}

macro_rules! wide {
    ($($name:ident = $n:literal,)*) => {
        $(
            #[salsa::tracked(returns(copy))]
            fn $name(db: &impl Needs, cell: Cell) -> u32 {
                cell.value(db).wrapping_add($n)
            }
        )*

        /// Every tracked function, which are all different types.
        fn queries<Db: Needs>(_db: &Db) -> &'static [fn(&Db, Cell) -> u32] {
            &[$($name),*]
        }

        /// The same, as a session runs them.
        const QUERIES_IN: &[for<'s, 'b> fn(
            &salsa::Session<'s, 'b, TestDb>,
            salsa::Branded<'s, 'b, Cell>,
        ) -> u32] = &[$($name::in_session),*];
    };
}

wide! {
    q000 = 0,
    q001 = 1,
    q002 = 2,
    q003 = 3,
    q004 = 4,
    q005 = 5,
    q006 = 6,
    q007 = 7,
    q008 = 8,
    q009 = 9,
    q010 = 10,
    q011 = 11,
    q012 = 12,
    q013 = 13,
    q014 = 14,
    q015 = 15,
    q016 = 16,
    q017 = 17,
    q018 = 18,
    q019 = 19,
    q020 = 20,
    q021 = 21,
    q022 = 22,
    q023 = 23,
    q024 = 24,
    q025 = 25,
    q026 = 26,
    q027 = 27,
    q028 = 28,
    q029 = 29,
    q030 = 30,
    q031 = 31,
    q032 = 32,
    q033 = 33,
    q034 = 34,
    q035 = 35,
    q036 = 36,
    q037 = 37,
    q038 = 38,
    q039 = 39,
    q040 = 40,
    q041 = 41,
    q042 = 42,
    q043 = 43,
    q044 = 44,
    q045 = 45,
    q046 = 46,
    q047 = 47,
    q048 = 48,
    q049 = 49,
    q050 = 50,
    q051 = 51,
    q052 = 52,
    q053 = 53,
    q054 = 54,
    q055 = 55,
    q056 = 56,
    q057 = 57,
    q058 = 58,
    q059 = 59,
    q060 = 60,
    q061 = 61,
    q062 = 62,
    q063 = 63,
    q064 = 64,
    q065 = 65,
    q066 = 66,
    q067 = 67,
    q068 = 68,
    q069 = 69,
    q070 = 70,
    q071 = 71,
    q072 = 72,
    q073 = 73,
    q074 = 74,
    q075 = 75,
    q076 = 76,
    q077 = 77,
    q078 = 78,
    q079 = 79,
    q080 = 80,
    q081 = 81,
    q082 = 82,
    q083 = 83,
    q084 = 84,
    q085 = 85,
    q086 = 86,
    q087 = 87,
    q088 = 88,
    q089 = 89,
    q090 = 90,
    q091 = 91,
    q092 = 92,
    q093 = 93,
    q094 = 94,
    q095 = 95,
    q096 = 96,
    q097 = 97,
    q098 = 98,
    q099 = 99,
    q100 = 100,
    q101 = 101,
    q102 = 102,
    q103 = 103,
    q104 = 104,
    q105 = 105,
    q106 = 106,
    q107 = 107,
    q108 = 108,
    q109 = 109,
    q110 = 110,
    q111 = 111,
    q112 = 112,
    q113 = 113,
    q114 = 114,
    q115 = 115,
    q116 = 116,
    q117 = 117,
    q118 = 118,
    q119 = 119,
    q120 = 120,
    q121 = 121,
    q122 = 122,
    q123 = 123,
    q124 = 124,
    q125 = 125,
    q126 = 126,
    q127 = 127,
}

const TYPES: &[usize] = &[8, 32, 128];

/// Runs the first `types` functions for every cell.
fn run_all(db: &TestDb, cells: &[Cell], types: usize) -> u32 {
    let mut sum = 0_u32;
    for &cell in cells {
        for query in &queries(db)[..types] {
            sum = sum.wrapping_add(query(db, black_box(cell)));
        }
    }
    sum
}

fn cells(db: &TestDb) -> Vec<Cell> {
    (0..ROWS as u32).map(|value| Cell::new(db, value)).collect()
}

/// Fetches memos that were computed in this revision.
///
/// ```text
/// setup: compute every memo
/// timed: fetch every memo (cached), `PASSES` times
/// ```
///
/// The passes keep what is timed far larger than the setup, which runs every query, so that
/// profiles of this benchmark are of the fetch.
#[divan::bench(args = TYPES)]
fn cached(bencher: divan::Bencher, types: usize) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            let expected = run_all(&db, &cells, types);
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            for _ in 0..PASSES {
                assert_eq!(black_box(run_all(db, cells, types)), *expected);
            }
        });
}

/// Fetches memos in a revision in which none of their inputs changed.
///
/// ```text
/// setup: compute every memo -> change an input nothing reads
/// timed: fetch every memo (each is verified, none runs)
/// ```
#[divan::bench(args = TYPES)]
fn verified(bencher: divan::Bencher, types: usize) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            let cells = cells(&db);
            let other = Other::new(&db, 0);
            let expected = run_all(&db, &cells, types);
            other.set_value(&mut db).to(1);
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            assert_eq!(black_box(run_all(db, cells, types)), *expected);
        });
}

/// [`run_all`] in a session: each cell is adopted once, and every query is run for what was found.
fn run_all_in(db: &TestDb, cells: &[Cell], types: usize) -> u32 {
    salsa::with_session(db, |session| {
        let mut sum = 0_u32;
        for &cell in cells {
            let cell = session.adopt(black_box(cell)).unwrap();
            for query in &QUERIES_IN[..types] {
                sum = sum.wrapping_add(query(session, cell));
            }
        }
        sum
    })
    .unwrap()
}

/// [`run_all_in`] for cells that were detached, which a session attaches instead of adopting.
fn run_attached(db: &TestDb, kept: &[salsa::Detached<Cell, TestDb>], types: usize) -> u32 {
    salsa::with_session(db, |session| {
        let mut sum = 0_u32;
        for &detached in kept {
            let cell = session.attach::<Cell>(black_box(detached)).unwrap();
            for query in &QUERIES_IN[..types] {
                sum = sum.wrapping_add(query(session, cell));
            }
        }
        sum
    })
    .unwrap()
}

/// A session that adopts each cell it was given, as the one to compare [`attach_cells`] with.
#[divan::bench]
fn adopt_cells(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            let expected = run_all(&db, &cells, PLAYER_TYPES);
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            for _ in 0..PASSES {
                assert_eq!(black_box(run_all_in(db, cells, PLAYER_TYPES)), *expected);
            }
        });
}

/// [`adopt_cells`] for cells that were detached and are attached: the same, and one look at the
/// identity of the storage more.
#[divan::bench]
fn attach_cells(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            let expected = run_all(&db, &cells, PLAYER_TYPES);
            let kept: Vec<salsa::Detached<Cell, TestDb>> = salsa::with_session(&db, |session| {
                cells
                    .iter()
                    .map(|&cell| session.detach(session.adopt(cell).unwrap()))
                    .collect()
            })
            .unwrap();
            (db, kept, expected)
        })
        .bench_local_refs(|(db, kept, expected)| {
            for _ in 0..PASSES {
                assert_eq!(black_box(run_attached(db, kept, PLAYER_TYPES)), *expected);
            }
        });
}

/// How many handlers run over the same cells, and how many queries each runs for a cell.
const PLAYERS: usize = 8;
const PLAYER_TYPES: usize = 8;

/// Each handler opens a session of its own, which admits every cell again.
fn run_players_sessions(db: &TestDb, cells: &[Cell]) -> u32 {
    let mut sum = 0_u32;
    for _ in 0..PLAYERS {
        sum = sum.wrapping_add(run_all_in(db, cells, PLAYER_TYPES));
    }
    sum
}

/// The handlers are the players of one movement, whose conductor admits every cell once.
fn run_players_movement(db: &TestDb, cells: &[Cell]) -> u32 {
    salsa::with_movement(db, |movement| {
        let keys: Vec<_> = cells
            .iter()
            .map(|&cell| movement.adopt(black_box(cell)).unwrap())
            .collect();
        let mut sum = 0_u32;
        for _ in 0..PLAYERS {
            let played = movement
                .player(db, |session| {
                    let mut sum = 0_u32;
                    for &key in &keys {
                        for query in &QUERIES_IN[..PLAYER_TYPES] {
                            sum = sum.wrapping_add(query(session, key));
                        }
                    }
                    sum
                })
                .unwrap();
            sum = sum.wrapping_add(played);
        }
        sum
    })
    .unwrap()
}

/// Handlers that each open a session over the same cells: every one admits them again.
#[divan::bench]
fn players_sessions(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            let expected = run_all(&db, &cells, PLAYER_TYPES).wrapping_mul(PLAYERS as u32);
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            for _ in 0..PASSES {
                assert_eq!(black_box(run_players_sessions(db, cells)), *expected);
            }
        });
}

/// [`players_sessions`] as the players of a movement: the cells are admitted once.
#[divan::bench]
fn players_movement(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            let expected = run_all(&db, &cells, PLAYER_TYPES).wrapping_mul(PLAYERS as u32);
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            for _ in 0..PASSES {
                assert_eq!(black_box(run_players_movement(db, cells)), *expected);
            }
        });
}

/// [`cached`], with the queries run in a session.
#[divan::bench(args = TYPES)]
fn cached_in(bencher: divan::Bencher, types: usize) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            let expected = run_all(&db, &cells, types);
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            for _ in 0..PASSES {
                assert_eq!(black_box(run_all_in(db, cells, types)), *expected);
            }
        });
}

macro_rules! pairs {
    ($($name:ident = $n:literal,)*) => {
        $(
            #[salsa::tracked(returns(copy))]
            fn $name(db: &impl Needs, cell: Cell, by: u32) -> u32 {
                cell.value(db).wrapping_add(by).wrapping_add($n)
            }
        )*

        /// Every query of two arguments.
        const PAIRS: &[fn(&TestDb, Cell, u32) -> u32] = &[$($name),*];

        /// The same, as a session runs them.
        const PAIRS_IN: &[for<'s, 'b> fn(&salsa::Session<'s, 'b, TestDb>, Cell, u32) -> u32] =
            &[$($name::in_session),*];
    };
}

pairs! {
    p00 = 0, p01 = 1, p02 = 2, p03 = 3, p04 = 4, p05 = 5, p06 = 6, p07 = 7,
    p08 = 8, p09 = 9, p10 = 10, p11 = 11, p12 = 12, p13 = 13, p14 = 14, p15 = 15,
}

/// The database: the queries are made by the macros above, so the macro that follows names them all.
macro_rules! database {
    ($($name:ident),* $(,)?) => {
        trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Config> + salsa::Has<Other> + salsa::Has<Node<'static>> + salsa::Has<Name<'static>> + salsa::Has<parent> + salsa::Has<node_of> $(+ salsa::Has<$name>)* {}

        #[salsa::db(jars(Cell, Config, Other, Node<'static>, Name<'static>, parent, node_of, $($name),*))]
        #[derive(Default, Clone)]
        struct TestDb {
            storage: salsa::Storage<Self>,
        }

        impl salsa::Database for TestDb {}

        impl Needs for TestDb {}
    };
}

database!(
    q000, q001, q002, q003, q004, q005, q006, q007, q008, q009, q010, q011, q012, q013, q014, q015,
    q016, q017, q018, q019, q020, q021, q022, q023, q024, q025, q026, q027, q028, q029, q030, q031,
    q032, q033, q034, q035, q036, q037, q038, q039, q040, q041, q042, q043, q044, q045, q046, q047,
    q048, q049, q050, q051, q052, q053, q054, q055, q056, q057, q058, q059, q060, q061, q062, q063,
    q064, q065, q066, q067, q068, q069, q070, q071, q072, q073, q074, q075, q076, q077, q078, q079,
    q080, q081, q082, q083, q084, q085, q086, q087, q088, q089, q090, q091, q092, q093, q094, q095,
    q096, q097, q098, q099, q100, q101, q102, q103, q104, q105, q106, q107, q108, q109, q110, q111,
    q112, q113, q114, q115, q116, q117, q118, q119, q120, q121, q122, q123, q124, q125, q126, q127,
    p00, p01, p02, p03, p04, p05, p06, p07, p08, p09, p10, p11, p12, p13, p14, p15
);

/// Queries of two arguments, whose key is interned for each call.
#[divan::bench]
fn pairs_cached(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            let db_ref = &db;
            let mut expected = 0_u32;
            for &cell in &cells {
                for query in PAIRS {
                    expected = expected.wrapping_add(query(db_ref, cell, 7));
                }
            }
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            for _ in 0..PASSES {
                let mut sum = 0_u32;
                for &cell in cells.iter() {
                    for query in PAIRS {
                        sum = sum.wrapping_add(query(db, black_box(cell), 7));
                    }
                }
                assert_eq!(black_box(sum), *expected);
            }
        });
}

/// [`pairs_cached`] in a session.
#[divan::bench]
fn pairs_cached_in(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            let db_ref = &db;
            let mut expected = 0_u32;
            for &cell in &cells {
                for query in PAIRS {
                    expected = expected.wrapping_add(query(db_ref, cell, 7));
                }
            }
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            salsa::with_session(db, |session| {
                for _ in 0..PASSES {
                    let mut sum = 0_u32;
                    for &cell in cells.iter() {
                        for query in PAIRS_IN {
                            sum = sum.wrapping_add(query(session, black_box(cell), 7));
                        }
                    }
                    assert_eq!(black_box(sum), *expected);
                }
            })
            .unwrap();
        });
}

/// Field reads of an input per cell and pass: a handler reads a few fields of what it was given.
const READS: usize = 4;

/// Passes of `field_reads`, which is much cheaper than a query and so is run for longer.
const FIELD_PASSES: usize = 4096;

/// Reads the field of every cell, as a handler does.
#[divan::bench]
fn field_reads(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            (db, cells)
        })
        .bench_local_refs(|(db, cells)| {
            let mut sum = 0_u32;
            for _ in 0..FIELD_PASSES {
                for &cell in cells.iter() {
                    for _ in 0..READS {
                        sum = sum.wrapping_add(black_box(cell).value(db));
                    }
                }
            }
            black_box(sum);
        });
}

/// [`field_reads`] in a session: each cell is adopted once, and its fields are read from the slot.
#[divan::bench]
fn field_reads_in(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            (db, cells)
        })
        .bench_local_refs(|(db, cells)| {
            let mut sum = 0_u32;
            salsa::with_session(db, |session| {
                for _ in 0..FIELD_PASSES {
                    for &cell in cells.iter() {
                        let slot = session.adopt_slot(black_box(cell)).unwrap();
                        for _ in 0..READS {
                            sum = sum.wrapping_add(Cell::value_in(slot, session));
                        }
                    }
                }
            })
            .unwrap();
            black_box(sum);
        });
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked(returns(copy))]
fn node_of(db: &impl Needs, cell: Cell) -> salsa::Detached<Node<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt(Node::new(db, cell.value(db))).unwrap())
    })
    .unwrap()
}

#[salsa::interned]
struct Name<'db> {
    #[returns(ref)]
    text: String,
}

/// Reads the field of a tracked struct, as a handler does. The structs are made in the timed part, for the
/// session's and the plain one alike, which is a small part of what is counted.
#[divan::bench]
fn tracked_reads(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            (db, cells)
        })
        .bench_local_refs(|(db, cells)| {
            let nodes: Vec<Node<'_>> = cells
                .iter()
                .map(|&cell| node_of(db, cell).to_db(db))
                .collect();
            let mut sum = 0_u32;
            for _ in 0..FIELD_PASSES {
                for &node in &nodes {
                    for _ in 0..READS {
                        sum = sum.wrapping_add(*black_box(node).weight(db));
                    }
                }
            }
            black_box(sum);
        });
}

/// [`tracked_reads`] in a session: each struct is adopted once per pass, and its field read from the slot.
#[divan::bench]
fn tracked_reads_in(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let cells = cells(&db);
            (db, cells)
        })
        .bench_local_refs(|(db, cells)| {
            let nodes: Vec<Node<'_>> = cells
                .iter()
                .map(|&cell| node_of(db, cell).to_db(db))
                .collect();
            let mut sum = 0_u32;
            salsa::with_session(db, |session| {
                for _ in 0..FIELD_PASSES {
                    for &node in &nodes {
                        let slot = session.adopt_slot(black_box(node)).unwrap();
                        for _ in 0..READS {
                            sum = sum.wrapping_add(*Node::weight_in(slot, session));
                        }
                    }
                }
            })
            .unwrap();
            black_box(sum);
        });
}

/// Reads the field of an interned struct.
#[divan::bench]
fn interned_reads(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let names: Vec<u32> = (0..ROWS as u32).collect();
            (db, names)
        })
        .bench_local_refs(|(db, names)| {
            let names: Vec<Name<'_>> = names
                .iter()
                .map(|n| Name::new(db, format!("name {n}")))
                .collect();
            let mut sum = 0_usize;
            for _ in 0..FIELD_PASSES {
                for &name in &names {
                    for _ in 0..READS {
                        sum = sum.wrapping_add(black_box(name).text(db).len());
                    }
                }
            }
            black_box(sum);
        });
}

/// [`interned_reads`] in a session.
#[divan::bench]
fn interned_reads_in(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            let names: Vec<u32> = (0..ROWS as u32).collect();
            (db, names)
        })
        .bench_local_refs(|(db, names)| {
            let names: Vec<Name<'_>> = names
                .iter()
                .map(|n| Name::new(db, format!("name {n}")))
                .collect();
            let mut sum = 0_usize;
            salsa::with_session(db, |session| {
                for _ in 0..FIELD_PASSES {
                    for &name in &names {
                        let slot = session.adopt_slot(black_box(name)).unwrap();
                        for _ in 0..READS {
                            sum = sum.wrapping_add(Name::text_in(slot, session).len());
                        }
                    }
                }
            })
            .unwrap();
            black_box(sum);
        });
}

/// Runs every query again because its input changed.
///
/// ```text
/// setup: compute every memo -> change every cell
/// timed: fetch every memo (each runs again)
/// ```
#[divan::bench(args = TYPES)]
fn executed(bencher: divan::Bencher, types: usize) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            let cells = cells(&db);
            run_all(&db, &cells, types);
            for &cell in &cells {
                let value = cell.value(&db);
                cell.set_value(&mut db).to(value + 1000);
            }
            (db, cells)
        })
        .bench_local_refs(|(db, cells)| {
            black_box(run_all(db, cells, types));
        });
}

/// Runs a query that reads memos that are cached, as queries do.
///
/// ```text
/// setup: compute every memo -> change what the parents read besides the memos
/// timed: run every parent again (each fetches `types` cached memos)
/// ```
///
/// Within a query the database is attached already, which `cached` pays for on every fetch.
#[divan::bench(args = TYPES)]
fn nested(bencher: divan::Bencher, types: usize) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            let cells = cells(&db);
            let config = Config::new(&db, types, 0);
            let expected: u32 = cells
                .iter()
                .map(|&cell| parent(&db, cell))
                .fold(0, u32::wrapping_add);
            config.set_stamp(&mut db).to(1);
            (db, cells, expected)
        })
        .bench_local_refs(|(db, cells, expected)| {
            let sum = cells
                .iter()
                .map(|&cell| parent(db, black_box(cell)))
                .fold(0, u32::wrapping_add);
            assert_eq!(black_box(sum), *expected);
        });
}

/// Runs parents again after what every child reads has changed, so that the children run within them.
///
/// ```text
/// setup: compute every memo -> change every cell
/// timed: run every parent again (each verifies, and runs, `types` children, then reads them)
/// ```
///
/// What a program does after an edit: queries that run within queries, none of them from outside.
#[divan::bench(args = TYPES)]
fn incremental(bencher: divan::Bencher, types: usize) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            let cells = cells(&db);
            Config::new(&db, types, 0);
            for &cell in &cells {
                black_box(parent(&db, cell));
            }
            for &cell in &cells {
                let value = cell.value(&db);
                cell.set_value(&mut db).to(value + 1000);
            }
            (db, cells)
        })
        .bench_local_refs(|(db, cells)| {
            let sum = cells
                .iter()
                .map(|&cell| parent(db, black_box(cell)))
                .fold(0, u32::wrapping_add);
            black_box(sum);
        });
}
