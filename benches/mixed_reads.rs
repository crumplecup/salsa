//! Measures the cost of interleaving memo hits, interner hits, and field reads in one revision.
//! The timed loop fetches cached queries keyed by input, interned, and tracked structs
//! and reads fields from all three. It looks up 32 symbols between visits to the module
//! queries, exercising cache locality when Salsa accesses other ingredients between hits.

use std::fmt::Write;
use std::hint::black_box;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<File>
    + salsa::Has<Name<'static>>
    + salsa::Has<Project>
    + salsa::Has<ModuleName<'static>>
    + salsa::Has<Scope<'static>>
    + salsa::Has<Definition<'static>>
    + salsa::Has<Symbol<'static>>
    + salsa::Has<resolve_module>
    + salsa::Has<module_scope>
    + salsa::Has<resolve_symbol>
    + salsa::Has<inferred_type>
{
}

#[salsa::db(jars(File, Name<'static>, Project, ModuleName<'static>, Scope<'static>, Definition<'static>, Symbol<'static>, resolve_module, module_scope, resolve_symbol, inferred_type))]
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

fn main() {
    divan::main();
}

#[divan::bench]
fn interleaved_query_and_field_reads_same_revision(bencher: divan::Bencher) {
    let (db, mut outside) = TestDb::open();
    let modules: Vec<_> = (0..32).map(|i| format!("module{i}")).collect();
    let mut names: Vec<_> = (0..32).map(|i| format!("var{i}")).collect();

    let mut source = String::new();
    for (i, name) in names.iter().enumerate() {
        let literal = if i % 2 == 0 { "1" } else { "\"hello\"" };
        writeln!(source, "{name} = {literal}").unwrap();
    }
    let (project, db) = outside
        .session(&db, |session| {
            let files = modules
                .iter()
                .map(|module| {
                    let made = File::new_in(session, format!("{module}.py"), source.clone()).key();
                    session.detach(made)
                })
                .collect();
            {
                let made = Project::new_in(session, files).key();
                session.detach(made)
            }
        })
        .map(|project| (project, db))
        .unwrap();

    // Read the symbols in a reproducible shuffled order.
    fastrand::Rng::with_seed(0).shuffle(&mut names);

    // Populate every memo and interned key before timing the same request again.
    inspect_symbols(&mut outside, &db, project, &modules, &names);
    bencher.bench_local(|| inspect_symbols(&mut outside, &db, project, &modules, &names));
}

fn inspect_symbols(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    project: salsa::Detached<Project, TestDb>,
    modules: &[String],
    names: &[String],
) {
    outside
        .session(db, |session| {
            let project = session.attach(project).unwrap();
            for module in modules {
                let made = ModuleName::new_in(session, module.as_str()).key();
                let module = session.detach(made);
                let file = resolve_module::in_session(session, project, module).unwrap();
                let scope = {
                    let arg = session.attach::<File>(file).unwrap();
                    module_scope::in_session(session, arg)
                }
                .unwrap();

                for name in names {
                    let made = Name::new_in(session, name.as_str()).key();
                    let name = session.detach(made);
                    let symbol = Symbol::new_in(session, scope, name).key();
                    let definition = resolve_symbol::in_session(session, symbol).unwrap();
                    let definition = {
                        let made = session.attach::<Definition<'static>>(definition).unwrap();
                        session.slotted(made)
                    };
                    let ty = inferred_type::in_session(session, definition.key()).unwrap();
                    let scope_file = Scope::file_in(
                        {
                            let made = session.attach::<Scope<'static>>(scope).unwrap();
                            session.slotted(made)
                        },
                        session,
                    );
                    let made = session.attach::<File>(scope_file).unwrap();
                    let file = session.slotted(made);
                    let made = session.attach::<Name<'static>>(ty).unwrap();
                    let ty = session.slotted(made);
                    black_box((
                        File::path_in(file, session).as_str(),
                        Definition::line_in(definition, session),
                        Name::text_in(ty, session).as_str(),
                    ));
                }
            }
        })
        .unwrap();
}

