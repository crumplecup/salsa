//! Reading the entries of one ingredient that are not memos: the table of sets, the held structs and the kept results.
//!
//! None of it depends on the types of a query, so none of it is compiled for each: the reader of the ingredient asks [`Restoring::entry`] about each key, and is
//! given the key of a memo, which only it can read, or the bytes of kept results, which only it can make results of.

use serde::de;

use crate::flatten::SavedSets;
use crate::function::layers::Layers;
use crate::zalsa_local::QueryEdge;
use crate::{DependencyRestoreError, Id};

/// What reading an entry of the map came to.
pub(super) enum Entry {
    /// Read and put in its place.
    Done,
    /// The results kept of a key, as they are saved: each with the revision since which it has been idle.
    Kept(Id, Vec<(Option<u64>, Vec<u8>)>),
    /// A memo, which is the value of the entry that is next.
    Memo,
}

/// The state of reading the map of one ingredient.
pub(super) struct Restoring<'a, Db: crate::Database> {
    zalsa: crate::zalsa::Decoding<'a, Db>,
    form: crate::blob::Form,
    table: Table,
}

/// Where the reading of the table of sets is: the list of edges and the sets, then what was added to them each time a save added sets to the table of
/// the one before. It is installed when the first thing that is not of it is read, or the map ends; a table key is in order only in the states that say so.
enum Table {
    /// Nothing of the table is read, and no memo: either part may come.
    Unread,
    /// The list of edges is read, and not the sets.
    Universe(Vec<QueryEdge>),
    /// The sets are read, and not the list of edges, which is then empty.
    Sets(Vec<Vec<(u32, u32)>>),
    /// Both are read, and what a later save added may follow.
    Both(Vec<QueryEdge>, Vec<Vec<(u32, u32)>>),
    /// The sets the memos' dependencies are saved as, installed.
    Installed(SavedSets),
    /// A memo came with no table to install: none will, and no table key is in order.
    Closed,
}

fn out_of_order(field: &'static str) -> crate::restore::Refusal {
    DependencyRestoreError::InvalidFieldOrder { field }.into()
}

#[inline]
fn key_of<E: de::Error>(text: &str, what: &'static str) -> Result<Id, E> {
    Id::try_from_bits(text.parse::<u64>().map_err(de::Error::custom)?)
        .ok_or_else(|| de::Error::custom(what))
}

impl<'a, Db: crate::Database> Restoring<'a, Db> {
    pub(super) fn new(zalsa: crate::zalsa::Decoding<'a, Db>, form: crate::blob::Form) -> Self {
        Self {
            zalsa,
            form,
            table: Table::Unread,
        }
    }

    /// The table of sets that the memos read so far refer to, once it is installed.
    pub(super) fn sets(&self) -> Option<SavedSets> {
        match self.table {
            Table::Installed(sets) => Some(sets),
            _ => None,
        }
    }

