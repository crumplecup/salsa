#![allow(unreachable_patterns)]
// FIXME(rust-lang/rust#129031): regression in nightly
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{Sender, unbounded};
use dashmap::DashMap;
use dashmap::mapref::entry::Entry;
use eyre::{Context, Report, Result, eyre};
use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{DebounceEventResult, DebouncedEventBatch, Debouncer, new_debouncer};
use salsa::{Accumulator, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = LazyInputDatabase>
    + Db
    + salsa::Has<File>
    + salsa::Has<Diagnostic>
    + salsa::Has<ParsedFile<'static>>
    + salsa::Has<compile>
    + salsa::Has<parse>
    + salsa::Has<sum>
{
}

impl Needs for LazyInputDatabase {}

// ANCHOR: main
fn main() -> Result<()> {
    // Create the channel to receive file change events.
    let (tx, rx) = unbounded();
    let (mut db, mut outside) = LazyInputDatabase::open(tx);

    let initial_file_path = std::env::args_os()
        .nth(1)
        .ok_or_else(|| eyre!("Usage: ./lazy-input <input-file>"))?;

    // Create the initial input using the input method so that changes to it
    // will be watched like the other files.
    let initial = outside
        .session(&db, |session| db.input(session, initial_file_path.into()))
        .unwrap()?;
    loop {
        // Compile the code starting at the provided input, this will read other
        // needed files using the on-demand mechanism.
        let (sum, diagnostics) = outside
            .session(&db, |session| {
                let initial = session.attach::<File>(initial).unwrap();
                let sum = compile::in_session(session, initial).unwrap();
                let diagnostics: Vec<_> =
                    compile::accumulated_in::<Diagnostic, _>(session, initial)
                        .unwrap()
                        .into_iter()
                        .cloned()
                        .collect();
                (sum, diagnostics)
            })
            .unwrap();
        if diagnostics.is_empty() {
            println!("Sum is: {sum}");
        } else {
            for diagnostic in diagnostics {
                println!("{}", diagnostic.0);
            }
        }

        for log in db.logs.lock().unwrap().drain(..) {
            eprintln!("{log}");
        }

        // Wait for file change events, the output can't change unless the
        // inputs change.
        match rx.recv()?? {
            DebouncedEventBatch::Events(events) => {
                for event in events {
                    let path = event.path.canonicalize().wrap_err_with(|| {
                        format!("Failed to canonicalize path {}", event.path.display())
                    })?;
                    if let Some(file) = db.files.get(&path).map(|entry| *entry.value()) {
                        reload(&mut outside, &mut db, file)?;
                    }
                }
            }
            // The watcher missed events, so any cached file may have changed.
            DebouncedEventBatch::Rescan => {
                // Release the borrow of `db.files` before updating the inputs.
                let files: Vec<_> = db.files.iter().map(|entry| *entry.value()).collect();
                for file in files {
                    reload(&mut outside, &mut db, file)?;
                }
            }
            _ => continue,
        }
    }
}

fn reload(
    outside: &mut salsa::Outside<LazyInputDatabase>,
    db: &mut LazyInputDatabase,
    file: salsa::Detached<File, LazyInputDatabase>,
) -> Result<()> {
    let path = outside
        .session(db, |session| {
            let made = session.attach::<File>(file).unwrap();
            let file = session.slotted(made);
            File::path_in(file, session).to_path_buf()
        })
        .unwrap();
    let contents = std::fs::read_to_string(&path)
        .wrap_err_with(|| format!("Failed to read file {}", path.display()))?;
    // Only create a new Salsa revision if the contents changed.
    let changed = outside
        .session(db, |session| {
            let made = session.attach::<File>(file).unwrap();
            let file = session.slotted(made);
            File::contents_in(file, session) != contents
        })
        .unwrap();
    if changed {
        File::set_contents(outside, file, db).unwrap().to(contents);
    }
    Ok(())
}
// ANCHOR_END: main

// ANCHOR: db
#[salsa::input]
struct File {
    #[returns(deref)]
    path: PathBuf,
    #[returns(deref)]
    contents: String,
}

trait Db: salsa::Database {
    /// The input for the file at `path`, read and watched the first time it is asked for.
    fn input<'db, 'b, S>(
        &self,
        session: &mut salsa::Session<'db, 'b, '_, S, impl salsa::Asks>,
        path: PathBuf,
    ) -> Result<salsa::Detached<File, LazyInputDatabase>>
    where
        S: salsa::Database + salsa::Identity<Is = LazyInputDatabase> + salsa::Has<File>;
}

/// Logs the queries that run.
struct LogExecutions(Arc<Mutex<Vec<String>>>);

impl<Db> salsa::EventSink<Db> for LogExecutions {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: salsa::Database,
    {
        // don't log boring events
        if let salsa::EventKind::WillExecute { .. } = event.kind {
            self.0.lock().unwrap().push(format!("{event:?}"));
        }
    }
}

#[salsa::db(jars(File, Diagnostic, ParsedFile<'static>, compile, parse, sum), events(LogExecutions))]
#[derive(Clone)]
struct LazyInputDatabase {
    storage: Storage<Self>,
    logs: Arc<Mutex<Vec<String>>>,
    files: DashMap<PathBuf, salsa::Detached<File, LazyInputDatabase>>,
    file_watcher: Arc<Mutex<Debouncer<RecommendedWatcher>>>,
}

impl LazyInputDatabase {
    fn open(tx: Sender<DebounceEventResult>) -> (Self, salsa::Outside<Self>) {
        let logs: Arc<Mutex<Vec<String>>> = Default::default();
        let (storage, outside) = Storage::open_with(LogExecutions(logs.clone()));
        let db = Self {
            storage,
            logs,
            files: DashMap::new(),
            file_watcher: Arc::new(Mutex::new(
                new_debouncer(Duration::from_secs(1), move |events| {
                    tx.send(events).unwrap()
                })
                .unwrap(),
            )),
        };
        (db, outside)
    }
}

impl salsa::Database for LazyInputDatabase {}

impl Db for LazyInputDatabase {
    fn input<'db, 'b, S>(
        &self,
        session: &mut salsa::Session<'db, 'b, '_, S, impl salsa::Asks>,
        path: PathBuf,
    ) -> Result<salsa::Detached<File, LazyInputDatabase>>
    where
        S: salsa::Database + salsa::Identity<Is = LazyInputDatabase> + salsa::Has<File>,
    {
        let path = path
            .canonicalize()
            .wrap_err_with(|| format!("Failed to read {}", path.display()))?;
        Ok(match self.files.entry(path.clone()) {
            // If the file already exists in our cache then just return it.
            Entry::Occupied(entry) => *entry.get(),
            // If we haven't read this file yet set up the watch, read the
            // contents, store it in the cache, and return it.
            Entry::Vacant(entry) => {
                // Set up the watch before reading the contents to try to avoid
                // race conditions.
                let watcher = &mut *self.file_watcher.lock().unwrap();
                watcher
                    .watcher()
                    .watch(&path, RecursiveMode::NonRecursive)
                    .unwrap();
                let contents = std::fs::read_to_string(&path)
                    .wrap_err_with(|| format!("Failed to read {}", path.display()))?;
                let file = File::new_in(session, path, contents);
                *entry.insert(session.detach(file.key()))
            }
        })
    }
}
// ANCHOR_END: db

#[salsa::accumulator]
#[derive(Clone)]
struct Diagnostic(String);

impl Diagnostic {
    fn push_error<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        file: salsa::Branded<'db, 'b, File>,
        error: Report,
    ) {
        Diagnostic(format!(
            "Error in file {}: {:?}\n",
            File::path_in(query.slotted(file), query)
                .file_name()
                .unwrap_or_else(|| "<unknown>".as_ref())
                .display(),
            error,
        ))
        .accumulate_in(query);
    }
}

