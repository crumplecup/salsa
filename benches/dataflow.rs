//! Benchmark for fixpoint iteration cycle resolution.
//!
//! This benchmark simulates a (very simplified) version of a real dataflow analysis using fixpoint
//! iteration.
//!
//! A plain `main` and one case to a process, as a storage is one to a process: the case is the first argument, and its number, where it has one, the second.
//! The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to count the timed part alone.
use std::collections::BTreeSet;
use std::iter::IntoIterator;

use salsa::{Database as Db, Setter};

trait Needs:
    salsa::Database
    + Db
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Use>
    + salsa::Has<Definition>
    + salsa::Has<infer_use>
    + salsa::Has<infer_definition>
{
}

#[salsa::db(jars(Use, Definition, infer_use, infer_definition))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

/// A Use of a symbol.
#[salsa::input]
struct Use {
    #[returns(clone)]
    reaching_definitions: Vec<salsa::Detached<Definition, TestDb>>,
}

/// A Definition of a symbol, either of the form `base + increment` or `0 + increment`.
#[salsa::input]
struct Definition {
    #[returns(copy)]
    base: Option<salsa::Detached<Use, TestDb>>,
    #[returns(copy)]
    increment: usize,
}

#[derive(Eq, PartialEq, Clone, Debug)]
enum Type {
    Bottom,
    Values(Box<[usize]>),
    Top,
}

impl Type {
    fn join(tys: impl IntoIterator<Item = Type>) -> Type {
        let mut result = Type::Bottom;
        for ty in tys.into_iter() {
            result = match (result, ty) {
                (result, Type::Bottom) => result,
                (_, Type::Top) => Type::Top,
                (Type::Top, _) => Type::Top,
                (Type::Bottom, ty) => ty,
                (Type::Values(a_ints), Type::Values(b_ints)) => {
                    let mut set = BTreeSet::new();
                    set.extend(a_ints);
                    set.extend(b_ints);
                    Type::Values(set.into_iter().collect())
                }
            }
        }
        result
    }
}

#[salsa::tracked(returns(clone), cycle_fn=use_cycle_recover, cycle_initial=use_cycle_initial)]
fn infer_use<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    u: salsa::Branded<'db, 'b, Use>,
) -> Result<Type, salsa::Stopped> {
    let defs = Use::reaching_definitions_in(query.slotted(u), query);
    let mut infer = |def: salsa::Detached<Definition, TestDb>| {
        let def = query.attach(def).unwrap();
        (*infer_definition::in_query(query, def).unwrap()).clone()
    };
    Ok(match defs[..] {
        [] => Type::Bottom,
        [def] => infer(def),
        _ => Type::join(defs.iter().map(|&def| infer(def))),
    })
}

#[salsa::tracked(returns(clone), cycle_fn=def_cycle_recover, cycle_initial=def_cycle_initial)]
fn infer_definition<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    def: salsa::Branded<'db, 'b, Definition>,
) -> Result<Type, salsa::Stopped> {
    let def = query.slotted(def);
    let increment_ty = Type::Values(Box::from([Definition::increment_in(def, query)]));
    Ok(if let Some(base) = Definition::base_in(def, query) {
        let base_ty = (*{
            let arg = query.attach(base).unwrap();
            infer_use::in_query(query, arg)
        }?)
        .clone();
        add(&base_ty, &increment_ty)
    } else {
        increment_ty
    })
}

/// A definition `base + increment`, as the plain handle that the cases keep.
fn new_definition(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    base: Option<salsa::Detached<Use, TestDb>>,
    increment: usize,
) -> salsa::Detached<Definition, TestDb> {
    outside
        .session(db, |session| {
            let made = Definition::new_in(session, base, increment).key();
            session.detach(made)
        })
        .unwrap()
}

/// A use reached by `definitions`, as the plain handle that the cases keep.
fn new_use(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    definitions: Vec<salsa::Detached<Definition, TestDb>>,
) -> salsa::Detached<Use, TestDb> {
    outside
        .session(db, |session| {
            let made = Use::new_in(session, definitions).key();
            session.detach(made)
        })
        .unwrap()
}

