#![allow(clippy::needless_borrow)]

use ordered_float::OrderedFloat;

/// A handle to a salsa struct of the calculator's database, kept without a lifetime: what the syntax tree holds.
pub type Kept<S> = salsa::Detached<S, crate::db::CalcDatabaseImpl>;

/// Keeps a salsa struct that was just made, as the syntax tree holds it: by its id, with no lifetime.
macro_rules! keep {
    ($db:expr, $made:expr) => {{
        let made = $made;
        salsa::with_session($db, |session| session.detach(session.adopt(made).unwrap())).unwrap()
    }};
}

// ANCHOR: input
#[salsa::input(debug)]
pub struct SourceProgram {
    #[returns(deref)]
    pub text: String,
}
// ANCHOR_END: input

// ANCHOR: interned_ids
#[salsa::interned(debug)]
pub struct VariableId<'db> {
    #[returns(deref)]
    pub text: String,
}

#[salsa::interned(debug)]
pub struct FunctionId<'db> {
    #[returns(deref)]
    pub text: String,
}
// ANCHOR_END: interned_ids

// ANCHOR: program
#[salsa::tracked(debug)]
pub struct Program<'db> {
    #[tracked]
    #[returns(deref)]
    pub statements: Vec<Statement>,
}
// ANCHOR_END: program

// ANCHOR: statements_and_expressions
#[derive(Eq, PartialEq, Debug, Hash)]
pub struct Statement {
    pub span: Kept<Span<'static>>,

    pub data: StatementData,
}

impl Statement {
    pub fn new(span: Kept<Span<'static>>, data: StatementData) -> Self {
        Statement { span, data }
    }
}

#[derive(Eq, PartialEq, Debug, Hash)]
pub enum StatementData {
    /// Defines `fn <name>(<args>) = <body>`
    Function(Kept<Function<'static>>),
    /// Defines `print <expr>`
    Print(Expression),
}

#[derive(Eq, PartialEq, Debug, Hash)]
pub struct Expression {
    pub span: Kept<Span<'static>>,

    pub data: ExpressionData,
}

impl Expression {
    pub fn new(span: Kept<Span<'static>>, data: ExpressionData) -> Self {
        Expression { span, data }
    }
}

#[derive(Eq, PartialEq, Debug, Hash)]
pub enum ExpressionData {
    Op(Box<Expression>, Op, Box<Expression>),
    Number(OrderedFloat<f64>),
    Variable(Kept<VariableId<'static>>),
    Call(Kept<FunctionId<'static>>, Vec<Expression>),
}

#[derive(Eq, PartialEq, Copy, Clone, Hash, Debug, salsa::SalsaValue)]
pub enum Op {
    Add,
    Subtract,
    Multiply,
    Divide,
}
// ANCHOR_END: statements_and_expressions

// ANCHOR: functions
#[salsa::tracked(debug)]
pub struct Function<'db> {
    #[returns(copy)]
    pub name: Kept<FunctionId<'static>>,

    #[returns(copy)]
    name_span: Kept<Span<'static>>,

    #[tracked]
    #[returns(deref)]
    pub args: Vec<Kept<VariableId<'static>>>,

    #[tracked]
    pub body: Expression,
}
// ANCHOR_END: functions

#[salsa::tracked(debug)]
pub struct Span<'db> {
    #[tracked]
    #[returns(copy)]
    pub start: usize,
    #[tracked]
    #[returns(copy)]
    pub end: usize,
}

// ANCHOR: diagnostic
#[salsa::accumulator]
#[derive(Debug)]
#[allow(dead_code)] // Debug impl uses them
pub struct Diagnostic {
    pub start: usize,
    pub end: usize,
    pub message: String,
}
// ANCHOR_END: diagnostic

impl Diagnostic {
    pub fn new(start: usize, end: usize, message: String) -> Self {
        Diagnostic {
            start,
            end,
            message,
        }
    }

    #[cfg(test)]
    pub fn render(&self, db: &impl crate::Db, src: SourceProgram) -> String {
        use annotate_snippets::*;
        let line_start = src.text(db)[..self.start].lines().count() + 1;
        let report = [Level::ERROR.primary_title(&self.message).element(
            Snippet::source(src.text(db))
                .line_start(line_start)
                .path("input")
                .fold(true)
                .annotation(
                    AnnotationKind::Primary
                        .span(self.start..self.end)
                        .label("here"),
                ),
        )];
        Renderer::plain().render(&report).to_string()
    }
}