#[salsa::tracked]
struct ParsedFile<'db> {
    #[returns(copy)]
    value: u32,
    #[returns(deref)]
    links: Vec<salsa::Detached<ParsedFile<'static>, LazyInputDatabase>>,
}

#[salsa::tracked(returns(copy))]
fn compile<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, File>,
) -> Result<u32, salsa::Stopped> {
    let parsed = *parse::in_query(query, input)?;
    Ok(*{
        let arg = query.attach::<ParsedFile<'static>>(parsed).unwrap();
        sum::in_query(query, arg)
    }?)
}

#[salsa::tracked(returns(copy))]
fn parse<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, File>,
) -> Result<salsa::Detached<ParsedFile<'static>, LazyInputDatabase>, salsa::Stopped> {
    let mut lines = File::contents_in(query.slotted(input), query).lines();
    let value = match lines.next().map(|line| (line.parse::<u32>(), line)) {
        Some((Ok(num), _)) => num,
        Some((Err(e), line)) => {
            Diagnostic::push_error(
                query,
                input,
                Report::new(e).wrap_err(format!(
                    "First line ({line}) could not be parsed as an integer"
                )),
            );
            0
        }
        None => {
            Diagnostic::push_error(query, input, eyre!("File must contain an integer"));
            0
        }
    };
    let links = lines
        .filter_map(|path| {
            let relative_path = PathBuf::from(path);
            let link_path = File::path_in(query.slotted(input), query)
                .parent()
                .unwrap()
                .join(relative_path);
            match query.db().input(query, link_path) {
                Ok(file) => Some(
                    {
                        let arg = query.attach::<File>(file).unwrap();
                        parse::in_query(query, arg)
                    }
                    .map(|parsed| *parsed),
                ),
                Err(err) => {
                    Diagnostic::push_error(query, input, err);
                    None
                }
            }
        })
        .collect::<Result<_, salsa::Stopped>>()?;
    Ok({
        let made = ParsedFile::new_in(query, value, links).key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn sum<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, ParsedFile<'db>>,
) -> Result<u32, salsa::Stopped> {
    let input = query.slotted(input);
    Ok(ParsedFile::value_in(input, query)
        + ParsedFile::links_in(input, query)
            .iter()
            .map(|&file| {
                {
                    let arg = query.attach::<ParsedFile<'static>>(file).unwrap();
                    sum::in_query(query, arg)
                }
                .map(|value| *value)
            })
            .sum::<Result<u32, salsa::Stopped>>()?)
}
