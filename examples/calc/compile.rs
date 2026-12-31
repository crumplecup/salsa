use crate::ir::SourceProgram;
use crate::parser::parse_statements;
use crate::type_check::type_check_program;

#[salsa::tracked(returns(copy))]
pub fn compile<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl crate::Db>,
    source_program: salsa::Branded<'db, 'b, SourceProgram>,
) -> Result<(), salsa::Stopped> {
    let program = *parse_statements::in_query(query, source_program)?;
    {
        let arg = query.attach(program).unwrap();
        type_check_program::in_query(query, arg)
    }?;
    Ok(())
}
