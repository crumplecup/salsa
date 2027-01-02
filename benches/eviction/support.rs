use std::hint::black_box;

/// What the queries need of a database.
pub(crate) trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<NoEviction>
    + salsa::Has<no_eviction_value>
    + salsa::Has<Lru>
    + salsa::Has<lru_value>
{
}

/// The database of the benchmarks: each policy has its own input and query.
#[salsa::db(jars(
    NoEviction,
    no_eviction_value,
    Lru,
    lru_value,
    #[cfg(feature = "salsa_unstable")]
    Sieve,
    #[cfg(feature = "salsa_unstable")]
    sieve_value
))]
#[derive(Clone)]
pub(crate) struct Db {
    storage: salsa::Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for Db {}

impl Needs for Db {}

#[cfg(feature = "salsa_unstable")]
pub(crate) trait SieveNeeds: Needs + salsa::Has<Sieve> + salsa::Has<sieve_value> {}

#[cfg(feature = "salsa_unstable")]
impl SieveNeeds for Db {}

#[derive(PartialEq, Clone, Copy)]
pub(crate) struct Value(pub(crate) u64);

// Each policy needs its own input. Salsa allocates a memo slot per registered
// query even when a benchmark never calls that query.
#[salsa::input]
pub(crate) struct NoEviction {
    #[returns(copy)]
    value: u64,
}

#[salsa::tracked(returns(copy))]
pub(crate) fn no_eviction_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, NoEviction>,
) -> Result<Value, salsa::Stopped> {
    Ok(compute_value(NoEviction::value_in(
        query.slotted(item),
        query,
    )))
}

#[salsa::input]
pub(crate) struct Lru {
    #[returns(copy)]
    value: u64,
}

#[salsa::tracked(returns(copy), lru = 4096)]
pub(crate) fn lru_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, Lru>,
) -> Result<Value, salsa::Stopped> {
    Ok(compute_value(Lru::value_in(query.slotted(item), query)))
}

/// A policy's input struct; what is made and kept of it is its `Detached` key.
pub(crate) trait Item: salsa::plumbing::SalsaStructInDb + Sized + Send + Sync {
    fn new_in<'db, 'b>(
        session: &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
        value: u64,
    ) -> salsa::Detached<Self, Db>;
    fn set_capacity(outside: &mut salsa::Outside<Db>, db: &mut Db, capacity: usize);
    fn fetch<'db, 'b>(
        item: salsa::Detached<Self, Db>,
        session: &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
    ) -> Value;
}

impl Item for NoEviction {
    fn new_in<'db, 'b>(
        session: &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
        value: u64,
    ) -> salsa::Detached<Self, Db> {
        {
            let made = NoEviction::new_in(session, value).key();
            session.detach(made)
        }
    }

    fn set_capacity(_outside: &mut salsa::Outside<Db>, _db: &mut Db, _capacity: usize) {}

    #[inline]
    fn fetch<'db, 'b>(
        item: salsa::Detached<Self, Db>,
        session: &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
    ) -> Value {
        no_eviction_value::in_session(session, session.attach(item).unwrap()).unwrap()
    }
}

impl Item for Lru {
    fn new_in<'db, 'b>(
        session: &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
        value: u64,
    ) -> salsa::Detached<Self, Db> {
        {
            let made = Lru::new_in(session, value).key();
            session.detach(made)
        }
    }

    fn set_capacity(outside: &mut salsa::Outside<Db>, db: &mut Db, capacity: usize) {
        lru_value::set_lru_capacity(outside, db, capacity);
    }

    #[inline]
    fn fetch<'db, 'b>(
        item: salsa::Detached<Self, Db>,
        session: &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
    ) -> Value {
        lru_value::in_session(session, session.attach(item).unwrap()).unwrap()
    }
}

#[cfg(feature = "salsa_unstable")]
#[salsa::input]
pub(crate) struct Sieve {
    #[returns(copy)]
    value: u64,
}

#[cfg(feature = "salsa_unstable")]
// Setup sets the capacity. Avoid allocating SIEVE queues for the other policies.
#[salsa::tracked(returns(copy), eviction(policy = sieve, capacity = 0))]
pub(crate) fn sieve_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl SieveNeeds>,
    item: salsa::Branded<'db, 'b, Sieve>,
) -> Result<Value, salsa::Stopped> {
    Ok(compute_value(Sieve::value_in(query.slotted(item), query)))
}

#[cfg(feature = "salsa_unstable")]
impl Item for Sieve {
    fn new_in<'db, 'b>(
        session: &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
        value: u64,
    ) -> salsa::Detached<Self, Db> {
        {
            let made = Sieve::new_in(session, value).key();
            session.detach(made)
        }
    }

    fn set_capacity(outside: &mut salsa::Outside<Db>, db: &mut Db, capacity: usize) {
        sieve_value::set_eviction_capacity(outside, db, capacity);
    }

    #[inline]
    fn fetch<'db, 'b>(
        item: salsa::Detached<Self, Db>,
        session: &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
    ) -> Value {
        sieve_value::in_session(session, session.attach(item).unwrap()).unwrap()
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Policy {
    NoEviction,
    Lru,
    #[cfg(feature = "salsa_unstable")]
    Sieve,
}

impl Policy {
    /// The policy a command line names.
    pub(crate) fn named(name: &str) -> Self {
        match name {
            "no_eviction" => Self::NoEviction,
            "lru" => Self::Lru,
            #[cfg(feature = "salsa_unstable")]
            "sieve" => Self::Sieve,
            other => panic!("unknown policy {other}"),
        }
    }
}

/// What is counted of a case: its set-up is not.
#[inline(never)]
pub(crate) fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

// Dispatch once per benchmark so the timed loop calls the tracked function directly.
pub(crate) trait Benchmark {
    fn run<I: Item>(self);
}

impl Policy {
    pub(crate) fn bench(self, workload: impl Benchmark) {
        match self {
            Self::NoEviction => workload.run::<NoEviction>(),
            Self::Lru => workload.run::<Lru>(),
            #[cfg(feature = "salsa_unstable")]
            Self::Sieve => workload.run::<Sieve>(),
        }
    }
}

pub(crate) fn setup<I: Item>(
    capacity: usize,
    count: usize,
) -> (Db, Vec<salsa::Detached<I, Db>>, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    I::set_capacity(&mut outside, &mut db, capacity);
    let items = outside
        .session(&db, |session| {
            (0..count)
                .map(|value| I::new_in(session, value as u64))
                .collect()
        })
        .unwrap();
    (db, items, outside)
}

pub(crate) fn access_all<I: Item>(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    items: impl IntoIterator<Item = salsa::Detached<I, Db>>,
) -> Value {
    outside
        .session(black_box(db), |session| {
            let mut sum = 0u64;
            for item in items {
                sum = sum.wrapping_add(I::fetch(black_box(item), session).0);
            }
            Value(sum)
        })
        .unwrap()
}

pub(crate) fn prewarm<I: Item>(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    items: &[salsa::Detached<I, Db>],
) {
    black_box(access_all(outside, db, items.iter().copied()));
}

fn compute_value(_value: u64) -> Value {
    const FIBONACCI_STEPS: u32 = 128;

    let mut previous = 0u64;
    let mut current = 1u64;

    for _ in 0..black_box(FIBONACCI_STEPS) {
        (previous, current) = (current, previous.wrapping_add(current));
    }

    Value(previous)
}
