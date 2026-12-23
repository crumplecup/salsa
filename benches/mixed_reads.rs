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
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

fn main() {
    divan::main();
}

#[divan::bench]
fn interleaved_query_and_field_reads_same_revision(bencher: divan::Bencher) {
    let db = TestDb::default();
    let modules: Vec<_> = (0..32).map(|i| format!("module{i}")).collect();
    let mut names: Vec<_> = (0..32).map(|i| format!("var{i}")).collect();

    let mut source = String::new();
    for (i, name) in names.iter().enumerate() {
        let literal = if i % 2 == 0 { "1" } else { "\"hello\"" };
        writeln!(source, "{name} = {literal}").unwrap();
    }
    let files = modules
        .iter()
        .map(|module| File::new(&db, format!("{module}.py"), source.clone()))
        .collect();
    let project = Project::new(&db, files);

    // Read the symbols in a reproducible shuffled order.
    fastrand::Rng::with_seed(0).shuffle(&mut names);

    // Populate every memo and interned key before timing the same request again.
    inspect_symbols(&db, project, &modules, &names);
    bencher.bench_local(|| inspect_symbols(&db, project, &modules, &names));
}

/// A handle of the database's, kept without a lifetime.
macro_rules! kept {
    ($db:expr, $made:expr) => {
        salsa::with_session($db, |session| session.detach(session.adopt($made).unwrap())).unwrap()
    };
}

fn inspect_symbols(db: &impl Needs, project: Project, modules: &[String], names: &[String]) {
    for module in modules {
        let file = resolve_module(db, project, kept!(db, ModuleName::new(db, module.as_str())));
        let scope = module_scope(db, file);

        for name in names {
            let name = kept!(db, Name::new(db, name.as_str()));
            let symbol = Symbol::new(db, scope, name);
            let definition = resolve_symbol(db, symbol);
            let ty = inferred_type(db, definition.to_db(db));
            black_box((
                scope.to_db(db).file(db).path(db).as_str(),
                definition.to_db(db).line(db),
                ty.to_db(db).text(db).as_str(),
            ));
        }
    }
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
    files: Vec<File>,
}

#[salsa::interned]
struct ModuleName<'db> {
    #[returns(ref)]
    text: String,
}

#[salsa::tracked(returns(copy))]
fn resolve_module(
    db: &impl Needs,
    project: Project,
    module: salsa::Detached<ModuleName<'static>, TestDb>,
) -> File {
    let name = module.to_db(db).text(db).as_str();
    *project
        .files(db)
        .iter()
        .find(|file| file.path(db).strip_suffix(".py") == Some(name))
        .unwrap()
}

#[salsa::tracked]
struct Scope<'db> {
    #[returns(copy)]
    file: File,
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
fn module_scope(db: &impl Needs, file: File) -> salsa::Detached<Scope<'static>, _> {
    let definitions = file
        .source(db)
        .lines()
        .enumerate()
        .map(|(line, assignment)| {
            let (name, literal) = assignment.split_once(" = ").unwrap();
            let name = kept!(db, Name::new(db, name));
            kept!(db, Definition::new(db, name, line + 1, literal.to_owned()))
        })
        .collect();
    kept!(db, Scope::new(db, file, definitions))
}

#[salsa::interned]
struct Symbol<'db> {
    #[returns(copy)]
    scope: salsa::Detached<Scope<'static>, TestDb>,
    #[returns(copy)]
    name: salsa::Detached<Name<'static>, TestDb>,
}

#[salsa::tracked(returns(copy))]
fn resolve_symbol<'db>(
    db: &'db impl Needs,
    symbol: Symbol<'db>,
) -> salsa::Detached<Definition<'static>, _> {
    let name = symbol.name(db);
    *symbol
        .scope(db)
        .to_db(db)
        .definitions(db)
        .iter()
        .find(|def| def.to_db(db).name(db) == name)
        .unwrap()
}

#[salsa::tracked(returns(copy))]
fn inferred_type<'db>(
    db: &'db impl Needs,
    definition: Definition<'db>,
) -> salsa::Detached<Name<'static>, _> {
    let ty = if definition.literal(db).starts_with('"') {
        "str"
    } else {
        "int"
    };
    kept!(db, Name::new(db, ty))
}
