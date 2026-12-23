#![cfg(feature = "persistence")]

mod common;

use common::LogDatabase;
use salsa::{Database, Durability, Setter};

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

#[salsa::tracked(returns(copy), persist)]
fn unit_to_interned(db: &impl Needs) -> salsa::Detached<MyInterned<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ MyInterned::new(db, "a".repeat(50)) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), persist)]
fn input_to_tracked(db: &impl Needs, input: MyInput) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ MyTracked::new(db, "a".repeat(input.field(db))) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(clone), persist)]
fn input_pair_to_string(db: &impl Needs, input1: MyInput, input2: MyInput) -> String {
    "a".repeat(input1.field(db) + input2.field(db))
}

#[test]
fn everything() {
    let mut db = LoggerDatabase::default();

    let _input1 = MyInput::new(&db, 1);
    let _input2 = MyInput::new(&db, 2);

    let serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();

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

    let input1 = MyInput::new(&db, 1);
    let input2 = MyInput::new(&db, 2);
    let _singleton = MySingleton::new(&db, 1);

    let _out = unit_to_interned(&db);
    let _out = input_to_tracked(&db, input1);
    let _out = input_pair_to_string(&db, input1, input2);

    let serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();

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

    drop(db);
    let mut db = EventLoggerDatabase::default();
    salsa::PersistenceExt::deserialize(
        &mut db,
        &mut serde_json::Deserializer::from_str(&serialized),
    )
    .unwrap();

    assert_eq!(MySingleton::get(&db).field(&db), 1);

    let _out = unit_to_interned(&db);
    let _out = input_to_tracked(&db, input1);
    let _out = input_pair_to_string(&db, input1, input2);

    // The structs are not recreated, and the queries are not re-executed.
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillCheckCancellation",
        ]"#]]);
}

#[test]
fn partial_query() {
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
    fn query(db: &impl LocalNeeds, input: MyInput) -> usize {
        inner_query(db, input) + 1
    }

    // Note that the inner query is not persisted, but we should still preserve the dependency on `input.field`.
    #[salsa::tracked(returns(copy))]
    fn inner_query(db: &impl LocalNeeds, input: MyInput) -> usize {
        input.field(db)
    }

    let mut db = EventLoggerDatabase::default();

    let input = MyInput::new(&db, 0);

    let result = query(&db, input);
    assert_eq!(result, 1);

    let serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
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

    drop(db);
    let mut db = EventLoggerDatabase::default();
    salsa::PersistenceExt::deserialize(
        &mut db,
        &mut serde_json::Deserializer::from_str(&serialized),
    )
    .unwrap();

    let input = MyInput::ingredient(&db)
        .entries()
        .next()
        .unwrap()
        .as_struct();

    let result = query(&db, input);
    assert_eq!(result, 1);

    // The query was not re-executed.
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
        ]"#]]);

    input.set_field(&mut db).to(1);

    let result = query(&db, input);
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
}

#[test]
fn partial_query_interned() {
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

    use salsa::plumbing::{AsId, ZalsaDatabase};

    #[salsa::tracked(returns(copy), persist)]
    fn intern(
        db: &impl LocalNeeds,
        input: MyInput,
        value: usize,
    ) -> salsa::Detached<MyInterned<'static>, _> {
        salsa::with_query(db, |query| do_intern(db, input, value)).unwrap()
    }

    // Note that the inner query is not persisted, but we should still preserve the dependency on `MyInterned`.
    #[salsa::tracked(returns(copy))]
    fn do_intern(
        db: &impl LocalNeeds,
        input: MyInput,
        value: usize,
    ) -> salsa::Detached<MyInterned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({
                        let _i = input.field(db); // Only low durability interned values are garbage collected.
                        MyInterned::new(db, value.to_string())
                    })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();
    let input = MyInput::builder(0).durability(Durability::LOW).new(&db);

    // Intern `i0`.
    let i0 = intern(&db, input, 0);
    assert_eq!(i0.to_db(&db).field(&db), "0");

    let serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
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

    drop(db);
    let mut db = EventLoggerDatabase::default();
    salsa::PersistenceExt::deserialize(
        &mut db,
        &mut serde_json::Deserializer::from_str(&serialized),
    )
    .unwrap();

    let input = MyInput::ingredient(&db)
        .entries()
        .next()
        .unwrap()
        .as_struct();

    // Directly re-intern the restored value to exercise the rebuilt key map.
    let restored_i0_id = salsa::plumbing::interned::IngredientImpl::entries(
        MyInterned::ingredient_bound(db.zalsa()),
    )
    .next()
    .unwrap()
    .key()
    .key_index();
    assert_eq!(
        MyInterned::new(&db, "0".to_string()).as_id(),
        restored_i0_id
    );

    // Re-intern `i0`.
    let i0 = intern(&db, input, 0);
    let i0_id = i0.id();
    assert_eq!(i0.to_db(&db).field(&db), "0");

    // The query was not re-executed.
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
        ]"#]]);

    // Get the garbage collector to consider `i0` stale.
    for x in 1.. {
        db.synthetic_write(Durability::LOW);

        let ix = intern(&db, input, x);
        let ix_id = ix.id();

        // We reused the slot of `i0`.
        if ix_id.index() == i0_id.index() {
            break;
        }
    }

    // Re-intern `i0` after is has been garbage collected.
    let i0 = intern(&db, input, 0);

    // The query was re-executed due to garbage collection, even though no inputs have changed
    // and the inner query was not persisted.
    assert_eq!(i0.to_db(&db).field(&db), "0");
    assert_ne!(i0_id.index(), i0.id().index());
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
    fn specify(db: &impl LocalNeeds) {
        let tracked = MyTracked::new(db, "a".to_string());
        specified_query::specify(db, tracked, 2222);
    }

    #[salsa::tracked(returns(copy), specify, persist)]
    fn specified_query<'db>(_db: &'db impl LocalNeeds, _tracked: MyTracked<'db>) -> u32 {
        0
    }

    let mut db = LoggerDatabase::default();

    specify(&db);

    let _serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
}

#[test]
fn serialize_nothing() {
    let mut db = LoggerDatabase::default();

    let serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();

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
