//! What becomes of a memo that no slot names any more.
//!
//! A memo that a newer one displaced may still be borrowed by a reader that found it before the swap, so it is not dropped where it is
//! displaced: its slot is given to the dead of the pool of the column ([`Column::bury`]), and the pool drops it when it is swept, which
//! needs the column exclusively. Sweeping hands each memo to [`Retire::retire`], which gives back what the memo holds in the pools of the
//! storage and drops it.
//!
//! Where a memo is kept for a layer it is either an allocation that nothing borrows ([`Retained::Owned`]) or the slot it was displaced
//! from, parked until the column is exclusive and the box can be taken out ([`Retained::Parked`]).

use crate::table::column::{Displaced, MemoPool};
use crate::table::memo::Memo;

#[cfg(feature = "persistence")]
use crate::Id;
#[cfg(feature = "persistence")]
use crate::table::column::{Column, Shape};

/// What a memo that is swept gives back as it goes. The pools are borrowed exclusively, as the column is: nothing that reads what the memo
/// holds in them is alive, which is what lets a memo hand back the slots it holds there (see `wishing_tree`).
pub(super) trait Retire: Sized + 'static {
    /// The pools whose slots a memo holds.
    type Pools;

    /// Frees the memo, giving back what it holds in `pools`. A memo that holds nothing there is dropped.
    fn retire(self: Box<Self>, _pools: &mut Self::Pools) {}
}

/// A memo that a publication displaced, which is buried when this is dropped, so that it is on every path out of what is done between the
/// publication and the end of it, an unwind included.
pub(super) struct BuryOnDrop<'a, M: Memo> {
    pool: &'a MemoPool<M>,
    dead: Option<Displaced<M>>,
}

impl<'a, M: Memo> BuryOnDrop<'a, M> {
    pub(super) fn new(pool: &'a MemoPool<M>, dead: Displaced<M>) -> Self {
        Self {
            pool,
            dead: Some(dead),
        }
    }

    /// The displaced memo, which is where it was until it is swept.
    pub(super) fn memo(&self) -> Option<&M> {
        let [cell] = self.pool.cells_of_dead(self.dead.as_ref()?)?;
        cell.get().map(|memo| &**memo)
    }

    /// The slot of the displaced memo, for a place that keeps it and will bury it (or take it out) itself.
    #[cfg(feature = "persistence")]
    pub(super) fn into_inner(mut self) -> Option<Displaced<M>> {
        self.dead.take()
    }
}

impl<M: Memo> Drop for BuryOnDrop<'_, M> {
    fn drop(&mut self) {
        if let Some(dead) = self.dead.take() {
            self.pool.bury_dead(dead);
        }
    }
}

/// A memo that is kept for a layer: the allocation it was made as, when nothing borrows it, or the slot it was displaced from, which is
/// swept only when the column is, and from which the allocation is taken when the column is exclusive.
#[cfg(feature = "persistence")]
pub(super) enum Retained<M: Memo> {
    /// An allocation that nothing borrows.
    Owned(Box<M>),
    /// A slot of the pool of the column, which readers of the memo may still borrow.
    Parked(Displaced<M>),
}

#[cfg(feature = "persistence")]
impl<M: Memo> Retained<M> {
    /// Whether the memo can be had as the box it was made as now.
    pub(super) fn is_owned(&self) -> bool {
        matches!(self, Self::Owned(_))
    }

    /// The memo, which the pool of its column holds if it is parked.
    pub(super) fn get<'a>(&'a self, pool: &'a MemoPool<M>) -> Option<&'a M> {
        match self {
            Self::Owned(memo) => Some(memo),
            Self::Parked(dead) => {
                let [cell] = pool.cells_of_dead(dead)?;
                cell.get().map(|memo| &**memo)
            }
        }
    }

    /// The box, if this is one: a parked memo is given back as it was, for the column to take out when it is exclusive.
    pub(super) fn owned(self) -> Result<Box<M>, Self> {
        match self {
            Self::Owned(memo) => Ok(memo),
            parked @ Self::Parked(_) => Err(parked),
        }
    }

