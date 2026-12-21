#!/usr/bin/env python3
"""Lists every release-mode panic site of a source tree with the class it belongs to.

    benches/panic_inventory.py DIR... > benches/checkpoints/<date>-panic_inventory.tsv

The columns are `path:line`, `class`, `kind` (panic, assert, expect, unwrap, ...), and the text of the line. The
sites are those that `safety_census.py` counts as panics (not `debug_assert`). A class says what would make the site
go away, or why it stays:

  type:<proof>   the failing branch is unrepresentable if a type carried the fact (the proof is named); `type:restructure`
                 is the one that needs no new proof, only a change in how the code is written
  external       what is checked is data from outside the database (a file): a typed error, as the restore's are
  keep:misuse    a user of the API broke its contract (a panic with `#[track_caller]` is the contract)
  keep:internal  an invariant that one module maintains itself, cheap to check, and guarding unsafe code or an algorithm
  keep:limit     a resource limit (more than u32::MAX of something)
  keep:poison    a poisoned lock or a fixed-size conversion that cannot fail
  build          a procedural macro, at the build of the user's crate
  unclassified   not looked at yet

The rules are by file and by what the line says: they are the result of reading the code at the sites, and a site no
rule knows is `unclassified`, which is the count that says how much has not been read.
"""

import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import safety_census as census  # noqa: E402

SITE = re.compile(
    r"\b(panic|unreachable|unimplemented|todo|assert|assert_eq|assert_ne)!\s*[\(\[\{]|\.expect\s*\(|\.unwrap\s*\(\s*\)"
)

