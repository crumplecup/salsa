#![cfg(feature = "persistence")]

mod common;
#[path = "common/process.rs"]
mod process;

use common::LogDatabase;
use salsa::{Database, Durability, Setter};

/// The struct that `key` names in the storage that was restored: the id is what a saved state keeps, and the storage that was
/// restored is the one of a later process than the handle was made in.
fn same_id<'s, 'b, Db, S>(
    session: &salsa::Session<'s, 'b, '_, Db, salsa::Outer>,
    key: salsa::Detached<S, Db>,
) -> salsa::Branded<'s, 'b, S>
where
    Db: salsa::Database,
    S: salsa::plumbing::SalsaStructInDb + salsa::plumbing::InDb<Db>,
{
    session.adopt_id::<S>(key.id()).unwrap()
}

/// The handle for the input that `bits` names in `db`, a storage that a state was restored into: a handle is not carried to another
/// process, its number is.
fn reseat<Db: salsa::Database>(
    outside: &mut salsa::Outside<<Db as salsa::Identity>::Is>,
    db: &Db,
    bits: u64,
) -> salsa::Detached<MyInput, <Db as salsa::Identity>::Is>
where
    MyInput: salsa::plumbing::InDb<Db>,
{
    outside
        .session(db, |session| {
            let key = session
                .adopt_id::<MyInput>(salsa::Id::from_bits(bits))
                .unwrap();
            session.detach(key)
        })
        .unwrap()
}

use expect_test::expect;

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<MySingleton>
    + salsa::Has<MyInterned<'static>>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<unit_to_interned>
    + salsa::Has<input_to_tracked>
    + salsa::Has<input_pair_to_string>
{
}

common::logger_database!(
    jars(
        MyInput,
        MySingleton,
        MyInterned<'static>,
        MyTracked<'static>,
        unit_to_interned,
        input_to_tracked,
        input_pair_to_string,
    )
);

common::event_logger_database!(
    jars(
        MyInput,
        MySingleton,
        MyInterned<'static>,
        MyTracked<'static>,
        unit_to_interned,
        input_to_tracked,
        input_pair_to_string,
    )
);

impl Needs for LoggerDatabase {}

impl Needs for EventLoggerDatabase {}

/// These queries have no accumulated values. Keep their common wire-state
/// fixtures usable with either feature set, while checking the explicit summary
/// emitted when accumulator support is enabled.
fn assert_serialized(expected: expect_test::Expect, serialized: &str) {
    let mut state: serde_json::Value = serde_json::from_str(expected.data()).unwrap();
    for ingredient in state["ingredients"].as_object_mut().unwrap().values_mut() {
        for memo in ingredient.as_object_mut().unwrap().values_mut() {
            let Some(revisions) = memo
                .get_mut("revisions")
                .and_then(serde_json::Value::as_object_mut)
            else {
                continue;
            };
            if cfg!(feature = "accumulator") {
                revisions
                    .entry("accumulated_inputs")
                    .or_insert(serde_json::Value::Bool(false));
            } else if revisions.get("accumulated_inputs") == Some(&serde_json::Value::Bool(false)) {
                // A fixture blessed with accumulators also works without them.
                revisions.remove("accumulated_inputs");
            }
        }
    }
    if state != serde_json::from_str::<serde_json::Value>(serialized).unwrap() {
        // Preserve expect-test's diff and blessing support for actual changes.
        expected.assert_eq(serialized);
    }
}

#[salsa::input(persist)]
struct MyInput {
    #[returns(copy)]
    field: usize,
}

#[salsa::input(persist, singleton)]
struct MySingleton {
    #[returns(copy)]
    field: usize,
}

#[salsa::interned(persist)]
struct MyInterned<'db> {
    field: String,
}

#[salsa::tracked(persist)]
struct MyTracked<'db> {
    field: String,
}

/// What the queries give is the id of the struct, which the two databases that use them share: a handle is of the one storage.
#[salsa::tracked(returns(copy), persist)]
fn unit_to_interned<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Id, salsa::Stopped> {
    Ok({
        let made = MyInterned::new_in(query, "a".repeat(50)).key();
        query.detach(made)
    }
    .id())
}

#[salsa::tracked(returns(copy), persist)]
fn input_to_tracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Id, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = MyTracked::new_in(query, "a".repeat(field)).slotted().key();
        query.detach(made)
    }
    .id())
}