    /// The storage the memos are put in.
    pub(super) fn zalsa(&mut self) -> &mut crate::zalsa::Decoding<'a, Db> {
        &mut self.zalsa
    }

    /// Installs the table, if it was read and is not yet.
    fn install(&mut self) -> crate::restore::Restored {
        let (universe, sets) = match std::mem::replace(&mut self.table, Table::Closed) {
            Table::Sets(sets) => (Vec::new(), sets),
            Table::Both(universe, sets) => (universe, sets),
            other => {
                self.table = other;
                return Ok(());
            }
        };
        self.table = Table::Installed(SavedSets::install(
            universe,
            sets,
            self.zalsa.restored_dependency_sets(),
        )?);
        Ok(())
    }

    /// Read what `key` is of, if it is not a memo: its value is the next of `access`.
    pub(super) fn entry<'de, M: de::MapAccess<'de>>(
        &mut self,
        layers: &Layers<Db>,
        access: &mut M,
        key: &str,
    ) -> Result<crate::restore::Restored<Entry>, M::Error> {
        let form = self.form;
        // A refusal is returned with the value of the entry unread, which the map is left to skip: it is read here, and not kept.
        macro_rules! refuse {
            ($refusal:expr) => {{
                let refusal = $refusal;
                access.next_value::<de::IgnoredAny>()?;
                return Ok(Err(refusal));
            }};
        }
        if !crate::chunks::is_table_key(key)
            && let Err(refusal) = self.install()
        {
            refuse!(refusal);
        }
        if key == "universe" {
            let sets = match std::mem::replace(&mut self.table, Table::Closed) {
                Table::Unread => None,
                Table::Sets(sets) => Some(sets),
                other => {
                    self.table = other;
                    refuse!(out_of_order("universe"));
                }
            };
            let universe: Vec<QueryEdge> =
                crate::restore::refused!(crate::blob::next_value(access, form)?);
            self.table = match sets {
                None => Table::Universe(universe),
                Some(sets) => Table::Both(universe, sets),
            };
            return Ok(Ok(Entry::Done));
        }
        if key.starts_with("universe+") {
            let Table::Both(universe, _) = &mut self.table else {
                refuse!(out_of_order("universe+"));
            };
            let added: Vec<QueryEdge> =
                crate::restore::refused!(crate::blob::next_value(access, form)?);
            universe.extend(added);
            return Ok(Ok(Entry::Done));
        }
        if key.starts_with("sets+") {
            let (Table::Sets(sets) | Table::Both(_, sets)) = &mut self.table else {
                refuse!(out_of_order("sets+"));
            };
            let added = crate::restore::refused!(crate::blob::next_runs(access, form)?);
            sets.extend(added);
            return Ok(Ok(Entry::Done));
        }
        if let Some(id) = key.strip_prefix(super::persistence::HELD) {
            let id = key_of(id, "invalid held memo ID")?;
            let of_key: Vec<(crate::tracked_struct::Identity, u64)> = access.next_value()?;
            let of_key = of_key
                .into_iter()
                .map(|(identity, made)| {
                    Id::try_from_bits(made)
                        .map(|made| (identity, made))
                        .ok_or_else(|| de::Error::custom("invalid held output ID"))
                })
                .collect::<Result<_, M::Error>>()?;
            layers
                .cold
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, of_key);
            layers
                .has_held
                .store(true, std::sync::atomic::Ordering::Release);
            return Ok(Ok(Entry::Done));
        }
        if let Some(id) = key.strip_prefix(super::persistence::KEPT) {
            // Left as it is saved: decoded when its key is looked at.
            let id = key_of(id, "invalid kept memo ID")?;
            let results: Vec<(Option<u64>, super::persistence::FromBytes)> = access.next_value()?;
            return Ok(Ok(Entry::Kept(
                id,
                results
                    .into_iter()
                    .map(|(idle_since, result)| (idle_since, result.0))
                    .collect(),
            )));
        }
        if key == "sets" {
            let universe = match std::mem::replace(&mut self.table, Table::Closed) {
                Table::Unread => None,
                Table::Universe(universe) => Some(universe),
                other => {
                    self.table = other;
                    refuse!(out_of_order("sets"));
                }
            };
            let sets = crate::restore::refused!(crate::blob::next_runs(access, form)?);
            self.table = match universe {
                None => Table::Sets(sets),
                Some(universe) => Table::Both(universe, sets),
            };
            return Ok(Ok(Entry::Done));
        }
        // A memo closes the table: one that is installed stays, and one that was not read is not read now.
        if !matches!(self.table, Table::Installed(_)) {
            self.table = Table::Closed;
        }
        Ok(Ok(Entry::Memo))
    }

    /// The sets the memos refer to, once the map has ended: the table, if nothing came after it.
    pub(super) fn finish(mut self) -> crate::restore::Restored<Option<SavedSets>> {
        self.install()?;
        Ok(self.sets())
    }
}

/// The ingredient and the key a memo is saved under.
#[inline]
pub(super) fn memo_key<E: de::Error>(key: &str) -> Result<(u32, Id), E> {
    let (ingredient_index, id) = key
        .split_once(':')
        .ok_or_else(|| de::Error::custom("invalid database key"))?;
    let ingredient_index = ingredient_index.parse::<u32>().map_err(de::Error::custom)?;
    Ok((ingredient_index, key_of(id, "invalid memo ID")?))
}
