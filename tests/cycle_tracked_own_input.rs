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
    type_params: Option<salsa::Detached<TypeParamNode, EventLoggerDatabase>>,
}

#[salsa::input(debug)]
struct TypeParamNode {
    name: String,
    #[returns(copy)]
    constraint: Option<salsa::Detached<ClassNode, EventLoggerDatabase>>,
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
fn infer_class<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    node: salsa::Branded<'db, 'b, ClassNode>,
) -> Result<Type, salsa::Stopped> {
    let node = query.slotted(node);
    let name = ClassNode::name_in(node, query).clone();
    let type_params = match ClassNode::type_params_in(node, query) {
        Some(tp) => Some(*{
            let arg = query.attach(tp).unwrap();
            infer_type_param::in_query(query, arg)
        }?),
        None => None,
    };
    let class = Class::new_in(query, name, type_params);
    Ok(Type::Class(query.detach(class.key())))
}

#[salsa::tracked(returns(copy))]
fn infer_type_param<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, TypeParamNode>,
) -> Result<salsa::Detached<TypeParam<'static>, EventLoggerDatabase>, salsa::Stopped> {
    fn unknown<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        node: salsa::Slotted<'db, 'b, TypeParamNode>,
    ) -> salsa::Detached<TypeParam<'static>, EventLoggerDatabase> {
        let name = TypeParamNode::name_in(node, query).clone();
        {
            let made = TypeParam::new_in(query, name, Some(Type::Unknown)).key();
            query.detach(made)
        }
    }

    let node = query.slotted(node);
    Ok(
        if let Some(constraint) = TypeParamNode::constraint_in(node, query) {
            // Reuse the type param from the class if any.
            // The example is a bit silly, because it's a reduction of what we have in Astral's type checker
            // but including all the details doesn't make sense. What's important for the test is
            // that this query doesn't re-create the `TypeParam` tracked struct in the second iteration
            // and instead returns the one from the first iteration which
            // then is returned in the overall result (Class).
            match *{
                let arg = query.attach(constraint).unwrap();
                infer_class::in_query(query, arg)
            }? {
                Type::Class(class) => {
                    let made = query.attach::<Class<'static>>(class).unwrap();
                    let class = query.slotted(made);
                    match Class::type_params_in(class, query) {
                        Some(kept) => kept,
                        None => unknown(query, node),
                    }
                }
                Type::Unknown => unknown(query, node),
            }
        } else {
            let name = TypeParamNode::name_in(node, query).clone();
            {
                let made = TypeParam::new_in(query, name, None).key();
                query.detach(made)
            }
        },
    )
}

fn infer_class_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, Type>>,
    _node: ClassNode,
) -> Type {
    Type::Unknown
}

#[test]
fn main() {
    let (mut db, mut outside) = EventLoggerDatabase::open();

    // Class with a type parameter that's constrained to itself.
    // class Test[T: Test]: ...
    let (class_node, type_param_node) = outside
        .session(&db, |session| {
            let class_node = {
                let made = ClassNode::new_in(session, "Test".to_string(), None).key();
                session.detach(made)
            };
            let made = TypeParamNode::new_in(session, "T".to_string(), Some(class_node)).key();
            let type_param_node = session.detach(made);
            (class_node, type_param_node)
        })
        .unwrap();
    ClassNode::set_type_params(&mut outside, class_node, &mut db)
        .unwrap()
        .to(Some(type_param_node));

    let ty = outside
        .session(&db, |session| {
            {
                let arg = session.attach(class_node).unwrap();
                infer_class::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap();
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
    // Now read the name from the type param struct that was created in the first iteration of
    // `infer_type_param`. This should not panic!
    outside
        .session(&db, |session| {
            let made = session.attach::<Class<'static>>(class).unwrap();
            let class = session.slotted(made);
            let type_param = Class::type_params_in(class, session).unwrap();
            let type_param = {
                let made = session.attach::<TypeParam<'static>>(type_param).unwrap();
                session.slotted(made)
            };
            assert_eq!(TypeParam::name_in(type_param, session), "T");
        })
        .unwrap();
}
