//! Test case for fixpoint iteration cycle resolution.
//!
//! This test case is intended to simulate a (very simplified) version of a real dataflow analysis
//! using fixpoint iteration.
use std::collections::BTreeSet;
use std::iter::IntoIterator;

use salsa::{Database as Db, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + Db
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

/// A new input, as the database holds it.
macro_rules! make {
    ($outside:expr, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// The type of a use, asked of the database.
fn use_type(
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

fn def_cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, Type>>,
    _def: Definition,
) -> Type {
    Type::Bottom
}

fn def_cycle_recover(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    cycle: &salsa::Cycle,
    last_provisional_value: salsa::Provisional<'_, Type>,
    value: Type,
    _def: Definition,
) -> Type {
    if &value == last_provisional_value.value() {
        value
    } else {
        cycle_recover(value, cycle.iteration())
    }
}

fn use_cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, Type>>,
    _use: Use,
) -> Type {
    Type::Bottom
}

fn use_cycle_recover(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    cycle: &salsa::Cycle,
    last_provisional_value: salsa::Provisional<'_, Type>,
    value: Type,
    _use: Use,
) -> Type {
    if &value == last_provisional_value.value() {
        value
    } else {
        cycle_recover(value, cycle.iteration())
    }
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

/// x = 1
#[test]
fn simple() {
    let (db, mut outside) = TestDb::open();

    let def = make!(outside, &db, Definition, None, 1);
    let u = make!(outside, &db, Use, vec![def]);

    let ty = use_type(&mut outside, &db, u);

    assert_eq!(ty, Type::Values(Box::from([1])));
}

/// x = 1 if flag else 2
#[test]
fn union() {
    let (db, mut outside) = TestDb::open();

    let def1 = make!(outside, &db, Definition, None, 1);
    let def2 = make!(outside, &db, Definition, None, 2);
    let u = make!(outside, &db, Use, vec![def1, def2]);

    let ty = use_type(&mut outside, &db, u);

    assert_eq!(ty, Type::Values(Box::from([1, 2])));
}

/// x = 1 if flag else 2; y = x + 1
#[test]
fn union_add() {
    let (db, mut outside) = TestDb::open();

    let x1 = make!(outside, &db, Definition, None, 1);
    let x2 = make!(outside, &db, Definition, None, 2);
    let x_use = make!(outside, &db, Use, vec![x1, x2]);
    let y_def = make!(outside, &db, Definition, Some(x_use), 1);
    let y_use = make!(outside, &db, Use, vec![y_def]);

    let ty = use_type(&mut outside, &db, y_use);

    assert_eq!(ty, Type::Values(Box::from([2, 3])));
}

/// x = 1; loop { x = x + 0 }
#[test]
fn cycle_converges_then_diverges() {
    let (mut db, mut outside) = TestDb::open();

    let def1 = make!(outside, &db, Definition, None, 1);
    let def2 = make!(outside, &db, Definition, None, 0);
    let u = make!(outside, &db, Use, vec![def1, def2]);
    Definition::set_base(&mut outside, def2, &mut db)
        .unwrap()
        .to(Some(u));

    let ty = use_type(&mut outside, &db, u);

    // Loop converges on 1
    assert_eq!(ty, Type::Values(Box::from([1])));

    // Set the increment on x from 0 to 1
    let new_increment = 1;
    Definition::set_increment(&mut outside, def2, &mut db)
        .unwrap()
        .to(new_increment);

    // Now the loop diverges and we fall back to Top
    assert_eq!(use_type(&mut outside, &db, u), Type::Top);
}

/// x = 1; loop { x = x + 1 }
#[test]
fn cycle_diverges_then_converges() {
    let (mut db, mut outside) = TestDb::open();

    let def1 = make!(outside, &db, Definition, None, 1);
    let def2 = make!(outside, &db, Definition, None, 1);
    let u = make!(outside, &db, Use, vec![def1, def2]);
    Definition::set_base(&mut outside, def2, &mut db)
        .unwrap()
        .to(Some(u));

    let ty = use_type(&mut outside, &db, u);

    // Loop diverges. Cut it off and fallback to Type::Top
    assert_eq!(ty, Type::Top);

    // Set the increment from 1 to 0.
    Definition::set_increment(&mut outside, def2, &mut db)
        .unwrap()
        .to(0);

    // Now the loop converges on 1.
    assert_eq!(use_type(&mut outside, &db, u), Type::Values(Box::from([1])));
}

/// x = 0; y = 0; loop { x = y + 0; y = x + 0 }
#[test_log::test]
fn multi_symbol_cycle_converges_then_diverges() {
    let (mut db, mut outside) = TestDb::open();

    let defx0 = make!(outside, &db, Definition, None, 0);
    let defy0 = make!(outside, &db, Definition, None, 0);
    let defx1 = make!(outside, &db, Definition, None, 0);
    let defy1 = make!(outside, &db, Definition, None, 0);
    let use_x = make!(outside, &db, Use, vec![defx0, defx1]);
    let use_y = make!(outside, &db, Use, vec![defy0, defy1]);
    Definition::set_base(&mut outside, defx1, &mut db)
        .unwrap()
        .to(Some(use_y));
    Definition::set_base(&mut outside, defy1, &mut db)
        .unwrap()
        .to(Some(use_x));

    // Both symbols converge on 0
    assert_eq!(
        use_type(&mut outside, &db, use_x),
        Type::Values(Box::from([0]))
    );
    assert_eq!(
        use_type(&mut outside, &db, use_y),
        Type::Values(Box::from([0]))
    );

    // Set the increment on x to 0.
    Definition::set_increment(&mut outside, defx1, &mut db)
        .unwrap()
        .to(0);

    // Both symbols still converge on 0.
    assert_eq!(
        use_type(&mut outside, &db, use_x),
        Type::Values(Box::from([0]))
    );
    assert_eq!(
        use_type(&mut outside, &db, use_y),
        Type::Values(Box::from([0]))
    );

    // Set the increment on x from 0 to 1.
    Definition::set_increment(&mut outside, defx1, &mut db)
        .unwrap()
        .to(1);

    // Now the loop diverges and we fall back to Top.
    assert_eq!(use_type(&mut outside, &db, use_x), Type::Top);
    assert_eq!(use_type(&mut outside, &db, use_y), Type::Top);
}