# (path regex, text regex, class). The first rule that matches both is the class. The text is the line and the two
# after it (a message is often on the next line).
RULES = [
    # a layout assertion in a `const _` block is a proof at compile time: it cannot panic at run time, so it is not a panic site
    (r"src/(id|error_sizes)\.rs", r"size_of|align_of", "compile-time proof"),
    # --- read one by one (wave 0 of the plan); by what the message says, so that a moved line stays classified
    (r"src/frozen\.rs", r"the two types are not the same size", "keep:poison"),
    (r"src/function\.rs", r"was reached before its database view", "type:identity (storage brand)"),
    (r"src/function\.rs", r"must be persistable", "type:persist capability"),
    (r"src/ingredient\.rs", r"self\.type_id\(\)|Any::type_id\(self\)", "type:typed ingredient index"),
    (r"src/registry\.rs", r"names an entry of the registry", "type:typed ingredient index"),
    (r"src/sync\.rs", r"more threads run at once", "keep:limit"),
    (r"src/table\.rs", r"allocated index does not match", "keep:internal"),
    # the plain door (`foreign_handle`): a handle of another database; the typed door for it is `Session::adopt`
    (r"src/table\.rs", r"it is a handle of another database", "type:identity (storage brand)"),
    # the writer of a page is of the type of its slots (`wrong_page`)
    (r"src/table\.rs", r"the writer of page", "keep:internal"),
    (r"src/zalsa_local\.rs", r"attempted to initialize more slice elements|not all allocated slice elements", "keep:internal"),
    (r"src/table\.rs", r"an inspected slot is an initialized one|unreachable!\(\)", "type:liveness token"),
    (r"src/table\.rs", r"out of bounds access|page has slot type", "type:identity (storage brand)"),
    (r"src/tracked_struct\.rs", r"the free list owns deleted slots", "type:identity (storage brand)"),
    (r"src/tracked_struct\.rs", r"write lock taken", "type:liveness token"),
    (r"src/zalsa\.rs", r"columns are registered on the ingredient of a struct", "type:ingredient capability"),
    (r"src/zalsa\.rs", r"is of a function ingredient", "type:typed ingredient index"),
    (r"src/zalsa\.rs", r"expected_index\.as_u32\(\) as usize", "keep:internal"),
    (r"src/zalsa_local\.rs", r"mismatched push and pop|last_mut\(\)\.unwrap\(\)", "type:protocol token (claim / blocked edge)"),
    (r"src/function/specify\.rs", r"cannot specify a value for a struct that is gone", "type:liveness token"),
    (r"src/function/specify\.rs", r"Assigned\(by_query\) => assert_eq|expected a query assigned by", "type:query origin shape"),
    (r"src/input/input_field\.rs", r"must be persistable", "type:persist capability"),
    (r"src/table/column\.rs", r"a query of the slots of one type is of one struct|a query has no memos in the struct", "type:typed ingredient index"),
    (r"src/table/column\.rs", r"self\.shared\.columns\.get\(\)\.is_none\(\)", "keep:internal"),
    # --- external data: a typed error
    (r"src/(flatten|rows|container|blob|restore|database)\.rs", r"restored set|every number below|built above|trailer|eight bytes|a block fits|fewer than 2\^32 (persisted )?edges|fewer than 4 GiB|fewer than 2\^32 rows|format errors|an ingredient is (saved|restored)|serialization callback|serializer\.take", "external"),
    (r"src/id\.rs", r"invalid `Id`", "external"),
    # --- the capability of an ingredient: a trait that is not for every ingredient
    (r"src/(accumulator|input|tracked_struct)\.rs", r"nothing should ever depend", "type:ingredient capability (depended on)"),
    (r"src/ingredient\.rs", r"validatable outputs|stale outputs|does not allocate pages|only a function has memos|serialize. on ingredient|deserialize. on ingredient|requires_reset_for_new_revision|does \\\s*not overwrite", "type:ingredient capability"),
    (r"src/(accumulator|function|keyed|rows|input/input_field|tracked_struct/tracked_field)\.rs", r"(does|do) not allocate pages", "type:ingredient capability (pages)"),
    (r"src/memo_ingredient_indices\.rs", r"Attempting to construct", "type:ingredient capability (memo mapping)"),
    (r"components/salsa-macro-rules", r"not marked with `persist`", "type:persist capability"),
    (r"src/table/memo\.rs", r"DummyMemo|should never get here", "type:memo types"),
    # --- a cycle head is a function ingredient
    (r"src/function/(execute|maybe_changed_after|sync)\.rs", r"cycle heads? must be|cycle head memo|lock owners must be function", "type:typed ingredient index"),
    # --- the shape of a query origin
    (r"src/zalsa_local\.rs", r"invalid query origin kind|extra_mut\(\)\.unwrap|assigned query origins|QueryOriginKind::Assigned => unreachable|accumulator summaries belong|contribution snapshots belong", "type:query origin shape"),
    # --- identity: the ingredient or the memo is of this storage (L5)
    (r"src/zalsa\.rs", r"belongs to a different|was not registered|should have the ingredient index|is uninitialized|checked_add|u32::MAX|MAX_INDEX|event_callback", "type:identity (storage brand)"),
    (r"src/(function|function/replaced)\.rs", r"belongs to another storage|registered query view must match", "type:identity (storage brand)"),
    (r"src/(views|ownership)\.rs", r"registered database view|cast that was just registered|view|resolver", "type:identity (storage brand)"),
    (r"src/zalsa/exclusive\.rs", r"assert", "type:identity (storage brand)"),
    (r"src/table\.rs", r"is uninitialized", "type:identity (storage brand)"),
    # --- memo types of a table (L2)
    (r"src/table/memo(/storage)?\.rs", r"registered memo type|inconsistent type-id|memo types already|NonNull::new|encode|from_storage_ptr|inline\.index|memo_ptr", "type:memo types"),
    # --- a handle that is made once
    (r"src/function/delete\.rs", r"transferred once|assert_eq", "type:ownership once"),
    (r"src/ownership\.rs", r"publication token|assert", "type:ownership once"),
    # --- the protocol of claims and of the graph of blocked threads
    (r"src/(runtime/dependency_graph|function/sync)\.rs", r"unwrap|expect|panic|assert", "type:protocol token (claim / blocked edge)"),
    # --- misuse of the API
    (r"src/accumulator\.rs", r"outside of an active", "keep:misuse"),
    (r"src/(zalsa_local|function/specify)\.rs", r"can only use .specify|specify. twice|created during the current", "keep:misuse"),
    (r"src/input/singleton\.rs", r"singleton struct may not be duplicated", "keep:misuse"),
    (r"src/tracked_struct\.rs", r"outside of a tracked function|tracked struct is deleted|tracked entry is deleted|identity was reserved|fn is not", "keep:misuse"),
    (r"src/(zalsa_local|attach)\.rs", r"already in use|attach|outside", "keep:misuse"),
    (r"components/salsa-macro-rules/src/unexpected_cycle_recovery\.rs", r"no cycle initial", "keep:misuse"),
    (r"src/session\.rs", r"assert", "keep:misuse"),
    (r"src/(function/backdate|function/fetch|function/maybe_changed_after|runtime|salsa_struct|input)\.rs", r"assert|panic", "keep:misuse"),
    # --- limits
    (r"src/", r"too many cycle iterations|u32::MAX|too large|nonce exhausted|fewer than 2\^32|no room for another page|exhausted|try_from|NonZeroU32::new|NonZeroUsize::new", "keep:limit"),
    # --- locks, and conversions that cannot fail
    (r"src/(sync|storage|revision|nonce)\.rs", r"unwrap|expect", "keep:poison"),
    (r"src/", r"const _|PAGE_LEN|MAX_PAGES|Arc::get_mut|BuildHasher|checked", "keep:poison"),
    # --- procedural macros
    (r"components/salsa-macros/", r"", "build"),
]


