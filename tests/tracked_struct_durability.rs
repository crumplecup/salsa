/// Test that high durabilities can't cause "access tracked struct from previous revision" panic.
///
/// The test models a situation where we have two File inputs (0, 1), where `File(0)` has LOW
/// durability and `File(1)` has HIGH durability. We can query an `index` for each file, and a
/// `definitions` from that index (just a sub-part of the index), and we can `infer` each file. The
/// `index` and `definitions` queries depend only on the `File` they operate on, but the `infer`
/// query has some other dependencies: `infer(0)` depends on `infer(1)`, and `infer(1)` also
/// depends directly on `File(0)`.
///
/// The panic occurs (in versions of Salsa without a fix) because `definitions(1)` is high
/// durability, and depends on `index(1)` which is also high durability. `index(1)` creates the
/// tracked struct `Definition(1)`, and `infer(1)` (which is low durability) depends on
/// `Definition.file(1)`.
///
/// After a change to `File(0)` (low durability), we only shallowly verify `definitions(1)` -- it
/// passes shallow verification due to durability. We take care to mark-validated the outputs of
/// `definitions(1)`, but we never verify `index(1)` at all (deeply or shallowly), which means we
/// never mark `Definition(1)` validated. So when we deep-verify `infer(1)`, we try to access its
/// dependency `Definition.file(1)`, and hit the panic because we are accessing a tracked struct
/// that has never been re-validated or re-recreated in R2.
use salsa::{Durability, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Database>
    + Db
    + salsa::Has<File>
    + salsa::Has<Definition<'static>>
    + salsa::Has<Index<'static>>
    + salsa::Has<Definitions<'static>>
    + salsa::Has<Inference<'static>>
    + salsa::Has<index>
    + salsa::Has<definitions>
    + salsa::Has<infer>
    + salsa::Has<check>
{
}

trait Db: salsa::Database {
    fn file(&self, idx: usize) -> salsa::Detached<File, Database>;
}

#[salsa::input]
struct File {
    #[returns(copy)]
    field: usize,
}

#[salsa::tracked]
struct Definition<'db> {
    #[tracked]
    #[returns(copy)]
    file: salsa::Detached<File, Database>,
}

#[salsa::tracked]
struct Index<'db> {
    #[tracked]
    #[returns(copy)]
    definitions: salsa::Detached<Definitions<'static>, Database>,
}

#[salsa::tracked]
struct Definitions<'db> {
    #[tracked]
    #[returns(copy)]
    definition: salsa::Detached<Definition<'static>, Database>,
}

#[salsa::tracked]
struct Inference<'db> {
    #[tracked]
    #[returns(copy)]
    definition: salsa::Detached<Definition<'static>, Database>,
}

#[salsa::tracked(returns(copy))]
fn index<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    file: salsa::Branded<'db, 'b, File>,
) -> Result<salsa::Detached<Index<'static>, Database>, salsa::Stopped> {
    let _ = File::field_in(query.slotted(file), query);
    let plain = query.detach(file);
    let made = Definition::new_in(query, plain).slotted().key();
    let definition = query.detach(made);
    let made = Definitions::new_in(query, definition).slotted().key();
    let definitions = query.detach(made);
    Ok({
        let made = Index::new_in(query, definitions).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn definitions<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    file: salsa::Branded<'db, 'b, File>,
) -> Result<salsa::Detached<Definitions<'static>, Database>, salsa::Stopped> {
    let index = *index::in_query(query, file)?;
    Ok(Index::definitions_in(
        {
            let made = query.attach::<Index<'static>>(index).unwrap();
            query.slotted(made)
        },
        query,
    ))
}