#[salsa::tracked(returns(clone), persist)]
fn input_pair_to_string<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input1: salsa::Branded<'db, 'b, MyInput>,
    input2: salsa::Branded<'db, 'b, MyInput>,
) -> Result<String, salsa::Stopped> {
    Ok("a".repeat(
        MyInput::field_in(query.slotted(input1), query)
            + MyInput::field_in(query.slotted(input2), query),
    ))
}

/// A new struct, as the database holds it.
macro_rules! make {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// A new singleton, as the database holds it.
macro_rules! make_single {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).unwrap().key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// What a query gives, asked of a database. The keys are structs of the database, which the session admits.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident $(, $key:expr)*) => {
        $outside.session($db, |session| {
            $query::in_session(session $(, same_id(session, $key))*).unwrap()
        })
        .unwrap()
    };
}

/// The text of an interned struct that a query gave the id of.
macro_rules! interned_field {
    ($outside:expr, $db:expr, $id:expr) => {{
        let id = $id;
        $outside
            .session($db, |session| {
                let slot = session.slotted(session.adopt_id::<MyInterned>(id).unwrap());
                MyInterned::field_in(slot, session).clone()
            })
            .unwrap()
    }};
}

#[test]
fn everything() {
    const TEST: &str = "everything";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = LoggerDatabase::open();

            let _input1 = make!(outside, &db, MyInput, 1);
            let _input2 = make!(outside, &db, MyInput, 2);

            let serialized = serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(
                &mut db,
                &mut outside,
            ))
            .unwrap();

            let expected = expect![[r#"
        {
          "format": 4,
          "runtime": {
            "revisions": [
              1,
              1,
              1
            ]
          },
          "pages": [
            2
          ],
          "ingredients": {
            "2": {
              "1": {
                "durabilities": [
                  0
                ],
                "revisions": [
                  1
                ],
                "fields": [
                  1
                ]
              },
              "2": {
                "durabilities": [
                  0
                ],
                "revisions": [
                  1
                ],
                "fields": [
                  2
                ]
              }
            }
          }
        }"#]];

            assert_serialized(expected, &serialized);

            let input1 = make!(outside, &db, MyInput, 1);
            let input2 = make!(outside, &db, MyInput, 2);
            let _singleton = make_single!(outside, &db, MySingleton, 1);

            let _out = ask!(outside, &db, unit_to_interned);
            let _out = ask!(outside, &db, input_to_tracked, input1);
            let _out = ask!(outside, &db, input_pair_to_string, input1, input2);

            let serialized = serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(
                &mut db,
                &mut outside,
            ))
            .unwrap();

            let expected = expect![[r#"
                {
                  "format": 4,
                  "runtime": {
                    "revisions": [
                      1,
                      1,
                      1
                    ]
                  },
                  "pages": [
                    2,
                    4,
                    9,
                    6,
                    7,
                    12
                  ],
                  "ingredients": {
                    "2": {
                      "1": {
                        "durabilities": [
                          0
                        ],
                        "revisions": [
                          1
                        ],
                        "fields": [
                          1
                        ]
                      },
                      "2": {
                        "durabilities": [
                          0
                        ],
                        "revisions": [
                          1
                        ],
                        "fields": [
                          2
                        ]
                      },
                      "3": {
                        "durabilities": [
                          0
                        ],
                        "revisions": [
                          1
                        ],
                        "fields": [
                          1
                        ]
                      },
                      "4": {
                        "durabilities": [
                          0
                        ],
                        "revisions": [
                          1
                        ],
                        "fields": [
                          2
                        ]
                      }
                    },
                    "4": {
                      "129": {
                        "durabilities": [
                          0
                        ],
                        "revisions": [
                          1
                        ],
                        "fields": [
                          1
                        ]
                      }
                    },
                    "6": {
                      "385": {
                        "durability": 3,
                        "last_interned_at": 1,
                        "fields": [
                          "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                        ]
                      }
                    },
                    "7": {
                      "513": {
                        "identity": {
                          "ingredient_index": 7,
                          "hash": 6073466998405137972,
                          "disambiguator": 0
                        },
                        "durability": 0,
                        "updated_at": 1,
                        "revisions": [],
                        "fields": [
                          "a"
                        ],
                        "dormant": false
                      }
                    },
                    "9": {
                      "257": {
                        "durability": 3,
                        "last_interned_at": 18446744073709551615,
                        "fields": null
                      }
                    },
                    "12": {
                      "641": {
                        "durability": 3,
                        "last_interned_at": 18446744073709551615,
                        "fields": [
                          3,
                          4
                        ]
                      }
                    },
                    "8": {
                      "universe": [],
                      "sets": [],
                      "9:257": {
                        "value": [
                          205,
                          1,
                          129
                        ],
                        "verified_at": 0,
                        "revisions": {
                          "changed_at": 1,
                          "durability": 3,
                          "origin": {
                            "SharedDerived": [
                              [],
                              []
                            ]
                          },
                          "verified_final": true,
                          "extra": null,
                          "accumulated_inputs": false
                        }
                      }
                    },
                    "10": {
                      "universe": [],
                      "sets": [],
                      "2:3": {
                        "value": [
                          205,
                          2,
                          1
                        ],
                        "verified_at": 0,
                        "revisions": {
                          "changed_at": 1,
                          "durability": 0,
                          "origin": {
                            "SharedDerived": [
                              [],
                              [
                                [
                                  3,
                                  3
                                ]
                              ]
                            ]
                          },
                          "verified_final": true,
                          "extra": {
                            "ownership": null,
                            "tracked_struct_ids": [
                              [
                                {
                                  "ingredient_index": 7,
                                  "hash": 6073466998405137972,
                                  "disambiguator": 0
                                },
                                513
                              ]
                            ],
                            "cycle_heads": []
                          },
                          "accumulated_inputs": false
                        }
                      }
                    },
                    "11": {
                      "universe": [],
                      "sets": [],
                      "12:641": {
                        "value": [
                          163,
                          97,
                          97,
                          97
                        ],
                        "verified_at": 0,
                        "revisions": {
                          "changed_at": 1,
                          "durability": 0,
                          "origin": {
                            "SharedDerived": [
                              [],
                              [
                                [
                                  3,
                                  3
                                ],
                                [
                                  4,
                                  3
                                ]
                              ]
                            ]
                          },
                          "verified_final": true,
                          "extra": null,
                          "accumulated_inputs": false
                        }
                      }
                    },
                    "1": {}
                  }
                }"#]];

            assert_serialized(expected, &serialized);

            (serialized, input1.id().as_bits(), input2.id().as_bits())
        },
        |(serialized, input1, input2)| {
            let (mut db, mut outside) = EventLoggerDatabase::open();
            salsa::PersistenceExt::deserialize(
                &mut db,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&serialized),
            )
            .unwrap();

            assert_eq!(
                outside
                    .session(&db, |session| MySingleton::field_in(
                        MySingleton::get_in(session).unwrap(),
                        session
                    ))
                    .unwrap(),
                1
            );

            let (input1, input2) = (
                reseat(&mut outside, &db, input1),
                reseat(&mut outside, &db, input2),
            );
            let _out = ask!(outside, &db, unit_to_interned);
            let _out = ask!(outside, &db, input_to_tracked, input1);
            let _out = ask!(outside, &db, input_pair_to_string, input1, input2);

            // The structs are not recreated, and the queries are not re-executed.
            db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillCheckCancellation",
        ]"#]]);
        },
    );
}