# The sites that were read one by one, by `path:line`, with the start of the line as it was read: if the line is not
# that any more, the site is `unclassified` again and has to be read again.
OVERRIDES = {
    "src/active_query.rs:74": ("assert!(self.input_outputs.is_empty())", "keep:internal"),
    "src/active_query.rs:564": ("assert_eq!(push_len, self.len()", "keep:internal"),
    "src/attach.rs:106": ("panic!(", "keep:misuse"),
    "src/cycle.rs:410": ("assert_eq!(", "keep:internal"),
    "src/flatten.rs:282": ("_ => unreachable!(\"chunks of two\")", "type:restructure"),
    "src/function.rs:855": ("panic!(", "type:identity (storage brand)"),
    "src/function.rs:1998": ("assert!(", "type:persist capability"),
    "src/hash.rs:21": ("unreachable!(\"`TypeId` calls", "keep:internal"),
    "src/ingredient.rs:691": ("assert_eq!(", "type:typed ingredient index"),
    "src/ingredient.rs:726": ("assert_eq!(", "type:typed ingredient index"),
    "src/interned.rs:1085": ("assert!(last_interned_at < current_revision)", "keep:internal"),
    "src/interned.rs:1108": ("cursor.remove().unwrap()", "keep:internal"),
    "src/interned.rs:1139": (".unwrap_or_else(|_| panic!(\"interned value in LRU", "keep:internal"),
    "src/interned.rs:1177": ("assert_eq!(", "type:shard member"),
    "src/interned.rs:1504": ("panic!(", "keep:misuse"),
    "src/rows.rs:377": (".unwrap_or_else(|_| unreachable!(\"kept under its own type", "type:typed map"),
    "src/rows.rs:795": (".expect(\"kept under its own type", "type:typed map"),
    "src/table.rs:424": ("assert_eq!(", "keep:internal"),
    "src/table.rs:775": ("assert!(", "type:typed page"),
    "src/table.rs:864": ("panic!(", "type:typed page"),
    "src/table.rs:885": ("unreachable!()", "keep:internal"),
    "src/table.rs:889": ("unreachable!()", "keep:internal"),
    "src/table.rs:893": ("unreachable!()", "keep:internal"),
    "src/tracked_struct.rs:757": (".expect(\"the free list owns", "type:identity (storage brand)"),
    "src/tracked_struct.rs:1642": ("None => panic!(", "keep:misuse"),
    "src/views.rs:261": ("assert_eq!(", "type:identity (storage brand)"),
    "src/views.rs:299": ("panic!(", "type:identity (storage brand)"),
    "src/zalsa.rs:480": (".unwrap_or_else(|_| unreachable!(\"an extension is stored", "type:typed map"),
    "src/zalsa.rs:889": ("assert_eq!(", "keep:internal"),
    "src/zalsa_local.rs:255": ("let made = NonNull::from(&**slots.last().expect(", "type:restructure"),
    "src/zalsa_local.rs:1562": ("allocation: NonNull::new(allocation).unwrap()", "type:restructure"),
    "src/zalsa_local.rs:2070": ("assert!(", "keep:internal"),
    "src/zalsa_local.rs:2095": ("assert_eq!(", "keep:internal"),
    "src/zalsa_local.rs:2476": ("assert_eq!(stack.len(), self.push_len", "keep:internal"),
    "src/zalsa_local.rs:2477": ("f(stack.last_mut().unwrap())", "type:protocol token (claim / blocked edge)"),
    "src/accumulator/accumulated.rs:86": ("Ok(self.as_dyn_any().downcast_ref().unwrap())", "type:typed map"),
    "src/accumulator/accumulated.rs:92": (".unwrap()", "type:typed map"),
    "src/accumulator/accumulated.rs:147": ("Ok(decoded.as_dyn_any().downcast_ref().unwrap())", "type:typed map"),
    "src/function/execute.rs:885": ("unreachable!(", "type:protocol token (claim / blocked edge)"),
    "src/function/execute.rs:897": ("let last_provisional_value = last_provisional_value.expect(", "type:protocol token (claim / blocked edge)"),
    "src/function/execute.rs:1287": ("panic!(", "keep:internal"),
    "src/function/execute.rs:1500": ("assert!(provisional_status.is_provisional())", "keep:internal"),
    "src/function/execute.rs:1513": ("assert_eq!(", "keep:internal"),
    "src/function/execute.rs:1747": ("panic!(", "keep:misuse"),
    "src/function/execute.rs:1784": ("assert!(", "keep:internal"),
    "src/function/memo.rs:418": ("assert_eq!(", "type:memo types"),
    "src/function/memo.rs:1255": ("(None, None) => panic!(", "type:persist capability"),
    "src/function/outputs.rs:81": ("assert!(", "type:identity (storage brand)"),
    "src/function/save.rs:304": ("ordered_keys.push(keys[entry].take().expect(", "keep:internal"),
    "src/function/specify.rs:173": ("QueryOriginRef::Assigned(by_query) => assert_eq!", "type:query origin shape"),
    "src/function/specify.rs:174": ("_ => panic!(", "type:query origin shape"),
    "src/function/eviction/sieve.rs:314": (".expect(\"non-empty resident queue\")", "keep:internal"),
    "src/function/eviction/sieve.rs:463": (".expect(\"SIEVE state page should be allocated\")", "keep:internal"),
    "src/function/eviction/sieve.rs:731": (".expect(\"state-page directory should cover", "keep:internal"),
    "src/input/input_field.rs:83": ("assert!(", "type:persist capability"),
    "src/input/input_field.rs:134": ("unreachable!(\"input fields do not allocate pages\")", "type:ingredient capability (pages)"),
    "src/tracked_struct/slot.rs:245": (".unwrap();", "type:ownership once"),
    "src/tracked_struct/slot.rs:338": (".expect(\"the write guard owns", "type:ownership once"),
    "src/tracked_struct/slot.rs:459": (".expect(\"the free-slot owner excludes", "type:ownership once"),
    "src/zalsa.rs:422": (".expect(\"memo types are registered on", "type:typed ingredient index"),
    "src/zalsa.rs:575": (".expect(\"the key of a memo is of a function ingredient\")", "type:typed ingredient index"),
    "src/zalsa/exclusive.rs:850": (".unwrap()", "type:typed ingredient index"),
    "src/zalsa/exclusive.rs:1037": ("let done = stack.pop().expect(", "type:restructure"),
    "components/salsa-macro-rules/src/setup_input_struct.rs:368": ("Self::try_get(db).unwrap()", "keep:misuse"),
}