    /// The memo as the box it was made as, taken out of its slot if it is parked: the column is exclusive, so no reader of it is alive.
    pub(super) fn settled<Sh: Shape>(self, column: &mut Column<M, Sh>) -> Option<Box<M>> {
        match self {
            Self::Owned(memo) => Some(memo),
            Self::Parked(dead) => column.reclaim(dead),
        }
    }

    /// Parks what is owned in a slot of the pool of `column`, which is dead: for a memo that is to be dropped where readers may borrow the
    /// pool. A pool that is full has no slot, and the box is given back.
    pub(super) fn buried(self, pool: &MemoPool<M>) -> Result<(), Box<M>> {
        match self {
            Self::Owned(memo) => Err(memo),
            Self::Parked(dead) => {
                pool.bury_dead(dead);
                Ok(())
            }
        }
    }
}

/// The memos that a layer being recorded took out of their slots, and the allocations that await the sweep.
#[cfg(feature = "persistence")]
pub(super) struct DeletedEntries<T: Memo> {
    /// Allocations that nothing borrows and that are to give back what they hold, when the pools are exclusive.
    owned: boxcar::Vec<Box<T>>,
    /// The memos that a layer being recorded took out of their slots.
    log: Log<T>,
}

/// The memos a layer being recorded keeps.
#[cfg(feature = "persistence")]
struct Log<T: Memo> {
    /// While a layer is being recorded: the memos that a query running again replaced, as they were, in the order they were replaced. They are
    /// kept and not freed, so that the state before the flip can be put back (see `Zalsa::end_memo_layer`).
    recorded: std::sync::Mutex<Option<Replaced<T>>>,
    /// While a layer is being recorded: the memos that made tracked structs and were replaced. What they made cannot be put back by putting
    /// them back, so they are not kept: they are made out of date at each swap, and run again against the state that is swapped in.
    stale: std::sync::Mutex<Replaced<T>>,
}

/// Memos that a query running again replaced, by key, in the order they were.
#[cfg(feature = "persistence")]
type Replaced<T> = Vec<(Id, Retained<T>)>;

#[cfg(feature = "persistence")]
impl<T: Memo> Default for Log<T> {
    fn default() -> Self {
        Self {
            recorded: Default::default(),
            stale: Default::default(),
        }
    }
}

#[cfg(feature = "persistence")]
impl<T: Memo> Default for DeletedEntries<T> {
    fn default() -> Self {
        Self {
            owned: boxcar::Vec::new(),
            log: Log::default(),
        }
    }
}

/// A memo that came out of the log of the queue of memos of type `M`, so it is an `M`. It is given to nothing but that queue, or taken out as
/// the memo it is.
#[cfg(feature = "persistence")]
pub(super) struct Logged<M: Memo>(Retained<M>);

#[cfg(feature = "persistence")]
impl<M: Memo> Logged<M> {
    /// The memo as the box it was made as, taken out of its slot by the column, which is exclusive: there is no reader of it, and nothing to
    /// compare. It gives back what it holds in `pools` when it is dropped.
    pub(super) fn reclaim<'p, Sh: Shape>(
        self,
        column: &mut Column<M, Sh>,
        pools: &'p crate::reading::Pools<M::Db>,
    ) -> Option<crate::table::memo::Slotted<'p, M>> {
        Some(crate::table::memo::Slotted::taken(
            self.0.settled(column)?,
            pools,
        ))
    }

    /// Frees the memo, its slots given back to the pools of the storage it came out of the log of.
    pub(super) fn release<Sh: Shape>(
        self,
        column: &mut Column<M, Sh>,
        pools: &crate::reading::Pools<M::Db>,
    ) {
        drop(self.reclaim(column, pools));
    }
}

