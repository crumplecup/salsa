use db::CalcDatabaseImpl;
use ir::{Diagnostic, SourceProgram};

/// What the queries need of a database: the salsa structs and queries that they use.
pub trait Db:
    salsa::Database
    + salsa::Identity<Is = CalcDatabaseImpl>
    + salsa::Has<ir::SourceProgram>
    + salsa::Has<ir::VariableId<'static>>
    + salsa::Has<ir::FunctionId<'static>>
    + salsa::Has<ir::Program<'static>>
    + salsa::Has<ir::Function<'static>>
    + salsa::Has<ir::Span<'static>>
    + salsa::Has<ir::Diagnostic>
    + salsa::Has<compile::compile>
    + salsa::Has<parser::parse_statements>
    + salsa::Has<type_check::type_check_program>
    + salsa::Has<type_check::type_check_function>
    + salsa::Has<type_check::find_function>
{
}

impl Db for CalcDatabaseImpl {}

#[macro_use]
mod ir;
mod compile;
mod db;
mod parser;
mod type_check;

pub fn main() {
    let (db, mut outside) = CalcDatabaseImpl::open();
    let diagnostics = outside
        .session(&db, |session| {
            let source_program = SourceProgram::new_in(session, String::new()).key();
            compile::compile::in_session(session, source_program).unwrap();
            compile::compile::accumulated_in::<Diagnostic, _>(session, source_program)
                .unwrap()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap();
    eprintln!("{diagnostics:?}");
}
