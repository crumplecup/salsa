#![cfg(all(feature = "persistence", feature = "inventory"))]

use salsa::{Database, DependencyRestoreError as Invalid, RestoreError, RestoreErrorKind, Storage};
use serde::ser::{SerializeMap, SerializeTuple};
use serde_json::{Value, json};
use std::error::Error;
use std::io::{self, Read};

#[salsa::input(persist, singleton)]
struct Setting {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked]
fn intermediate(db: &dyn Database) -> u32 {
    Setting::get(db).value(db)
}

#[salsa::tracked(persist, returns(copy))]
fn read(db: &dyn Database) -> u32 {
    intermediate(db) + 1
}

#[salsa::db]
#[derive(Default, Clone)]
struct Db {
    storage: Storage<Self>,
}

#[salsa::db]
impl Database for Db {}

// Keep wire order and allow duplicate fields; serde_json::Value sorts object keys.
#[derive(Clone)]
struct Ingredient(Vec<(String, Value)>);

impl serde::Serialize for Ingredient {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}

impl Ingredient {
    fn field(&mut self, name: &str) -> &mut Value {
        &mut self.0.iter_mut().find(|(key, _)| key == name).unwrap().1
    }

    fn origin(&mut self) -> &mut Value {
        &mut self
            .0
            .iter_mut()
            .find(|(key, _)| key.contains(':'))
            .unwrap()
            .1["revisions"]["origin"]
    }
}

struct Snapshot {
    header: Value,
    segments: Vec<(u32, Ingredient)>,
    query: u32,
}

impl serde::Serialize for Snapshot {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct Ingredients<'a>(&'a [(u32, Ingredient)]);
        impl serde::Serialize for Ingredients<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(Some(self.0.len()))?;
                for (index, ingredient) in self.0 {
                    map.serialize_entry(index, ingredient)?;
                }
                map.end()
            }
        }
        let mut tuple = serializer.serialize_tuple(3)?;
        tuple.serialize_element(&self.header["format"])?;
        tuple.serialize_element(&self.header["runtime"])?;
        tuple.serialize_element(&Ingredients(&self.segments))?;
        tuple.end()
    }
}

impl Snapshot {
    fn new() -> Self {
        let mut db = Db::default();
        Setting::new(&db, 41);
        assert_eq!(read(&db), 42);
        let mut header = Value::Null;
        let mut segments = Vec::new();
        let mut query = None;
        <dyn Database>::save_segments::<serde_json::Error>(
            &mut db,
            |value| {
                header = serde_json::to_value(value)?;
                Ok(())
            },
            |segment, value| {
                let Value::Object(mut fields) = serde_json::to_value(value)? else {
                    unreachable!()
                };
                let mut ordered = Vec::new();
                for name in ["universe", "sets"] {
                    if let Some(value) = fields.remove(name) {
                        ordered.push((name.to_owned(), value));
                    }
                }
                ordered.extend(fields);
                if segment.name == "read" {
                    query = Some(segment.index);
                }
                segments.push((segment.index, Ingredient(ordered)));
                Ok(())
            },
        )
        .unwrap();
        Self {
            header,
            segments,
            query: query.unwrap(),
        }
    }

    fn query(&mut self) -> &mut Ingredient {
        &mut self
            .segments
            .iter_mut()
            .find(|(index, _)| *index == self.query)
            .unwrap()
            .1
    }

    #[track_caller]
    fn restore(&self, db: &mut Db) -> Result<(), RestoreError> {
        let text = serde_json::to_string(self).unwrap();
        <dyn Database>::try_deserialize(db, &mut serde_json::Deserializer::from_str(&text))
    }
}

#[test]
fn malformed_ranges_fail_during_restore_and_keep_typed_details() {
    for (start, length) in [(0, 2), (2, 0), (u32::MAX, 1)] {
        let mut snapshot = Snapshot::new();
        assert_eq!(
            snapshot.query().field("universe").as_array().unwrap().len(),
            1
        );
        *snapshot.query().field("sets") = json!([[[start, length]]]);
        let mut db = Db::default();
        let line = line!() + 1;
        let error = snapshot.restore(&mut db).unwrap_err();
        let expected = Invalid::InvalidRange {
            set: 0,
            run: 0,
            start,
            length,
            universe: 1,
        };
        assert_eq!(error.kind(), RestoreErrorKind::Dependency(expected));
        assert_eq!(
            error.source().unwrap().downcast_ref::<Invalid>(),
            Some(&expected)
        );
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        assert!(format!("{:?}", eyre::Report::new(error)).contains("dependency set 0, run 0"));
        // Returning an error must not leave the ingredient removed from its database.
        assert!(
            <dyn Database>::ingredient_layout(&mut db)
                .iter()
                .any(|(index, _, _)| *index == snapshot.query)
        );
        assert_eq!(read(&db), 42);
    }
}