#[test]
fn partial_query() {
    const TEST: &str = "partial_query";
    trait LocalNeeds: Needs + salsa::Has<query> + salsa::Has<inner_query> {}

    common::event_logger_database!(
        jars(
            MyInput,
            MySingleton,
            MyInterned<'static>,
            MyTracked<'static>,
            unit_to_interned,
            input_to_tracked,
            input_pair_to_string,
            query,
            inner_query,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy), persist)]
    fn query<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<usize, salsa::Stopped> {
        Ok(*inner_query::in_query(query, input)? + 1)
    }

    #[salsa::tracked(returns(copy))]
    fn inner_query<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<usize, salsa::Stopped> {
        Ok(MyInput::field_in(query.slotted(input), query))
    }

    process::across_restart(
        TEST,
        || {
            // Note that the inner query is not persisted, but we should still preserve the dependency on `input.field`.

            let (mut db, mut outside) = EventLoggerDatabase::open();

            let input = make!(outside, &db, MyInput, 0);

            let result = ask!(outside, &db, query, input);
            assert_eq!(result, 1);

            let serialized = serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(
                &mut db,
                &mut outside,
            ))
            .unwrap();
            let expected = expect![[r#"
                {
                  "format": 4,
                  "runtime": {
                    "revisions": [
                      1,
                      1,
                      1
                    ]
                  },
                  "pages": [
                    2
                  ],
                  "ingredients": {
                    "2": {
                      "1": {
                        "durabilities": [
                          0
                        ],
                        "revisions": [
                          1
                        ],
                        "fields": [
                          0
                        ]
                      }
                    },
                    "13": {
                      "universe": [
                        [
                          1,
                          3
                        ]
                      ],
                      "sets": [
                        [
                          [
                            0,
                            1
                          ]
                        ]
                      ],
                      "2:1": {
                        "value": [
                          1
                        ],
                        "verified_at": 0,
                        "revisions": {
                          "changed_at": 1,
                          "durability": 0,
                          "origin": {
                            "SharedDerived": [
                              [
                                0
                              ],
                              []
                            ]
                          },
                          "verified_final": true,
                          "extra": null,
                          "accumulated_inputs": false
                        }
                      }
                    },
                    "1": {}
                  }
                }"#]];
            assert_serialized(expected, &serialized);

            serialized
        },
        |serialized| {
            let (mut db, mut outside) = EventLoggerDatabase::open();
            salsa::PersistenceExt::deserialize(
                &mut db,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&serialized),
            )
            .unwrap();

            let listed = MyInput::ingredient(&db)
                .entries()
                .next()
                .unwrap()
                .as_struct();
            let input = reseat(
                &mut outside,
                &db,
                salsa::plumbing::AsId::as_id(&listed).as_bits(),
            );

            let result = ask!(outside, &db, query, input);
            assert_eq!(result, 1);

            // The query was not re-executed.
            db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
        ]"#]]);

            MyInput::set_field(&mut outside, input, &mut db)
                .unwrap()
                .to(1);

            let result = ask!(outside, &db, query, input);
            assert_eq!(result, 2);

            // The query was re-executed afer the input was updated.
            db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: query(Id(0)) }",
            "WillCheckCancellation",
            "WillExecute { database_key: inner_query(Id(0)) }",
        ]"#]]);
        },
    );
}