#[salsa::input]
struct File {
    #[returns(ref)]
    path: String,
    #[returns(ref)]
    source: String,
}

#[salsa::interned]
struct Name<'db> {
    #[returns(ref)]
    text: String,
}

#[salsa::input]
struct Project {
    #[returns(ref)]
    files: Vec<salsa::Detached<File, TestDb>>,
}

#[salsa::interned]
struct ModuleName<'db> {
    #[returns(ref)]
    text: String,
}

#[salsa::tracked(returns(copy))]
fn resolve_module<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    project: salsa::Branded<'db, 'b, Project>,
    module: salsa::Detached<ModuleName<'static>, TestDb>,
) -> Result<salsa::Detached<File, TestDb>, salsa::Stopped> {
    let name = ModuleName::text_in(
        {
            let made = query.attach(module).unwrap();
            query.slotted(made)
        },
        query,
    )
    .as_str();
    Ok(*Project::files_in(query.slotted(project), query)
        .iter()
        .find(|&&file| {
            File::path_in(
                {
                    let made = query.attach(file).unwrap();
                    query.slotted(made)
                },
                query,
            )
            .strip_suffix(".py")
                == Some(name)
        })
        .unwrap())
}

#[salsa::tracked]
struct Scope<'db> {
    #[returns(copy)]
    file: salsa::Detached<File, TestDb>,
    #[tracked]
    #[returns(ref)]
    definitions: Vec<salsa::Detached<Definition<'static>, TestDb>>,
}

#[salsa::tracked]
struct Definition<'db> {
    #[returns(copy)]
    name: salsa::Detached<Name<'static>, TestDb>,
    #[tracked]
    #[returns(copy)]
    line: usize,
    #[tracked]
    #[returns(ref)]
    literal: String,
}

#[salsa::tracked(returns(copy))]
fn module_scope<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    file: salsa::Branded<'db, 'b, File>,
) -> Result<salsa::Detached<Scope<'static>, TestDb>, salsa::Stopped> {
    let definitions = File::source_in(query.slotted(file), query)
        .lines()
        .enumerate()
        .map(|(line, assignment)| {
            let (name, literal) = assignment.split_once(" = ").unwrap();
            let made = Name::new_in(query, name).key();
            let name = query.detach(made);
            {
                let made = Definition::new_in(query, name, line + 1, literal.to_owned()).key();
                query.detach(made)
            }
        })
        .collect();
    Ok({
        let made = {
            let arg = query.detach(file);
            Scope::new_in(query, arg, definitions)
        }
        .key();
        query.detach(made)
    })
}

#[salsa::interned]
struct Symbol<'db> {
    #[returns(copy)]
    scope: salsa::Detached<Scope<'static>, TestDb>,
    #[returns(copy)]
    name: salsa::Detached<Name<'static>, TestDb>,
}

#[salsa::tracked(returns(copy))]
fn resolve_symbol<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    symbol: salsa::Branded<'db, 'b, Symbol<'db>>,
) -> Result<salsa::Detached<Definition<'static>, TestDb>, salsa::Stopped> {
    let symbol = query.slotted(symbol);
    let name = Symbol::name_in(symbol, query);
    let made = query.attach(Symbol::scope_in(symbol, query)).unwrap();
    let scope = query.slotted(made);
    Ok(*Scope::definitions_in(scope, query)
        .iter()
        .find(|&&def| {
            Definition::name_in(
                {
                    let made = query.attach(def).unwrap();
                    query.slotted(made)
                },
                query,
            ) == name
        })
        .unwrap())
}

#[salsa::tracked(returns(copy))]
fn inferred_type<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    definition: salsa::Branded<'db, 'b, Definition<'db>>,
) -> Result<salsa::Detached<Name<'static>, TestDb>, salsa::Stopped> {
    let ty = if Definition::literal_in(query.slotted(definition), query).starts_with('"') {
        "str"
    } else {
        "int"
    };
    Ok({
        let made = Name::new_in(query, ty).key();
        query.detach(made)
    })
}