#[test]
fn overlapping_and_unordered_runs_are_rejected() {
    for runs in [json!([[0, 1], [0, 1]]), json!([[1, 0], [0, 1]])] {
        let mut snapshot = Snapshot::new();
        *snapshot.query().field("sets") = json!([runs]);
        assert_eq!(
            snapshot.restore(&mut Db::default()).unwrap_err().kind(),
            RestoreErrorKind::Dependency(Invalid::UnorderedRuns { set: 0, run: 1 })
        );
    }
}

#[test]
fn local_references_cannot_escape_into_another_restored_table() {
    for origin in ["SharedDerived", "SharedDerivedUntracked"] {
        for set in [1, u32::MAX] {
            let mut snapshot = Snapshot::new();
            *snapshot.query().origin() = json!({origin: [[set], []]});
            assert_eq!(
                snapshot.restore(&mut Db::default()).unwrap_err().kind(),
                RestoreErrorKind::Dependency(Invalid::InvalidReference { set, count: 1 })
            );
        }
    }
}

#[test]
fn ingredient_scope_does_not_leak_after_success_or_error() {
    // Reuse one thread after a successful restore, then omit this table entirely.
    Snapshot::new().restore(&mut Db::default()).unwrap();
    let mut snapshot = Snapshot::new();
    snapshot.query().0.retain(|(name, _)| name != "sets");
    for _ in 0..2 {
        assert_eq!(
            snapshot.restore(&mut Db::default()).unwrap_err().kind(),
            RestoreErrorKind::Dependency(Invalid::MissingSets)
        );
    }
}

#[test]
fn duplicate_and_late_tables_are_rejected() {
    for field in ["universe", "sets"] {
        let mut snapshot = Snapshot::new();
        let duplicate = snapshot.query().field(field).clone();
        snapshot.query().0.push((field.to_owned(), duplicate));
        assert_eq!(
            snapshot.restore(&mut Db::default()).unwrap_err().kind(),
            RestoreErrorKind::Dependency(Invalid::InvalidFieldOrder { field })
        );
    }
}

#[test]
fn raw_set_edges_cannot_bypass_reference_validation() {
    for ingredient in [0x7fff_fffe_u32, 0xffff_fffe] {
        let mut snapshot = Snapshot::new();
        *snapshot.query().origin() = json!({"Derived": [[1, ingredient]]});
        assert_eq!(
            snapshot.restore(&mut Db::default()).unwrap_err().kind(),
            RestoreErrorKind::Dependency(Invalid::EncodedSetEdge)
        );
    }
}

#[test]
fn segmented_restore_has_the_same_validation_and_call_site() {
    let mut snapshot = Snapshot::new();
    *snapshot.query().field("sets") = json!([[[0, 2]]]);
    let header = serde_json::from_value(snapshot.header.clone()).unwrap();
    let mut db = Db::default();
    for (index, ingredient) in &snapshot.segments {
        let bytes = serde_json::to_vec(ingredient).unwrap();
        let line = line!() + 1;
        let result = <dyn Database>::try_restore_segment(
            &mut db,
            &header,
            *index,
            &mut serde_json::Deserializer::from_slice(&bytes),
        );
        if *index == snapshot.query {
            let error = result.unwrap_err();
            assert!(matches!(
                error.kind(),
                RestoreErrorKind::Dependency(Invalid::InvalidRange { .. })
            ));
            assert_eq!(error.location().line(), line);
            return;
        }
        result.unwrap();
    }
    panic!("query segment was not tested");
}

#[derive(Debug)]
struct ForeignCause;
impl std::fmt::Display for ForeignCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("foreign read failed")
    }
}
impl Error for ForeignCause {}
#[derive(Debug)]
struct ForeignFailure;
impl std::fmt::Display for ForeignFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("foreign I/O operation failed")
    }
}
impl Error for ForeignFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&ForeignCause)
    }
}
struct BrokenReader;
impl Read for BrokenReader {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            ForeignFailure,
        ))
    }
}

#[test]
fn foreign_deserializer_sources_survive_tracked_helpers_and_reporting() {
    #[track_caller]
    fn inner(db: &mut Db) -> Result<(), RestoreError> {
        <dyn Database>::try_deserialize(db, &mut rmp_serde::Deserializer::new(BrokenReader))
    }
    #[track_caller]
    fn outer(db: &mut Db) -> Result<(), RestoreError> {
        inner(db)
    }
    let line = line!() + 1;
    let error = outer(&mut Db::default()).unwrap_err();
    assert_eq!(error.kind(), RestoreErrorKind::Deserialize);
    assert_eq!(error.location().file(), file!());
    assert_eq!(error.location().line(), line);
    assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
    let report = eyre::Report::new(error);
    let io = report
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .unwrap();
    assert!(io.get_ref().unwrap().is::<ForeignFailure>());
    assert!(report.chain().any(|cause| cause.is::<ForeignCause>()));
}