fn type_of_use(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    u: salsa::Detached<Use, TestDb>,
) -> Type {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(u).unwrap();
                infer_use::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

fn type_of_definition(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    def: salsa::Detached<Definition, TestDb>,
) -> Type {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(def).unwrap();
                infer_definition::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

fn def_cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    last_provisional_value: Option<salsa::Provisional<'_, Type>>,
    _def: Definition,
) -> Type {
    last_provisional_value
        .map(salsa::Provisional::value)
        .cloned()
        .unwrap_or(Type::Bottom)
}

fn def_cycle_recover(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    cycle: &salsa::Cycle,
    _last_provisional_value: salsa::Provisional<'_, Type>,
    value: Type,
    _def: Definition,
) -> Type {
    cycle_recover(value, cycle.iteration())
}

fn use_cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    last_provisional_value: Option<salsa::Provisional<'_, Type>>,
    _use: Use,
) -> Type {
    last_provisional_value
        .map(salsa::Provisional::value)
        .cloned()
        .unwrap_or(Type::Bottom)
}

fn use_cycle_recover(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    cycle: &salsa::Cycle,
    _last_provisional_value: salsa::Provisional<'_, Type>,
    value: Type,
    _use: Use,
) -> Type {
    cycle_recover(value, cycle.iteration())
}

fn cycle_recover(value: Type, count: u32) -> Type {
    match &value {
        Type::Bottom => value,
        Type::Values(_) => {
            if count > 4 {
                Type::Top
            } else {
                value
            }
        }
        Type::Top => value,
    }
}

fn add(a: &Type, b: &Type) -> Type {
    match (a, b) {
        (Type::Bottom, _) | (_, Type::Bottom) => Type::Bottom,
        (Type::Top, _) | (_, Type::Top) => Type::Top,
        (Type::Values(a_ints), Type::Values(b_ints)) => {
            let mut set = BTreeSet::new();
            set.extend(
                a_ints
                    .into_iter()
                    .flat_map(|a| b_ints.into_iter().map(move |b| a + b)),
            );
            Type::Values(set.into_iter().collect())
        }
    }
}

fn converge_diverge() {
    let mut state = {
        let (mut db, mut outside) = TestDb::open();

        let defx0 = new_definition(&mut outside, &db, None, 0);
        let defy0 = new_definition(&mut outside, &db, None, 0);
        let defx1 = new_definition(&mut outside, &db, None, 0);
        let defy1 = new_definition(&mut outside, &db, None, 0);
        let use_x = new_use(&mut outside, &db, vec![defx0, defx1]);
        let use_y = new_use(&mut outside, &db, vec![defy0, defy1]);
        Definition::set_base(&mut outside, defx1, &mut db)
            .unwrap()
            .to(Some(use_y));
        Definition::set_base(&mut outside, defy1, &mut db)
            .unwrap()
            .to(Some(use_x));

        // prewarm cache
        let _ = type_of_use(&mut outside, &db, use_x);
        let _ = type_of_use(&mut outside, &db, use_y);

        (db, outside, defx1, use_x, use_y)
    };
    let (db, outside, defx1, use_x, use_y) = &mut state;
    timed(|| {
        // Set the increment on x to 0.
        Definition::set_increment(outside, *defx1, db)
            .unwrap()
            .to(0);

        // Both symbols converge on 0.
        assert_eq!(
            type_of_use(outside, db, *use_x),
            Type::Values(Box::from([0]))
        );
        assert_eq!(
            type_of_use(outside, db, *use_y),
            Type::Values(Box::from([0]))
        );

        // Set the increment on x to 1.
        Definition::set_increment(outside, *defx1, db)
            .unwrap()
            .to(1);

        // Now the loop diverges and we fall back to Top.
        assert_eq!(type_of_use(outside, db, *use_x), Type::Top);
        assert_eq!(type_of_use(outside, db, *use_y), Type::Top);
    });
}