#[cfg(feature = "persistence")]
impl<T: Memo> DeletedEntries<T> {
    /// Keeps the memo until the next sweep: a parked memo is buried, and an allocation awaits the pools.
    #[inline]
    pub(super) fn retire(&self, pool: &MemoPool<T>, memo: Retained<T>) {
        if let Err(memo) = memo.buried(pool) {
            self.owned.push(memo);
        }
    }

    /// Keeps `memo`, which a run of `id` replaced, in the log of the layer being recorded: as it was, or among those to run again if it made
    /// structs. When no layer is recorded, it is retired.
    pub(super) fn record_or_retire(
        &self,
        pool: &MemoPool<T>,
        id: Id,
        memo: Retained<T>,
        makes_structs: bool,
    ) {
        let memo = self.log(|recorded, stale| {
            let Some(log) = recorded.as_mut() else {
                return Some(memo);
            };
            if makes_structs {
                stale.push((id, memo));
            } else {
                log.push((id, memo));
            }
            None
        });
        if let Some(memo) = memo {
            self.retire(pool, memo);
        }
    }

    /// Stops keeping the memos that are replaced, and gives what was kept to `release`.
    pub(super) fn stop_recording(&self, release: impl FnMut(Logged<T>)) {
        self.take_recorded_raw()
            .into_iter()
            .map(|(_, memo)| Logged(memo))
            .for_each(release);
    }

    /// The log of the memos that were replaced: each is a memo of this queue's type, as only [`Self::record_or_retire`] puts one in it.
    pub(super) fn take_recorded(&self) -> Vec<(Id, Logged<T>)> {
        self.take_recorded_raw()
            .into_iter()
            .map(|(id, memo)| (id, Logged(memo)))
            .collect()
    }

    /// The memos that made structs and were replaced, in the same way.
    pub(super) fn take_recorded_stale(&self) -> Vec<(Id, Logged<T>)> {
        self.take_recorded_stale_raw()
            .into_iter()
            .map(|(id, memo)| (id, Logged(memo)))
            .collect()
    }

    /// What `judge` says of each memo that made structs and was replaced, in the order they were, with the key it was replaced for.
    pub(super) fn judge_stale<R>(&self, mut judge: impl FnMut(Id, &Retained<T>) -> R) -> Vec<R> {
        self.log(|_, stale| stale.iter().map(|(id, memo)| judge(*id, memo)).collect())
    }

    /// Retires a memo that came out of the log, which is freed when the column is swept.
    pub(super) fn retire_logged(&self, pool: &MemoPool<T>, memo: Logged<T>) {
        self.retire(pool, memo.0);
    }

    /// Gives back what the allocations that were retired hold in `pools`, and drops them, and says how many there were.
    pub(super) fn clear(&mut self, pools: &mut T::Pools) -> usize
    where
        T: Retire,
    {
        let owned = std::mem::take(&mut self.owned);
        let mut freed = 0;
        for memo in owned {
            T::retire(memo, pools);
            freed += 1;
        }
        freed
    }

    /// Deduplication must retire displaced memos just like publication.
    pub(super) fn retire_matching_variants<Db: crate::Database>(
        &self,
        pool: &MemoPool<T>,
        variants: &mut Vec<crate::variants::Kept<Db, Retained<T>>>,
        read: &crate::variants::Read<Db>,
    ) {
        for index in (0..variants.len()).rev() {
            if variants[index]
                .held
                .as_ref()
                .is_some_and(|(held, _)| held == read)
            {
                let mut replaced = variants.swap_remove(index);
                if let Some((read, memo)) = replaced.held.take() {
                    self.retire(pool, memo);
                    drop(read);
                }
            }
        }
    }

    pub(super) fn log<R>(
        &self,
        of: impl FnOnce(&mut Option<Replaced<T>>, &mut Replaced<T>) -> R,
    ) -> R {
        let mut recorded = self
            .log
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stale = self
            .log
            .stale
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        of(&mut recorded, &mut stale)
    }