#[salsa::tracked(returns(copy))]
fn infer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    definition: salsa::Branded<'db, 'b, Definition<'db>>,
) -> Result<salsa::Detached<Inference<'static>, Database>, salsa::Stopped> {
    let file = Definition::file_in(query.slotted(definition), query);
    let file = query.attach(file).unwrap();
    Ok(if File::field_in(query.slotted(file), query) < 1 {
        let dependent_file = query.attach(query.db().file(1)).unwrap();
        let defs = *definitions::in_query(query, dependent_file)?;
        let next = Definitions::definition_in(
            {
                let made = query.attach::<Definitions<'static>>(defs).unwrap();
                query.slotted(made)
            },
            query,
        );
        *{
            let arg = query.attach::<Definition<'static>>(next).unwrap();
            infer::in_query(query, arg)
        }?
    } else {
        File::field_in(
            {
                let made = query.attach(query.db().file(0)).unwrap();
                query.slotted(made)
            },
            query,
        );
        index::in_query(query, file)?;
        let kept = query.detach(definition);
        {
            let made = Inference::new_in(query, kept).slotted().key();
            query.detach(made)
        }
    })
}

#[salsa::tracked(returns(copy))]
fn check<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    file: salsa::Branded<'db, 'b, File>,
) -> Result<salsa::Detached<Inference<'static>, Database>, salsa::Stopped> {
    let defs = *definitions::in_query(query, file)?;
    let definition = Definitions::definition_in(
        {
            let made = query.attach::<Definitions<'static>>(defs).unwrap();
            query.slotted(made)
        },
        query,
    );
    Ok(*{
        let arg = query.attach::<Definition<'static>>(definition).unwrap();
        infer::in_query(query, arg)
    }?)
}

#[salsa::db(jars(File, Definition<'static>, Index<'static>, Definitions<'static>, Inference<'static>, index, definitions, infer, check))]
#[derive(Clone)]
struct Database {
    storage: salsa::Storage<Self>,
    files: Vec<salsa::Detached<File, Database>>,
}

impl Database {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (
            Self {
                storage,
                files: Default::default(),
            },
            outside,
        )
    }
}

impl salsa::Database for Database {}

impl Needs for Database {}

impl Db for Database {
    fn file(&self, idx: usize) -> salsa::Detached<File, Database> {
        self.files[idx]
    }
}

/// What checking the file gives: the field of the file of the definition that it was inferred of.
fn checked(
    outside: &mut salsa::Outside<Database>,
    db: &Database,
    file: salsa::Detached<File, Database>,
) -> usize {
    outside
        .session(db, |session| {
            let inference = {
                let arg = session.attach(file).unwrap();
                check::in_session(session, arg)
            }
            .unwrap();
            let inference = {
                let made = session.attach::<Inference<'static>>(inference).unwrap();
                session.slotted(made)
            };
            let definition = Inference::definition_in(inference, session);
            let definition = {
                let made = session.attach::<Definition<'static>>(definition).unwrap();
                session.slotted(made)
            };
            let file = Definition::file_in(definition, session);
            File::field_in(
                {
                    let made = session.attach(file).unwrap();
                    session.slotted(made)
                },
                session,
            )
        })
        .unwrap()
}

#[test]
fn execute() {
    let (mut db, mut outside) = Database::open();

    // Create a file 0 with low durability, and a file 1 with high durability.
    let file0 = outside
        .session(&db, |session| {
            let made = File::new_in(session, 0).key();
            session.detach(made)
        })
        .unwrap();
    db.files.push(file0);

    let file1 = outside
        .session(&db, |session| {
            let made = File::new_in(session, 1).key();
            session.detach(made)
        })
        .unwrap();
    File::set_field(&mut outside, file1, &mut db)
        .unwrap()
        .with_durability(Durability::HIGH)
        .to(1);
    db.files.push(file1);

    // check(0) -> infer(0) -> definitions(0) -> index(0)
    //                     \-> infer(1) -> definitions(1) -> index(1)
    assert_eq!(checked(&mut outside, &db, file0), 1);

    // update the low durability file 0
    File::set_field(&mut outside, file0, &mut db).unwrap().to(0);

    // Re-query check(0). definitions(1) is high durability so it short-circuits in shallow-verify,
    // meaning we never verify index(1) at all, but index(1) created the tracked struct
    // Definition(1), so we never validate Definition(1) in R2, so when we try to verify
    // Definition.file(1) (as an input of infer(1) ) we hit a panic for trying to use a struct that
    // isn't validated in R2.
    checked(&mut outside, &db, file0);
}