def override_for(path, line, shown):
    """The class read for the site that is nearest to where it was read (code above it moves the line), if the
    line still starts as it did and no nearer site of the same start has taken it."""
    best = None
    for key, (start, klass) in OVERRIDES.items():
        kpath, kline = key.rsplit(":", 1)
        distance = abs(int(kline) - line)
        if kpath == path and shown.startswith(start) and distance <= 40:
            if best is None or distance < best[0]:
                best = (distance, klass)
    return best[1] if best else None


def classify(path, text, line=0, shown=""):
    override = override_for(path, line, shown)
    if override:
        return override
    for path_re, text_re, klass in RULES:
        if re.search(path_re, path) and re.search(text_re, text):
            return klass
    return "unclassified"


def kind_of(line):
    m = re.search(r"\b(panic|unreachable|unimplemented|todo|assert|assert_eq|assert_ne)!", line)
    if m:
        return m.group(1)
    return "expect" if ".expect" in line else "unwrap"


def main(roots):
    for root in roots:
        for dirpath, dirnames, filenames in sorted(os.walk(root)):
            dirnames[:] = sorted(d for d in dirnames if d not in ("target", ".git"))
            for f in sorted(filenames):
                path = os.path.join(dirpath, f)
                if not f.endswith(".rs") or census.skipped(path):
                    continue
                raw = open(path, encoding="utf-8", errors="replace").read()
                lines = raw.split("\n")
                text = census.blank_test_code(census.blank_comments_and_literals(raw))
                for i, line in enumerate(text.split("\n")):
                    if not SITE.search(line):
                        continue
                    shown = lines[i].strip()
                    window = " ".join(x.strip() for x in lines[i : i + 3])
                    print(f"{path}:{i + 1}\t{classify(path, window, i + 1, shown)}\t{kind_of(line)}\t{shown[:150]}")


if __name__ == "__main__":
    main(sys.argv[1:])
