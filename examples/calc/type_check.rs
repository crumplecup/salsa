#[cfg(test)]
use expect_test::expect;
use salsa::Accumulator;
#[cfg(test)]
use test_log::test;

use crate::ir::{
    Diagnostic, Expression, Function, FunctionId, Kept, Program, Span, StatementData, VariableId,
};

// ANCHOR: parse_statements
#[salsa::tracked(returns(copy))]
pub fn type_check_program<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl crate::Db>,
    program: salsa::Branded<'db, 'b, Program<'db>>,
) -> Result<(), salsa::Stopped> {
    let kept = query.detach(query.slotted(program).key());
    for statement in Program::statements_in(query.slotted(program), query) {
        match &statement.data {
            StatementData::Function(f) => {
                type_check_function::in_query(query, *f, kept)?;
            }
            StatementData::Print(e) => CheckExpression::new(query, kept, &[]).check(e),
        }
    }
    Ok(())
}

#[salsa::tracked(returns(copy))]
pub fn type_check_function<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl crate::Db>,
    function: Kept<Function<'static>>,
    program: Kept<Program<'static>>,
) -> Result<(), salsa::Stopped> {
    let made = query.attach(function).unwrap();
    let function = query.slotted(made);
    let (args, body) = (
        Function::args_in(function, query),
        Function::body_in(function, query),
    );
    CheckExpression::new(query, program, args).check(body);
    Ok(())
}

#[salsa::tracked(returns(copy))]
pub fn find_function<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl crate::Db>,
    program: Kept<Program<'static>>,
    name: Kept<FunctionId<'static>>,
) -> Result<Option<Kept<Function<'static>>>, salsa::Stopped> {
    let made = query.attach(program).unwrap();
    let program = query.slotted(made);
    Ok(Program::statements_in(program, query)
        .iter()
        .flat_map(|s| match &s.data {
            StatementData::Function(f)
                if Function::name_in(
                    {
                        let made = query.attach(*f).unwrap();
                        query.slotted(made)
                    },
                    query,
                ) == name =>
            {
                Some(*f)
            }
            _ => None,
        })
        .next())
}

struct CheckExpression<'input, 'q, 'r, 'db, 'b, Db: crate::Db> {
    query: &'q mut salsa::Query<'db, 'b, 'r, Db>,
    program: Kept<Program<'static>>,
    names_in_scope: &'input [Kept<VariableId<'static>>],
}

impl<'input, 'q, 'r, 'db, 'b, Db: crate::Db> CheckExpression<'input, 'q, 'r, 'db, 'b, Db> {
    pub fn new(
        query: &'q mut salsa::Query<'db, 'b, 'r, Db>,
        program: Kept<Program<'static>>,
        names_in_scope: &'input [Kept<VariableId<'static>>],
    ) -> Self {
        CheckExpression {
            query,
            program,
            names_in_scope,
        }
    }
}

impl<Db: crate::Db> CheckExpression<'_, '_, '_, '_, '_, Db> {
    fn text_of_variable(&mut self, v: Kept<VariableId<'static>>) -> &str {
        let v = self.query.attach(v).unwrap();
        VariableId::text_in(self.query.slotted(v), self.query)
    }

    fn text_of_function(&mut self, f: Kept<FunctionId<'static>>) -> &str {
        let f = self.query.attach(f).unwrap();
        FunctionId::text_in(self.query.slotted(f), self.query)
    }

    fn check(&mut self, expression: &Expression) {
        match &expression.data {
            crate::ir::ExpressionData::Op(left, _, right) => {
                self.check(left);
                self.check(right);
            }
            crate::ir::ExpressionData::Number(_) => {}
            crate::ir::ExpressionData::Variable(v) => {
                if !self.names_in_scope.contains(v) {
                    let message = format!(
                        "the variable `{}` is not declared",
                        self.text_of_variable(*v)
                    );
                    self.report_error(expression.span, message);
                }
            }
            crate::ir::ExpressionData::Call(f, args) => {
                if self.find_function(*f).is_none() {
                    let message = format!(
                        "the function `{}` is not declared",
                        self.text_of_function(*f)
                    );
                    self.report_error(expression.span, message);
                }
                for arg in args {
                    self.check(arg);
                }
            }
        }
    }

    fn find_function(&mut self, f: Kept<FunctionId<'static>>) -> Option<Kept<Function<'static>>> {
        *find_function::in_query(self.query, self.program, f).unwrap()
    }

    fn report_error(&mut self, span: Kept<Span<'static>>, message: String) {
        let span = self.query.attach(span).unwrap();
        let span = self.query.slotted(span);
        Diagnostic::new(
            Span::start_in(span, self.query),
            Span::end_in(span, self.query),
            message,
        )
        .accumulate_in(self.query);
    }
}

