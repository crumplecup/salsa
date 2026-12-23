//! Test for cycle handling where a tracked struct created in the first revision
//! is stored in the final value of the cycle but isn't recreated in the second
//! iteration of the creating query.
//!
//! It's important that the creating query in the last iteration keeps *owning* the
//! tracked struct from the previous iteration, otherwise Salsa will discard it
//! and dereferencing the value panics.
mod common;

use common::LogDatabase;
use expect_test::expect;
use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = EventLoggerDatabase>
    + salsa::Has<ClassNode>
    + salsa::Has<TypeParamNode>
    + salsa::Has<Class<'static>>
    + salsa::Has<TypeParam<'static>>
    + salsa::Has<infer_class>
    + salsa::Has<infer_type_param>
{
}

common::event_logger_database!(
    jars(
        ClassNode,
        TypeParamNode,
        Class<'static>,
        TypeParam<'static>,
        infer_class,
        infer_type_param,
    )
);

impl Needs for EventLoggerDatabase {}

#[salsa::input(debug)]
struct ClassNode {
    name: String,
    #[returns(copy)]
    type_params: Option<TypeParamNode>,
}

#[salsa::input(debug)]
struct TypeParamNode {
    name: String,
    #[returns(copy)]
    constraint: Option<ClassNode>,
}

#[salsa::interned(debug)]
struct Class<'db> {
    name: String,
    #[returns(copy)]
    type_params: Option<salsa::Detached<TypeParam<'static>, EventLoggerDatabase>>,
}

#[salsa::tracked(debug)]
struct TypeParam<'db> {
    name: String,
    #[returns(copy)]
    constraint: Option<Type>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
enum Type {
    Class(salsa::Detached<Class<'static>, EventLoggerDatabase>),
    Unknown,
}

impl Type {
    fn class(&self) -> Option<salsa::Detached<Class<'static>, EventLoggerDatabase>> {
        match self {
            Type::Class(class) => Some(*class),
            Type::Unknown => None,
        }
    }
}

#[salsa::tracked(returns(copy), cycle_initial=infer_class_initial)]
fn infer_class(db: &impl Needs, node: ClassNode) -> Type {
    let class = Class::new(
        db,
        node.name(db),
        node.type_params(db).map(|tp| infer_type_param(db, tp)),
    );
    Type::Class(salsa::with_query(db, |query| query.detach(query.adopt(class).unwrap())).unwrap())
}

#[salsa::tracked(returns(copy))]
fn infer_type_param(
    db: &impl Needs,
    node: TypeParamNode,
) -> salsa::Detached<TypeParam<'static>, _> {
    fn unknown<'db>(db: &'db impl Needs, node: TypeParamNode) -> TypeParam<'db> {
        TypeParam::new(db, node.name(db).clone(), Some(Type::Unknown))
    }
    salsa::with_query(db, |query| {
        if let Some(constraint) = node.constraint(db) {
            // Reuse the type param from the class if any.
            // The example is a bit silly, because it's a reduction of what we have in Astral's type checker
            // but including all the details doesn't make sense. What's important for the test is
            // that this query doesn't re-create the `TypeParam` tracked struct in the second iteration
            // and instead returns the one from the first iteration which
            // then is returned in the overall result (Class).
            match infer_class(db, constraint) {
                Type::Class(class) => match class.to_db(db).type_params(db) {
                    Some(kept) => kept,
                    None => query.detach(query.adopt(unknown(db, node)).unwrap()),
                },
                Type::Unknown => query.detach(query.adopt(unknown(db, node)).unwrap()),
            }
        } else {
            query.detach(
                query
                    .adopt(TypeParam::new(db, node.name(db).clone(), None))
                    .unwrap(),
            )
        }
    })
    .unwrap()
}

fn infer_class_initial(
    _db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&Type>,
    _node: ClassNode,
) -> Type {
    Type::Unknown
}

#[test]
fn main() {
    let mut db = EventLoggerDatabase::default();

    // Class with a type parameter that's constrained to itself.
    // class Test[T: Test]: ...
    let class_node = ClassNode::new(&db, "Test".to_string(), None);
    let type_param_node = TypeParamNode::new(&db, "T".to_string(), Some(class_node));
    class_node
        .set_type_params(&mut db)
        .to(Some(type_param_node));

    let ty = infer_class(&db, class_node);

    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: infer_class(Id(0)) }",
            "WillCheckCancellation",
            "WillExecute { database_key: infer_type_param(Id(80)) }",
            "WillCheckCancellation",
            "DidInternValue { key: Class(Id(180)), revision: R2 }",
            "WillIterateCycle { database_key: infer_class(Id(0)), iteration: 1 }",
            "WillCheckCancellation",
            "WillExecute { database_key: infer_type_param(Id(80)) }",
            "WillCheckCancellation",
            "DidFinalizeCycle { database_key: infer_class(Id(0)), iteration: 1 }",
        ]"#]]);

    let class = ty.class().unwrap();
    let type_param = class.to_db(&db).type_params(&db).unwrap().to_db(&db);

    // Now read the name from the type param struct that was created in the first iteration of
    // `infer_type_param`. This should not panic!
    assert_eq!(type_param.name(&db), "T");
}