#[test]
fn partial_query_interned() {
    const TEST: &str = "partial_query_interned";
    trait LocalNeeds: Needs + salsa::Has<intern> + salsa::Has<do_intern> {}

    common::event_logger_database!(
        jars(
            MyInput,
            MySingleton,
            MyInterned<'static>,
            MyTracked<'static>,
            unit_to_interned,
            input_to_tracked,
            input_pair_to_string,
            intern,
            do_intern,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    use salsa::plumbing::ZalsaDatabase;

    #[salsa::tracked(returns(copy), persist)]
    fn intern<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, MyInput>,
        value: usize,
    ) -> Result<salsa::Id, salsa::Stopped> {
        Ok(*do_intern::in_query(query, input, value)?)
    }

    #[salsa::tracked(returns(copy))]
    fn do_intern<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, MyInput>,
        value: usize,
    ) -> Result<salsa::Id, salsa::Stopped> {
        let _i = MyInput::field_in(query.slotted(input), query); // Only low durability interned values are garbage collected.
        Ok({
            let made = MyInterned::new_in(query, value.to_string()).key();
            query.detach(made)
        }
        .id())
    }

    macro_rules! ask_intern {
        ($outside:expr, $db:expr, $input:expr, $value:expr) => {{
            let input = $input;
            $outside
                .session($db, |session| {
                    intern::in_session(session, same_id(session, input), $value).unwrap()
                })
                .unwrap()
        }};
    }

    process::across_restart(
        TEST,
        || {
            // Note that the inner query is not persisted, but we should still preserve the dependency on `MyInterned`.

            let (mut db, mut outside) = EventLoggerDatabase::open();
            let input = outside
                .session(&db, |session| {
                    let made = MyInput::builder(0)
                        .durability(Durability::LOW)
                        .new_in(session)
                        .key();
                    session.detach(made)
                })
                .unwrap();

            // Intern `i0`.
            let i0 = ask_intern!(outside, &db, input, 0);
            assert_eq!(interned_field!(outside, &db, i0), "0");

            let serialized = serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(
                &mut db,
                &mut outside,
            ))
            .unwrap();
            let expected = expect![[r#"
                {
                  "format": 4,
                  "runtime": {
                    "revisions": [
                      1,
                      1,
                      1
                    ]
                  },
                  "pages": [
                    2,
                    14,
                    16,
                    6
                  ],
                  "ingredients": {
                    "2": {
                      "1": {
                        "durabilities": [
                          0
                        ],
                        "revisions": [
                          1
                        ],
                        "fields": [
                          0
                        ]
                      }
                    },
                    "6": {
                      "385": {
                        "durability": 0,
                        "last_interned_at": 1,
                        "fields": [
                          "0"
                        ]
                      }
                    },
                    "14": {
                      "129": {
                        "durability": 3,
                        "last_interned_at": 18446744073709551615,
                        "fields": [
                          1,
                          0
                        ]
                      }
                    },
                    "13": {
                      "universe": [
                        [
                          1,
                          3
                        ],
                        [
                          385,
                          6
                        ]
                      ],
                      "sets": [
                        [
                          [
                            0,
                            2
                          ]
                        ]
                      ],
                      "14:129": {
                        "value": [
                          205,
                          1,
                          129
                        ],
                        "verified_at": 0,
                        "revisions": {
                          "changed_at": 1,
                          "durability": 0,
                          "origin": {
                            "SharedDerived": [
                              [
                                0
                              ],
                              []
                            ]
                          },
                          "verified_final": true,
                          "extra": null,
                          "accumulated_inputs": false
                        }
                      }
                    },
                    "1": {}
                  }
                }"#]];
            assert_serialized(expected, &serialized);

            serialized
        },
        |serialized| {
            let (mut db, mut outside) = EventLoggerDatabase::open();
            salsa::PersistenceExt::deserialize(
                &mut db,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&serialized),
            )
            .unwrap();

            let listed = MyInput::ingredient(&db)
                .entries()
                .next()
                .unwrap()
                .as_struct();
            let input = reseat(
                &mut outside,
                &db,
                salsa::plumbing::AsId::as_id(&listed).as_bits(),
            );

            // Directly re-intern the restored value to exercise the rebuilt key map.
            let restored_i0_id = salsa::plumbing::interned::IngredientImpl::entries(
                MyInterned::ingredient_bound(db.zalsa()),
            )
            .next()
            .unwrap()
            .key()
            .key_index();
            assert_eq!(
                outside
                    .session(&db, |session| MyInterned::new_in(session, "0".to_string())
                        .key()
                        .id())
                    .unwrap(),
                restored_i0_id
            );

            // Re-intern `i0`.
            let i0 = ask_intern!(outside, &db, input, 0);
            let i0_id = i0;
            assert_eq!(interned_field!(outside, &db, i0), "0");

            // The query was not re-executed.
            db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
        ]"#]]);

            // Get the garbage collector to consider `i0` stale.
            for x in 1.. {
                db.synthetic_write(&mut outside, salsa::Changeable::LOW);

                let ix = ask_intern!(outside, &db, input, x);
                let ix_id = ix;

                // We reused the slot of `i0`.
                if ix_id.index() == i0_id.index() {
                    break;
                }
            }

            // Re-intern `i0` after is has been garbage collected.
            let i0 = ask_intern!(outside, &db, input, 0);

            // The query was re-executed due to garbage collection, even though no inputs have changed
            // and the inner query was not persisted.
            assert_eq!(interned_field!(outside, &db, i0), "0");
            assert_ne!(i0_id.index(), i0.index());
        },
    );
}

