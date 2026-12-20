# Typed memos in layers

Where an erased memo turns back into a typed one, and what takes the place of the `TypeId` check that is there.

## The crossings

A memo is erased so that what holds it is compiled once and not once for each query (the cold-code split: `.text` 14.9 to 11.3 MB). Each
place that gives a typed memo back is a crossing, and Rust offers three ways across, no more: a check (`TypeId`, `Any`), `unsafe`, or code
that is generic. Each of the first two is what these sites have now. What the sites need is a fourth thing, which is for the crossing not to
exist, and there are three ways to arrange that:

1. **The erased object is only used with its own vtable.** The owner's constructors are the only place that pairs a vtable with an
   allocation, so a function of the vtable is never given another type's allocation, and there is nothing to check. (`OwnedMemo`'s `header`,
   `trace`, `free`, `into_memo`.) Done: the assert and the `TypeId` it carried in `ErasedRetiring` are gone.
2. **A container whose API accepts one type.** A thin wrapper over erased storage, typed by a phantom, that takes `OwnedAs<M>` in and gives
   `OwnedAs<M>` out. Its storage is private, so a memo of another type cannot be put in, and what is read back is the type that went in. The
   wrapper's methods are `#[inline(always)]` shims over the erased code, so there is one copy of the code and no check.
3. **An object that carries what it needs, minted by the typed side.** A `KeptSet<C>` carries its ingredient's index and an `Arc` of its
   `touched` mark, and puts the fields back itself. The typed side makes it when it knows `C`, and nothing recovers `C` afterwards.

## What is left, and which way closes it

| site | now | closes with |
|---|---|---|
| `retain_replaced_in_layers`: `OwnedMemo::into_shared::<Memo<C>>` | assert on `TypeId` | 2: `publish_memo` is given and gives a thin wrapper typed by `M` (`Publication<M>`, `Replaced<M>`), whose retag is made inside the one function that publishes and reads the same slot |
| `ErasedQueue::push_erased`: memo's `TypeId` against the queue's | assert | 2: the queue is typed by the same `M` as what is pushed (`Recorded<M>` hands its memos to a `DeletedEntries<M>`) |
| the recorded log: `take_replaced_memos` gives `Box<dyn Memo>` | erased, and the layer holds erased memos | 2: `Recorded<M>` gives `OwnedAs<M>`, so the ingredient makes the typed set |
| `replace_owned_memo`: `downcast::<Memo<C>>` | `Err` for another query's memo | 3: a `MemoSlots<C>` made by the ingredient carries the `MemoIndex<Memo<C>>` of each entry and installs itself; no downcast, and no memo of another query can be held by it |
| `keep_taken`: `downcast::<Memo<C>>`, a mismatch silently drops the memo | check | 3: the set carries an `Arc` of an inbox that the ingredient made; it puts the memo and its read there, and the ingredient drains it |
| `Table::take_memo` gives `Box<dyn Memo>` | erased | typed take by `MemoIndex<M>` (the same unsafe shape as `replace`, relying on the index and not on a check) |

## How the pairing is made unforgeable

The two checks that are real (`into_shared`, `push_erased`) are both about a pair that the ingredient owns and that erased code is given
separately: a memo (or the log of memos) and the queue that retires it, or a publication and what receives what it displaces. Two shapes
close them without a check:

- **Containment.** The log of recorded memos lives in the queue it retires into (`ErasedQueue` holds it), and the typed `DeletedEntries<T>`
  is the only way to put a memo in (it takes `OwnedAs<T>`) and the only way to take one out as typed (it gives `OwnedAs<T>`). Erased code
  moves a memo from the log to the queue by a method that takes no memo from outside, so no memo of another type can be offered.
- **A typed shim over a private erased core.** `publish_memo` stays one copy (`inline(never)`, private to `memo.rs`); the only callers are
  `#[inline(always)]` shims generic in `M` that take the `Publication<M>` and the `Retention<M>` together and hand their erased insides to the
  core. The pairing is the shim's signature, so the core cannot be given a publication of one type and a queue of another.

The retag of what the core displaced back to `OwnedAs<M>` is made in the shim, from the same `M` the publication had, and is the one
`pub(super)` trusted constructor this leaves; it is checked by reading the shim, which is one function.

## Order

1. DONE (`c2ae79b0`; by containment and a typed `Retention`, so there is no `Recorded<M>` type): `Recorded<M>` (2): `layers.rs` keeps the erased code, a typed wrapper in the ingredient is the only way in and out. Removes
   `into_shared`'s assert, `push_erased`'s assert, and gives typed memos to the ingredient.
2. DONE (`23fc19c1`): `MemoSlots<C>` and the `MemoSlotSet` trait (3): the layer holds sets, not `(Id, Option<Box<dyn Memo>>)`. `swap`, `trace` and the pending
   variants move into the set. `replace_owned_memo`, `OwnedMemo = Box<dyn Memo>` and the two tests of the rejection go.
3. DONE (`23fc19c1`, with 2): the inbox for kept results (3) closes `keep_taken`.

Each step is measured the way the layers were: `memo_layers` and `creation` in instructions, and the unsafe and panic censuses.
