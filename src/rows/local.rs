//! What each thread remembers of what the shared table would tell it, so that the things a save meets again and again are not asked
//! of memory that every thread asks of.
//!
//! A lock that many threads take is not slow for the work it guards: it is slow because taking it, even to read, writes to a line
//! of memory that every other core then has to fetch again. Eight threads that look up the types of the same bodies spent a
//! twentieth of their time looking and the rest waiting for each other's lock. What is kept here is only a copy, of a bounded
//! size (a thread that does not find a thing asks the table, and keeps the answer), and a thread that has it looks at memory that
//! only it writes.
//!
//! Two things are kept, each tagged with what it is of, and dropped as a whole when the tag says it is of something else:
//!
//! * what a save decided of the thing at an address (a row, or that it is too small to be one): of a table, and of one save of
//!   it, which is its `epoch`, since the things are not at those addresses in the next;
//! * what was made of a row (see [`super::cached`]): of a table for as long as it lives, since a row does not change.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::sync::Arc;

/// How many things each of the two keeps. A thing is found by where it is, in the one slot that an address maps to, and a thing
/// that takes the slot of another takes it: what is not found is asked of the table.
const SLOTS: usize = 1 << 13;

/// The decision that a thing is too small to be a row (a row number is less than this, see `NONE` in the table).
pub(super) const INLINE: u32 = u32::MAX;
/// A slot that holds nothing: no table has so many rows.
const EMPTY: u32 = u32::MAX - 1;

#[derive(Clone, Copy)]
struct Decided {
    address: usize,
    kind: TypeId,
    value: u32,
}

struct Local {
    decided_of: (u64, u64),
    decided: Vec<Decided>,
    made_of: u64,
    made: Vec<(u32, Option<Arc<dyn Any + Send + Sync>>)>,
}

thread_local! {
    static LOCAL: RefCell<Local> = const {
        RefCell::new(Local { decided_of: (0, 0), decided: Vec::new(), made_of: 0, made: Vec::new() })
    };
}

fn slot_of(number: u64) -> usize {
    (number.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - SLOTS.trailing_zeros())) as usize
}

/// What was decided of the thing of kind `K` at `address` in the save `epoch` of the table `table`, if this thread has it.
pub(super) fn decided<K: 'static>(table: u64, epoch: u64, address: usize) -> Option<u32> {
    LOCAL.with(|local| {
        let local = local.borrow();
        if local.decided_of != (table, epoch) {
            return None;
        }
        let slot = local.decided.get(slot_of((address >> 3) as u64))?;
        (slot.value != EMPTY && slot.address == address && slot.kind == TypeId::of::<K>())
            .then_some(slot.value)
    })
}

/// That `value` was decided of the thing of kind `K` at `address`.
pub(super) fn decide<K: 'static>(table: u64, epoch: u64, address: usize, value: u32) {
    LOCAL.with(|local| {
        let mut local = local.borrow_mut();
        if local.decided_of != (table, epoch) || local.decided.is_empty() {
            local.decided_of = (table, epoch);
            local.decided.clear();
            local.decided.resize(
                SLOTS,
                Decided {
                    address: 0,
                    kind: TypeId::of::<()>(),
                    value: EMPTY,
                },
            );
        }
        local.decided[slot_of((address >> 3) as u64)] = Decided {
            address,
            kind: TypeId::of::<K>(),
            value,
        };
    });
}

/// What `then` makes of what was made of the row `row` of the table `table`, if this thread has it and it is a `T`.
pub(super) fn made<T: 'static, R>(table: u64, row: u32, then: impl FnOnce(&T) -> R) -> Option<R> {
    LOCAL.with(|local| {
        let local = local.borrow();
        if local.made_of != table {
            return None;
        }
        let (held, value) = local.made.get(slot_of(u64::from(row)))?;
        if *held != row {
            return None;
        }
        value.as_ref()?.downcast_ref::<T>().map(then)
    })
}

/// That `value` was made of the row `row` of the table `table`.
pub(super) fn make(table: u64, row: u32, value: Arc<dyn Any + Send + Sync>) {
    LOCAL.with(|local| {
        let mut local = local.borrow_mut();
        if local.made_of != table || local.made.is_empty() {
            local.made_of = table;
            local.made.clear();
            local.made.resize(SLOTS, (0, None));
        }
        local.made[slot_of(u64::from(row))] = (row, Some(value));
    });
}
