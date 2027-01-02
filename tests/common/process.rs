//! A storage is one for each process, so a test that needs more than one runs each in a process of its own: this binary again, for the
//! same test, told by the environment which part it is to do. What one process gives another is carried in a file.
//!
//! - [`cases`] runs a scenario once for each case, each on a storage of its own, and gives the parent what each returned: for a test that
//!   compares runs, or that runs the same check over several ways.
//! - [`across_restarts`] runs a chain of stages, the first in this process and each later one in a new process, as a state that is saved
//!   and restored is: the stage before carries to the next what it is to find.
//!
//! Everything the test asserts is asserted in the process the test runner started, from what the others returned.

#![allow(dead_code)]

use std::path::PathBuf;
use std::process::Command;

use serde::Serialize;
use serde::de::DeserializeOwned;

use tracing_subscriber::layer::SubscriberExt as _;

const PART: &str = "SALSA_TEST_PART";
const CASE: &str = "SALSA_TEST_CASE";

/// The stage that this process is to do, when it is a later one of a chain.
pub fn part() -> Option<usize> {
    std::env::var(PART)
        .ok()
        .map(|part| part.parse().expect("a stage number"))
}

fn case() -> Option<String> {
    std::env::var(CASE).ok()
}

/// The name that a test binary is told to run a test by: the path of its module, below the crate's, and its own name.
pub fn exact(module_path: &str, name: &str) -> String {
    match module_path.split_once("::") {
        Some((_, below)) => format!("{below}::{name}"),
        None => name.to_string(),
    }
}

/// A file for what the test carries from one process to another.
pub fn scratch(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

fn run_again(test: &str, case: Option<&str>, part: Option<usize>) {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    // The test that is run again is the one the parent was asked for, ignored or not.
    command.args(["--exact", test, "--test-threads=1", "--include-ignored"]);
    command.env_remove(PART).env_remove(CASE);
    if let Some(case) = case {
        command.env(CASE, case);
    }
    if let Some(part) = part {
        command.env(PART, part.to_string());
    }
    let status = command.status().expect("the test binary runs");
    assert!(
        status.success(),
        "`{test}` failed (case {case:?}, stage {part:?})"
    );
}

fn file(test: &str, case: Option<&str>, name: &str) -> PathBuf {
    let case = case.map(|case| format!(".{case}")).unwrap_or_default();
    scratch(&format!("{test}{case}.{name}.json"))
}

fn write<C: Serialize>(path: &PathBuf, what: &C) {
    std::fs::write(path, serde_json::to_vec(what).expect("what is carried")).unwrap();
}

fn read<C: DeserializeOwned>(path: &PathBuf) -> C {
    let bytes = std::fs::read(path).expect("what another process carried");
    serde_json::from_slice(&bytes).expect("what is carried")
}

/// Runs `run` for each of `cases`, each in a process of its own and so on a storage of its own, and gives what each returned. Only the
/// process the test runner started returns from here: the others end when their case has.
pub fn cases<R: Serialize + DeserializeOwned>(
    test: &str,
    cases: &[String],
    run: impl Fn(&str) -> R,
) -> Vec<R> {
    if let Some(name) = case() {
        let made = run(&name);
        if part().is_none() {
            write(&file(test, Some(&name), "result"), &made);
        }
        std::process::exit(0);
    }
    cases
        .iter()
        .map(|name| {
            run_again(test, Some(name), None);
            read(&file(test, Some(name), "result"))
        })
        .collect()
}

/// Runs `run` for each of `cases` as [`cases`] does, but the processes run at once, as many as there are cores: for many cases that do not
/// share what they use (a file, a counter they time) and whose order does not matter.
pub fn cases_at_once<R: Serialize + DeserializeOwned>(
    test: &str,
    cases: &[String],
    run: impl Fn(&str) -> R,
) -> Vec<R> {
    if let Some(name) = case() {
        let made = run(&name);
        if part().is_none() {
            write(&file(test, Some(&name), "result"), &made);
        }
        std::process::exit(0);
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(cases.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(name) =
                    cases.get(next.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
                {
                    run_again(test, Some(name), None);
                }
            });
        }
    });
    cases
        .iter()
        .map(|name| read(&file(test, Some(name), "result")))
        .collect()
}

