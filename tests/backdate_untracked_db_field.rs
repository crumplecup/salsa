use salsa::Setter;

trait Needs:
    salsa::Database
    + Db
    + salsa::Has<MyInput>
    + salsa::Has<dep_a_db>
    + salsa::Has<dep_b_db>
    + salsa::Has<db_field_branch_query>
{
}

impl Needs for ExtraFieldDatabase {}

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

trait Db: salsa::Database {
    /// Untracked database state. Reading this inside a tracked query is a footgun.
    fn extra(&self) -> u32;
}

#[salsa::db(jars(MyInput, dep_a_db, dep_b_db, db_field_branch_query))]
#[derive(Clone)]
struct ExtraFieldDatabase {
    storage: salsa::Storage<Self>,
    extra: u32,
}

impl ExtraFieldDatabase {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (
            Self {
                storage,
                extra: Default::default(),
            },
            outside,
        )
    }
}

impl salsa::Database for ExtraFieldDatabase {}

impl Db for ExtraFieldDatabase {
    fn extra(&self) -> u32 {
        self.extra
    }
}

impl ExtraFieldDatabase {
    fn set_extra(&mut self, value: u32) {
        self.extra = value;
    }
}

#[salsa::tracked(returns(copy))]
fn dep_a_db<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn dep_b_db<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn db_field_branch_query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    a: salsa::Branded<'db, 'b, MyInput>,
    b: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(if query.db().extra() == 0 {
        *dep_a_db::in_query(query, a)?
    } else {
        *dep_b_db::in_query(query, b)?
    })
}

/// The entry from outside a query, for inputs that are found live.
fn branch(
    outside: &mut salsa::Outside<ExtraFieldDatabase>,
    db: &ExtraFieldDatabase,
    a: salsa::Detached<MyInput, ExtraFieldDatabase>,
    b: salsa::Detached<MyInput, ExtraFieldDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            let (a, b) = (session.attach(a).unwrap(), session.attach(b).unwrap());
            db_field_branch_query::in_session(session, a, b).unwrap()
        })
        .unwrap()
}

#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "returned the same value"))]
fn db_field_branch_can_trip_backdate_assertion() {
    let (mut db, mut outside) = ExtraFieldDatabase::open();
    db.set_extra(0);

    let [a, b] = outside
        .session(&db, |session| {
            [0, 0].map(|field| {
                let made = MyInput::new_in(session, field).key();
                session.detach(made)
            })
        })
        .unwrap()
        .map(|input| input);

    // R1: depends on `a`, returns 0
    assert_eq!(branch(&mut outside, &db, a, b), 0);

    // R2: force the memo to have a recent changed_at.
    MyInput::set_field(&mut outside, a, &mut db).unwrap().to(1);
    assert_eq!(branch(&mut outside, &db, a, b), 1);

    // R3: return to 0 (still depending on `a`).
    MyInput::set_field(&mut outside, a, &mut db).unwrap().to(0);
    assert_eq!(branch(&mut outside, &db, a, b), 0);

    // R4/R5: switch branch via untracked db field, and force re-execution by changing `a`.
    // New execution returns 0 (equal) but depends only on older `b`, triggering the backdate check.
    db.set_extra(1);
    MyInput::set_field(&mut outside, a, &mut db).unwrap().to(1);
    let _ = branch(&mut outside, &db, a, b);
}