/// Emulates a data flow problem of the form:
/// ```py
/// self.x0 = self.x1 + self.x2 + self.x3 + self.x4
/// self.x1 = self.x0 + self.x2 + self.x3 + self.x4
/// self.x2 = self.x0 + self.x1 + self.x3 + self.x4
/// self.x3 = self.x0 + self.x1 + self.x2 + self.x4
/// self.x4 = 0
/// ```
fn converge_diverge_nested() {
    let mut state = {
        let (mut db, mut outside) = TestDb::open();

        let def_x0 = new_definition(&mut outside, &db, None, 0);
        let def_x1 = new_definition(&mut outside, &db, None, 0);
        let def_x2 = new_definition(&mut outside, &db, None, 0);
        let def_x3 = new_definition(&mut outside, &db, None, 0);
        let def_x4 = new_definition(&mut outside, &db, None, 0);

        let use_x0 = new_use(&mut outside, &db, vec![def_x1, def_x2, def_x3, def_x4]);
        let use_x1 = new_use(&mut outside, &db, vec![def_x0, def_x2, def_x3, def_x4]);
        let use_x2 = new_use(&mut outside, &db, vec![def_x0, def_x1, def_x3, def_x4]);
        let use_x3 = new_use(&mut outside, &db, vec![def_x0, def_x1, def_x3, def_x4]);

        Definition::set_base(&mut outside, def_x0, &mut db)
            .unwrap()
            .to(Some(use_x0));
        Definition::set_base(&mut outside, def_x1, &mut db)
            .unwrap()
            .to(Some(use_x1));
        Definition::set_base(&mut outside, def_x2, &mut db)
            .unwrap()
            .to(Some(use_x2));
        Definition::set_base(&mut outside, def_x3, &mut db)
            .unwrap()
            .to(Some(use_x3));

        (db, outside, def_x0)
    };
    let (db, outside, def_x0) = &mut state;
    timed(|| {
        // All symbols converge on 0.
        assert_eq!(
            type_of_definition(outside, db, *def_x0),
            Type::Values(Box::from([0]))
        );
    });
}

/// Execute a cold chain of queries that support fixpoint iteration but never enter a cycle.
/// Starting from `x0 = 0`, each assignment adds one to the previous value.
/// Reading the last variable executes one use and one definition query per assignment.
fn acyclic_fixpoint_chain() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        let initial = new_definition(&mut outside, &db, None, 0);
        let mut last = new_use(&mut outside, &db, vec![initial]);
        for _ in 0..STEPS {
            let next = new_definition(&mut outside, &db, Some(last), 1);
            last = new_use(&mut outside, &db, vec![next]);
        }
        (db, outside, last)
    };
    let (db, outside, last) = &mut state;
    timed(|| {
        assert_eq!(
            type_of_use(outside, db, *last),
            Type::Values(Box::from([STEPS]))
        );
    });
}

/// A use reached by an initial assignment `x = 0` and 512 loop assignments
/// `x = x + 0`, all reading the same use. The type stabilizes at `{0}`
/// regardless of the number of assignments.
fn loop_assignments() -> (TestDb, salsa::Detached<Use, TestDb>, salsa::Outside<TestDb>) {
    let (mut db, mut outside) = TestDb::open();
    let x = new_use(&mut outside, &db, Vec::new());
    let mut defs = vec![new_definition(&mut outside, &db, None, 0)];
    defs.extend((0..512).map(|_| new_definition(&mut outside, &db, Some(x), 0)));
    Use::set_reaching_definitions(&mut outside, x, &mut db)
        .unwrap()
        .to(defs);
    (db, x, outside)
}

/// Infer the type from scratch. Flattening the cycle's dependencies into
/// each participating memo makes this quadratic in the number of assignments.
fn infer_cycle() {
    let mut state = (loop_assignments)();
    let (db, x, outside) = &mut state;
    timed(|| {
        assert_eq!(type_of_use(outside, db, *x), Type::Values(Box::from([0])));
    });
}

/// Revisit each assignment after an unrelated write. No type has changed,
/// but verifying each memo's flattened dependencies is also quadratic.
fn verify_cycle() {
    let mut state = {
        let (mut db, x, mut outside) = loop_assignments();
        let defs = outside
            .session(&db, |session| {
                Use::reaching_definitions_in(
                    {
                        let made = session.attach(x).unwrap();
                        session.slotted(made)
                    },
                    session,
                )
            })
            .unwrap();
        assert_eq!(
            type_of_use(&mut outside, &db, x),
            Type::Values(Box::from([0]))
        );
        for &def in &defs {
            assert_eq!(
                type_of_definition(&mut outside, &db, def),
                Type::Values(Box::from([0]))
            );
        }
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);
        (db, outside, defs)
    };
    let (db, outside, defs) = &mut state;
    timed(|| {
        for &def in defs.iter() {
            divan::black_box(type_of_definition(outside, db, def));
        }
    });
}

/// Steps of the chain.
const STEPS: usize = 16;

/// What is counted of a case: its setup is not.
#[inline(never)]
fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

/// One case to a process, as one storage is: the first argument is the case, and the second, where it has one, a number.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str).expect("a case") {
        "converge_diverge" => converge_diverge(),
        "converge_diverge_nested" => converge_diverge_nested(),
        "acyclic_fixpoint_chain" => acyclic_fixpoint_chain(),
        "infer_cycle" => infer_cycle(),
        "verify_cycle" => verify_cycle(),
        other => panic!("unknown case {other}"),
    }
}