/// Runs `run` for each of `params`, each in a process of its own and all at once, and gives what each returned, in order.
pub fn each_at_once<P, R: Serialize + DeserializeOwned>(
    test: &str,
    params: &[P],
    run: impl Fn(&P) -> R,
) -> Vec<R> {
    let names: Vec<String> = (0..params.len()).map(|n| format!("case{n}")).collect();
    cases_at_once(test, &names, |name| {
        let n: usize = name["case".len()..].parse().expect("a case number");
        run(&params[n])
    })
}

/// Runs `run` for each of `params`, each in a process of its own, and gives what each returned, in order.
pub fn each<P, R: Serialize + DeserializeOwned>(
    test: &str,
    params: &[P],
    run: impl Fn(&P) -> R,
) -> Vec<R> {
    let names: Vec<String> = (0..params.len()).map(|n| format!("case{n}")).collect();
    cases(test, &names, |name| {
        let n: usize = name["case".len()..].parse().expect("a case number");
        run(&params[n])
    })
}

/// A chain of `stages` processes: `stage(n, carried)` runs in the n-th, given what the one before carried (nothing for the first), and
/// gives what the one after is to be told. The first runs in this process, and each later one in a new process, so each has a storage of
/// its own and shares nothing but what is carried. What the last gave comes back to the first.
pub fn across_restarts<C: Serialize + DeserializeOwned>(
    test: &str,
    stages: usize,
    stage: impl Fn(usize, Option<C>) -> C,
) -> C {
    let case = case();
    let carried = |n: usize| file(test, case.as_deref(), &n.to_string());
    let index = part().unwrap_or(0);
    let before = (index > 0).then(|| read(&carried(index - 1)));
    let _trace = trace_from_env();
    let made = stage(index, before);
    write(&carried(index), &made);
    if index == 0 {
        for later in 1..stages {
            run_again(test, case.as_deref(), Some(later));
        }
        return read(&carried(stages - 1));
    }
    // A later stage has done its part: what the test asserts is asserted by the first process, from what the last carried.
    std::process::exit(0);
}

#[derive(Serialize, serde::Deserialize)]
enum Carried<C, D> {
    Saved(C),
    Restored(D),
}

/// The two-stage chain: `save` in this process, and `restore` in a new one, which is given what `save` returned. What `restore` returned
/// comes back here.
pub fn across_restart<C, D>(test: &str, save: impl FnOnce() -> C, restore: impl FnOnce(C) -> D) -> D
where
    C: Serialize + DeserializeOwned,
    D: Serialize + DeserializeOwned,
{
    let (save, restore) = (
        std::cell::Cell::new(Some(save)),
        std::cell::Cell::new(Some(restore)),
    );
    let last = across_restarts::<Carried<C, D>>(test, 2, |_, carried| match carried {
        None => Carried::Saved((save.take().expect("saves once"))()),
        Some(Carried::Saved(saved)) => {
            Carried::Restored((restore.take().expect("restores once"))(saved))
        }
        Some(Carried::Restored(_)) => unreachable!("two stages"),
    });
    match last {
        Carried::Restored(restored) => restored,
        Carried::Saved(_) => unreachable!("the last stage restores"),
    }
}

// Salsa's diagnostic events, written to stderr for the targets that `SALSA_TEST_TRACE` names (a comma-separated list of target
// prefixes, such as `salsa::stale,salsa::discard`). A test that does not ask is not changed by it; one that does shows why a query ran
// again (`salsa::stale` names the edge that changed) or what was deleted (`salsa::discard`), which is what to look at before adding a
// print to the library. Each stage of a test that restarts installs it for the stage it runs.

const TRACE: &str = "SALSA_TEST_TRACE";

struct TracePrinter(Vec<String>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for TracePrinter {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let target = event.metadata().target();
        if !self.0.iter().any(|prefix| target.starts_with(prefix)) {
            return;
        }
        struct Line(String);
        impl tracing::field::Visit for Line {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0 += &format!(" {}={value:?}", field.name());
            }
        }
        let mut line = Line(target.to_owned());
        event.record(&mut line);
        eprintln!("[trace] {}", line.0);
    }
}

/// The subscriber for the targets that `SALSA_TEST_TRACE` names, set for this thread for as long as the guard is held; nothing if it
/// names none.
pub fn trace_from_env() -> Option<tracing::subscriber::DefaultGuard> {
    let targets = std::env::var(TRACE).ok()?;
    let targets: Vec<String> = targets
        .split(',')
        .map(|target| target.trim().to_owned())
        .filter(|target| !target.is_empty())
        .collect();
    (!targets.is_empty()).then(|| {
        tracing::subscriber::set_default(tracing_subscriber::registry().with(TracePrinter(targets)))
    })
}