#[test]
#[should_panic(expected = "must be persistable")]
fn invalid_specified_dependency() {
    trait LocalNeeds: Needs + salsa::Has<specify> + salsa::Has<specified_query> {}

    common::logger_database!(
        jars(
            MyInput,
            MySingleton,
            MyInterned<'static>,
            MyTracked<'static>,
            unit_to_interned,
            input_to_tracked,
            input_pair_to_string,
            specify,
            specified_query,
        )
    );
    impl Needs for LoggerDatabase {}
    impl LocalNeeds for LoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn specify<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
    ) -> Result<(), salsa::Stopped> {
        let tracked = MyTracked::new_in(query, "a".to_string());
        specified_query::specify_in(query, tracked, 2222);
        Ok(())
    }

    #[salsa::tracked(returns(copy), specify, persist)]
    fn specified_query<'db, 'b>(
        _query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        _tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(0)
    }

    let (mut db, mut outside) = LoggerDatabase::open();

    ask!(outside, &db, specify);

    let _serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
            .unwrap();
}

#[test]
fn serialize_nothing() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
            .unwrap();

    // Empty ingredients should not be serialized.
    let expected = expect![[r#"
        {
          "format": 4,
          "runtime": {
            "revisions": [
              1,
              1,
              1
            ]
          },
          "pages": [],
          "ingredients": {}
        }"#]];

    assert_serialized(expected, &serialized);
}
