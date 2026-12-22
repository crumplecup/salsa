#![cfg(feature = "persistence")]

// Diagnostic snapshots match the current stable compiler, not the MSRV.
#[rustversion::all(stable, since(1.100))]
#[test]
fn compile_fail() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile-fail/*.rs");
}

// The cases that name an accumulator exist only with the `accumulator` feature.
#[cfg(feature = "accumulator")]
#[rustversion::all(stable, since(1.100))]
#[test]
fn compile_fail_accumulator() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile-fail-accumulator/*.rs");
}
