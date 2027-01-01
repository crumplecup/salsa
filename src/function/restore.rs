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
    /// The sets the memos' dependencies are saved as, once they are installed.
    restored_sets: Option<SavedSets>,
    /// The table: the list of edges and the sets, then what was added to them each time a save added sets to the table of the one before. It is installed when
    /// the first thing that is not of it is read, or the map ends.
    universe: Option<Vec<QueryEdge>>,
    sets: Option<Vec<Vec<(u32, u32)>>>,
    saw_memo: bool,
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
            restored_sets: None,
            universe: None,
            sets: None,
            saw_memo: false,
        }
    }

    /// The table of sets that the memos read so far refer to, once it is installed.
    pub(super) fn sets(&self) -> Option<SavedSets> {
        self.restored_sets
    }

    /// The storage the memos are put in.
    pub(super) fn zalsa(&mut self) -> &mut crate::zalsa::Decoding<'a, Db> {
        &mut self.zalsa
    }

    fn install(&mut self) -> crate::restore::Restored {
        self.restored_sets = Some(SavedSets::install(
            self.universe.take().unwrap_or_default(),
            self.sets.take().unwrap_or_default(),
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
            && self.restored_sets.is_none()
            && self.sets.is_some()
            && let Err(refusal) = self.install()
        {
            refuse!(refusal);
        }
        if key == "universe" {
            if self.universe.is_some() || self.restored_sets.is_some() || self.saw_memo {
                refuse!(out_of_order("universe"));
            }
            self.universe = Some(crate::restore::refused!(crate::blob::next_value(
                access, form
            )?));
            return Ok(Ok(Entry::Done));
        }
        if key.starts_with("universe+") {
            let (restored, saw_memo) = (self.restored_sets.is_some(), self.saw_memo);
            let sets = self.sets.is_some();
            let Some(universe) = self
                .universe
                .as_mut()
                .filter(|_| sets && !restored && !saw_memo)
            else {
                refuse!(out_of_order("universe+"));
            };
            let added: Vec<QueryEdge> =
                crate::restore::refused!(crate::blob::next_value(access, form)?);
            universe.extend(added);
            return Ok(Ok(Entry::Done));
        }
        if key.starts_with("sets+") {
            let (restored, saw_memo) = (self.restored_sets.is_some(), self.saw_memo);
            let Some(sets) = self.sets.as_mut().filter(|_| !restored && !saw_memo) else {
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
            if self.sets.is_some() || self.restored_sets.is_some() || self.saw_memo {
                refuse!(out_of_order("sets"));
            }
            self.sets = Some(crate::restore::refused!(crate::blob::next_runs(
                access, form
            )?));
            return Ok(Ok(Entry::Done));
        }
        self.saw_memo = true;
        Ok(Ok(Entry::Memo))
    }

    /// The sets the memos refer to, once the map has ended: the table, if nothing came after it.
    pub(super) fn finish(mut self) -> crate::restore::Restored<Option<SavedSets>> {
        if self.restored_sets.is_none() && self.sets.is_some() {
            self.install()?;
        }
        Ok(self.restored_sets)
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