    /// Starts keeping the memos that are replaced.
    pub(super) fn start_recording(&self) {
        self.log(|recorded, _| {
            recorded.get_or_insert_with(Vec::new);
        });
    }

    /// The log of the memos that were replaced, ended.
    fn take_recorded_raw(&self) -> Replaced<T> {
        self.log(|recorded, _| recorded.take())
            .into_iter()
            .flatten()
            .collect()
    }

    /// The memos that made structs and were replaced.
    fn take_recorded_stale_raw(&self) -> Replaced<T> {
        self.log(|_, stale| std::mem::take(stale))
    }

    /// The keys of everything the log holds.
    pub(super) fn recorded_ids(&self) -> Vec<Id> {
        self.log(|recorded, stale| {
            recorded
                .iter()
                .flatten()
                .chain(stale.iter())
                .map(|(id, _)| *id)
                .collect()
        })
    }
}

/// What has the header of a memo, and says the handles that it holds.
#[cfg(feature = "persistence")]
pub(super) trait Headed: Memo {
    fn header(&self) -> &super::memo::MemoHeader<<Self as Memo>::Db>;
}

#[cfg(all(test, not(shuttle)))]
mod tests {
    use super::*;
    use crate::table::column::{MEMOS, MemoPool, Memos};
    use crate::table::memo::Memo;
    use crate::wishing_tree::{Entry, Once};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountDrop {
        value: u32,
        drops: Arc<AtomicUsize>,
    }

    impl Memo for CountDrop {
        type Db = crate::DatabaseImpl<crate::storage_layout::Empty>;
        fn give_back(&mut self, _pools: &crate::reading::Pools<Self::Db>) {}
        #[cfg(feature = "persistence")]
        fn vacant() -> Box<Self> {
            unimplemented!("a memo of a test")
        }
        #[cfg(feature = "salsa_unstable")]
        fn memory_usage(
            &self,
            _reading: crate::reading::Reading<'_, Self::Db>,
        ) -> crate::database::MemoInfo {
            unimplemented!("a memo of a test")
        }
    }

    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The pools of a test: how many memos were handed back.
    #[derive(Default)]
    struct Handed(usize);

    impl Retire for CountDrop {
        type Pools = Handed;

        fn retire(self: Box<Self>, pools: &mut Handed) {
            pools.0 += 1;
        }
    }

    fn memo(value: u32, drops: &Arc<AtomicUsize>) -> Box<CountDrop> {
        Box::new(CountDrop {
            value,
            drops: drops.clone(),
        })
    }

    /// A displaced memo that is given to the guard is buried where the guard is dropped, an unwind out of what is done in between
    /// included: the memo is still there for a reader, and is given to its class at the sweep, once.
    #[test]
    fn a_guard_buries_a_displaced_memo_on_every_way_out() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut pool = MemoPool::<CountDrop>::new();
        let entry = Entry::<Once<Box<CountDrop>>, Memos<CountDrop>, MEMOS, 1>::empty();
        assert!(
            entry
                .name(pool.grant().unwrap().place(memo(1, &drops)))
                .is_none()
        );
        let displaced = entry
            .name(pool.grant().unwrap().place(memo(2, &drops)))
            .expect("the first was displaced");
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let buried = BuryOnDrop::new(&pool, displaced);
            assert_eq!(buried.memo().map(|m| m.value), Some(1));
            panic!("what was done with the displaced memo panicked");
        }));
        assert!(unwound.is_err());
        assert_eq!(drops.load(Ordering::SeqCst), 0, "a reader may hold it");
        assert_eq!(entry.get(&pool).map(|m| m.value), Some(2));
        let mut handed = Handed::default();
        assert_eq!(
            pool.tend()
                .sweep_with(|m| CountDrop::retire(m, &mut handed)),
            1
        );
        assert_eq!(handed.0, 1, "the memo went through retire, with the pools");
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            pool.tend().sweep_with(|_| unreachable!("nothing is dead")),
            0
        );
    }
}