/// Create a new database with the given source text and parse the result.
/// Returns the statements and the diagnostics generated.
#[cfg(test)]
fn check_string(
    source_text: &str,
    expected_diagnostics: expect_test::Expect,
    edits: &[(&str, expect_test::Expect)],
) {
    use salsa::Setter;

    use crate::db::CalcDatabaseImpl;
    use crate::ir::SourceProgram;
    use crate::parser::parse_statements;

    // Create the database
    let (mut db, mut outside) = CalcDatabaseImpl::open();
    db.enable_logging();

    // Create the source program
    let source_program = outside
        .session(&db, |session| {
            let made = SourceProgram::new_in(session, source_text.to_string()).key();
            session.detach(made)
        })
        .unwrap();

    // Invoke the parser and read out any diagnostics
    let rendered_diagnostics: String = outside
        .session(&db, |session| {
            let source = session.adopt(source_program).unwrap();
            let program = session
                .attach::<Program<'static>>(parse_statements::in_session(session, source).unwrap())
                .unwrap();
            type_check_program::accumulated_in::<Diagnostic, _>(session, program)
                .unwrap()
                .into_iter()
                .map(|d| d.render(SourceProgram::text_in(session.slotted(source), session)))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap();
    expected_diagnostics.assert_eq(&rendered_diagnostics);

    // Apply edits and check diagnostics/logs after each one
    for (new_source_text, expected_diagnostics) in edits {
        SourceProgram::set_text(source_program, &mut db).to(new_source_text.to_string());

        outside
            .session(&db, |session| {
                let source = session.adopt(source_program).unwrap();
                let program = session
                    .attach::<Program<'static>>(
                        parse_statements::in_session(session, source).unwrap(),
                    )
                    .unwrap();
                expected_diagnostics.assert_debug_eq(
                    &type_check_program::accumulated_in::<Diagnostic, _>(session, program).unwrap(),
                );
            })
            .unwrap();
    }
}

#[test]
fn check_print() {
    check_string("print 1 + 2", expect![""], &[]);
}

#[test]
fn check_bad_variable_in_program() {
    check_string(
        "print a + b",
        expect![[r#"
            error: the variable `a` is not declared
             --> input:2:7
              |
            2 | print a + b
              |       ^^ here
            error: the variable `b` is not declared
             --> input:2:11
              |
            2 | print a + b
              |           ^ here"#]],
        &[],
    );
}

#[test]
fn check_bad_function_in_program() {
    check_string(
        "print a(22)",
        expect![[r#"
            error: the function `a` is not declared
             --> input:2:7
              |
            2 | print a(22)
              |       ^^^^^ here"#]],
        &[],
    );
}

#[test]
fn check_bad_variable_in_function() {
    check_string(
        "
            fn add_one(a) = a + b
            print add_one(22)
        ",
        expect![[r#"
            error: the variable `b` is not declared
             --> input:4:33
              |
            4 |               fn add_one(a) = a + b
              |  _________________________________^
            5 | |             print add_one(22)
              | |____________^ here"#]],
        &[],
    );
}

#[test]
fn check_bad_function_in_function() {
    check_string(
        "
            fn add_one(a) = add_two(a) + b
            print add_one(22)
        ",
        expect![[r#"
            error: the function `add_two` is not declared
             --> input:4:29
              |
            4 |             fn add_one(a) = add_two(a) + b
              |                             ^^^^^^^^^^ here
            error: the variable `b` is not declared
             --> input:4:42
              |
            4 |               fn add_one(a) = add_two(a) + b
              |  __________________________________________^
            5 | |             print add_one(22)
              | |____________^ here"#]],
        &[],
    );
}

#[test]
fn fix_bad_variable_in_function() {
    check_string(
        "
            fn double(a) = a * b
            fn quadruple(a) = double(double(a))
            print quadruple(2)
        ",
        expect![[r#"
            error: the variable `b` is not declared
             --> input:4:32
              |
            4 |               fn double(a) = a * b
              |  ________________________________^
            5 | |             fn quadruple(a) = double(double(a))
              | |____________^ here"#]],
        &[(
            "
                fn double(a) = a * 2
                fn quadruple(a) = double(double(a))
                print quadruple(2)
            ",
            expect![[r#"
                []
            "#]],
        )],
    );
}
