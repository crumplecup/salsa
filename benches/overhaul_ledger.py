#!/usr/bin/env python3
"""The overhaul ledger: every struct field and static in non-test `src` that stands for a state that the type system should hold.

The four clusters are mutexes, `Option`s, `bool`s (and `AtomicBool`s) and process-wide statics, plus the cells that hide the same things. Each site is found
by reading the source (test modules are left out), and each is given a disposition by the rules below, so the ledger is checkable and every site has a reason:

  remove  goes with a redesign (the machine is named), nothing replaces the field itself
  state   becomes a state enum or a type parameter of its owner
  token   becomes a proof that is made where the fact is checked, once
  latch   a one-way dirty flag, held by a residue state per ingredient
  config  an options value, not a field of the state
  move    a counter of the storage, not of the process
  data    a value that is honestly optional or an aggregate: reviewed and kept
  keep    kept on purpose, with the reason in the note

Run from the repository root:  python3 -I benches/overhaul_ledger.py [--tsv | --summary | --markdown | --unassigned]
"""
import collections
import glob
import re
import sys

def strip_tests(t):
    out=[];i=0
    lines=t.split('\n')
    res=[];skip=0;depth=0;pending=False
    k=0
    while k<len(lines):
        l=lines[k]
        if re.match(r'\s*#\[cfg\((all\()?test\b',l) and not skip:
            # skip attribute block then the item
            j=k+1
            while j<len(lines) and lines[j].strip().startswith('#['): j+=1
            if j<len(lines) and re.match(r'\s*(pub(\([^)]*\))?\s+)?mod\b',lines[j]):
                d=0;started=False
                while j<len(lines):
                    d+=lines[j].count('{')-lines[j].count('}')
                    if '{' in lines[j]: started=True
                    j+=1
                    if started and d<=0: break
                k=j;continue
        res.append(l);k+=1
    return '\n'.join(res)
def code_lines(t):
    return [l for l in t.split('\n') if not re.match(r'\s*(//|\*|/\*)',l)]

rows=[]
seen=set()
cur_enum=False
pending_enum=False
decl=re.compile(r'^\s*(pub(\([^)]*\))?\s+)?(struct|enum|union)\s+(\w+)')
field=re.compile(r'^\s*(pub(\([^)]*\))?\s+)?(\w+):\s*(.+?),?\s*$')
static=re.compile(r'^\s*(pub(\([^)]*\))?\s+)?static\s+(mut\s+)?(\w+)\s*:\s*(.+?)\s*=')
for f in sorted(glob.glob('src/**/*.rs',recursive=True)):
    lines=strip_tests(open(f).read()).split('\n')
    cur=None;depth=0;last_doc='';pending=None
    for n,l in enumerate(lines):
        s=l.strip()
        if s.startswith('///') or s.startswith('//!'): last_doc=s.lstrip('/ ').strip()[:90]; continue
        m=static.match(l)
        if m: rows.append(('static',f,m.group(4),m.group(4),m.group(5)[:60],last_doc)); last_doc=''; continue
        d=decl.match(l)
        if d and not s.endswith(';') and '(' not in s.split(d.group(4),1)[1][:1]:
            pend=d.group(4)
            if '{' in l:
                cur=pend;cur_enum=d.group(3)=='enum';depth=l.count('{')-l.count('}');last_doc='';pend=None;continue
            else:
                pending=pend;pending_enum=d.group(3)=='enum';continue
        if 'pending' in dir() and pending and not cur:
            if '{' in l:
                cur=pending;cur_enum=pending_enum;depth=l.count('{')-l.count('}');pending=None;last_doc='';continue
            if s.endswith(';'): pending=None
        if cur:
            depth+=l.count('{')-l.count('}')
            if depth<=0: cur=None;continue
            if depth==(2 if cur_enum else 1):
                fm=field.match(l)
                if fm and not s.startswith('#'):
                    name,ty=fm.group(3),fm.group(4)
                    kind=None
                    if re.match(r'Option<',ty): kind='option'
                    elif ty=='bool': kind='bool'
                    elif re.search(r'AtomicBool',ty): kind='atomicbool'
                    elif re.match(r'(CachePadded<)?(crate::sync::atomic::|std::sync::atomic::|atomic::)?(Atomic(U8|U16|U32|U64|Usize|I8|I16|I32|I64|Isize)|OptionalAtomicRevision|AtomicRevision|AtomicDurability|AtomicInputAccumulatedValues)\b',ty): kind='atomic'
                    elif re.search(r'\b(Mutex|RwLock)<',ty): kind='lock'
                    elif re.search(r'\b(OnceLock|OnceCell|Cell|RefCell|UnsafeCell)<',ty): kind='cell'
                    if kind and cur_enum: cur_name=cur+'::'
                    if kind and (kind in('atomic',) or cur_enum) and (kind,f,cur,name) in seen: kind=None
                    if kind and (kind in('atomic',) or cur_enum): seen.add((kind,f,cur,name))
                    if kind: rows.append((('variant-'+kind) if cur_enum and kind in('option','bool') else kind,f,cur,name,ty[:60],last_doc))
                last_doc=''

R=[
# ---- the fetch path (fetch.md)
(r'execute.rs\|KeptView\|holds_value','state','E8 shift K','fetch.md: the form of the kept result, read through the view'),
(r'execute.rs\|KeptView\|reclaimable','state','R2 record','fetch.md: Reclaim::{Free, Borrowed}, made where the slot\'s claim is looked at'),
(r'execute.rs\|KeptView\|has_saved','remove','E4 fetch','fetch.md: read only in a WARN message; the message asks the Kept'),
(r'execute.rs\|Search\|(persist|needs_value)','state','E4 fetch','fetch.md: Need::{Value, Metadata}; Value exists only for a persisting query'),
(r'execute.rs\|Search\|old_has_outputs','state','E4 fetch','fetch.md: Prior::{Bare, Made}'),
(r'execute.rs\|Searched\|','state','E4 fetch','fetch.md: Searched::{Missing, ByReads, BySnapshot}'),
(r'execute.rs\|PreviousIteration\|','state','E4 fetch','fetch.md: Previous::{AsProvisional, Rerun}'),
(r'memo.rs\|(MemoRef|TracingDebug)\|has_value','state','E4 fetch','fetch.md: MemoRef::{Valued, Valueless}'),
(r'active_query.rs\|ActiveQuery\|stopped','state','E4 stops','fetch.md 2: a cross-frame signal that user code cannot swallow; Standing::{Running, Refused} and a Refusal token that abandon takes and complete does not'),
(r'zalsa_local.rs\|ZalsaLocal\|why','data','E4 stops','fetch.md 2: history of the last stop, kept after the frame is gone (session.why())'),
# ---- second pass: numeric atomics and enum-variant fields
(r'(accumulator_graph|scalar_reads|contribution_snapshot)\.rs\|[A-Za-z]*\|(resolved|built|headers)','remove','E11 pass caches','a count of what this pass has built, owned by the pass'),
(r'active_query.rs\|QueryCompletion\|accumulated_inputs','keep','data','a completed verification result moving into the revisions: a two-state value in an atomic'),
(r'singleton.rs\|Singleton\|index','keep','R1 input','a create-once word: Absent or the id; one transition, a compare-exchange (input/singleton.rs unread beyond the field)'),
(r'interned.rs\|Value\|durability|tracked_struct.rs\|Value\|(durability|generation)','keep','data','a value read in the shared phase and written at publication: data, in an atomic'),
(r'interned.rs\|Value\|pins','state','R3 interned','Pins as a count with PinsFull, interned.md'),
(r'interned.rs\|LruEntry\|last_interned_at','remove','R3 interned','the LRU list becomes per-revision logs, interned.md'),
(r'nonce.rs\|NonceGenerator','keep','G1 identity','the issuer of identity: a monotone counter'),
(r'revision.rs\|(Optional)?AtomicRevision\|data','keep','data','the wrapper types themselves: a revision in a word, with absence as its encoding'),
(r'runtime.rs\|Runtime\|cancellation_count|session.rs\|Movement\|raised','state','E7 cancellation','a cancellation state as a count or a level: one enum'),
(r'table.rs\|Page\|allocated|table/column.rs\|(PageVisits|Shared)\||wishing_tree.rs\|Pool\|(open|cursor)','keep','A1 pool','a monotone cursor of a wait-free allocator'),
(r'protected.rs\|Protected\|stamp','state','R2 record','the slot state in a word: Free, Held or Live(revision)'),
(r'zalsa_local.rs\|QueryRevisions\|accumulated_inputs','keep','data','a verification result in the shared phase: a two-state value in an atomic'),
(r'zalsa_local.rs\|QueryRevisions\|flags','state','E3 revisions cluster','revisions.md M4: four facts of three machines'),
(r'edge_cells.rs\|','keep','edge cells','a key of an edge in words: honest data (edge_cells.rs unread in depth)'),
(r'execute.rs\|QueryExecutionOutcome\|outer','state','E4 fetch','an outcome that holds an Option is two outcomes (execute.rs)'),
(r'save.rs\|Facts\|','state','S3 save','save.md V1: Form and Bytes as enums, Bytes::Hold the proof'),
(r'save.rs\|TableOf\|appended','state','S3 save','save.md V3: TakenAppended as its own variant'),
(r'round.rs\|Start\|(reused|above)','state','E3 round','Start is a sum of cases with optionals: one variant per case'),
(r'zalsa_local.rs\|(DetachedOrigin|Decoded)\|untracked','state','E3 revisions cluster','revisions.md M1: the origin kind as one enum'),
(r'zalsa_local.rs\|Decoded\|extra','state','E3 revisions cluster','revisions.md M2: extra present or not is a variant'),
# ---- statics
(r'database.rs\|CLAIMED',            'remove','G1 identity','the process claim: identity by nonce and session brand, no singleton'),
(r'zalsa.rs\|NONCE',                 'keep','G1 identity','the one issuer of identity: a monotone counter; exhaustion is a Result at the grant'),
(r'statistics.rs\|LAST_',            'remove','S3 save report','returned by the save/restore as a report value'),
(r'tracked_struct.rs\|DEAD_READS',   'move','statistics','a counter of the storage, not of the process'),
(r'variants.rs\|(DECODED|ENCODED|MARKED)','move','statistics','counters of the storage, returned by the operation'),
# ---- regime shift (shift.md)
(r'layers.rs\|(Layers|Cold)\|',      'remove','E8 shift','Layers is five lifetimes: shift.md machines W, D, K, C'),
(r'delete.rs\|Log\|',                'remove','E8 shift','the window capture: append-only log owned by the window (W, Q1)'),
(r'function.rs\|IngredientImpl\|(variants|staged_slots)','remove','E8 shift','K: kept results owned by the claim; staged_slots is an out-parameter returned by the partition'),
(r'execute.rs\|VariantSearch\|variants','remove','E8 shift','a borrow of the kept-results lock'),
(r'zalsa.rs\|(MemoLayer\|(body|storage)|Zalsa\|held_layers|Zalsa\|layer_recording)','remove','E8 shift','Shelf is a plain owned value (dead registry); the window is one enum'),
(r'variants.rs\|Kept\|',             'state','E8 shift K','Kept::{Saved, Held, Both} and Age'),
(r'save.rs\|KeptRef\|',              'state','E8 shift K','reads the Kept enum'),
(r'(tracked_struct/slot.rs\|(SlotMetadata|ReadSlot)\|dormant|tracked_struct.rs\|(Value|Parts)\|dormant)','state','E8 shift C','Slot<Live|Dormant{key}>'),
(r'tracked_struct.rs\|IngredientImpl\|(kept|keeping|cloner)','state','E8 shift F','the struct\'s Configuration says whether it is shelved; no runtime registration'),
# ---- interned (interned.md)
(r'interned.rs\|(IngredientImpl\|(shards|restored_pins)|RevisionQueue\|lock)','remove','R3 interned','insert-only index + sweep at the boundary; restored_pins travels in the Restoration'),
(r'interned.rs\|Value\|fields',      'remove','R3 interned','the fields are a pool cell'),
(r'interned.rs\|Value\|changed',     'latch','S residue','residue.md R2: one Latch, cause named'),
# ---- tracked struct record (R2)
(r'tracked_struct.rs\|IngredientImpl\|(has_deferred|has_restored|deferred_deletions|restored)','remove','R2 record','the lists are typed by the claim; has_* mirrors go'),
(r'tracked_struct.rs\|Value\|changed|tracked_struct/slot.rs\|SlotMetadata\|changed|tracked_struct.rs\|Parts\|changed','latch','S residue','residue.md R2: one Latch, cause named'),
(r'protected.rs\|Protected\|contents','remove','R2 record','pool cell per field'),
(r'protected.rs\|Claim\|held',       'state','R2 record','Slot<Free|ReadLocked|Held|Deleted>'),
(r'tracked_struct.rs\|Parts\|updated_at','state','R2 record','Live(rev) or Deleted: the stamp is the state'),
(r'tracked_struct.rs\|TrackedEntry\|(id|active)|tracked_struct.rs\|TrackedStructEntry\|existing_id','keep','R2 record','a true 2x2 (read in the log); the counter role sharing entry zero is the defect'),
(r'tracked_struct.rs\|Updated\|identity_changed','token','R2 record','Updated::{Same, IdentityChanged} as the outcome of the update exchange'),
# ---- persistence residue / dirty latches
(r'generation.rs\|(Touched|Dirty)\|', 'latch','S residue','residue.md R2-R4: Standing::{Unarmed, Armed, Changed(cause)}; the first-touch Mutex and the written-key Mutex go'),
(r'keyed.rs\|KeyedIngredient\|changed_since_restore','latch','S residue','residue.md R2: one Latch, cause named'),
(r'keyed.rs\|KeyedIngredient\|table','state','keyed','Table state machine (unread)'),
(r'database.rs\|Segment\|unchanged', 'state','S2 restore','Segment::{Unchanged, Changed}'),
# ---- cancellation / ownership / eviction / claims
(r'runtime.rs\|Runtime\|revision_cancelled','state','E7 cancellation','Running->Requested->Draining->Exclusive'),
(r'execute.rs\|DisableLocalCancellationGuard','state','E7 cancellation','a saved mode restored by an armed guard'),
(r'ownership.rs\|',                  'state','E9 ownership','Unowned->Member(Publication)->Retired'),
(r'eviction/lru.rs\|Lru\|set|eviction/sieve.rs\|Sieve\|state|eviction.rs\|Limits|eviction/sieve.rs\|Sieve\|forgotten','state','E10 eviction','policy state per slot, run at the exclusive boundary'),
(r'eviction/lru.rs\|Lru\|capacity',  'state','E10 eviction','Capacity::{Unbounded, Bounded(n)}'),
(r'custody.rs\|Custody\|parked|custody.rs\|Freeing\|waited|custody.rs\|Want|custody.rs\|Mark\|alone|custody.rs\|Parked|custody.rs\|Claims\|lost_from','state','C1 claim','Parked::{Waiting, Robbed, Panicked}, Lost as a state; blocking confined to Bed'),
(r'custody.rs\|Freeing\|telling|sync.rs\|ClaimGuard\|mark|delete.rs\|BuryOnDrop\|dead|scratch.rs\|Returned\|value','keep','armed idiom','a linear proof consumed in Drop; the alternative is ManuallyDrop::take (unsafe)'),
(r'storage.rs\|Coordinate\|clones',  'keep','G5 blocking','inherent wait: cancel_others counts handles'),
# ---- engine: revisions, frames, stops
(r'zalsa_local.rs\|ZalsaLocal\|why|active_query.rs\|ActiveQuery\|stopped','state','E4 stops','a stop with a reason and a stop that says retry are two types'),
(r'zalsa_local.rs\|ZalsaLocal\|learnt','token','E3 round','Learnt is a proof: armed until used'),
(r'zalsa_local.rs\|(QueryRevisionsExtraInner|MappedQueryRevisions|SavedRevisions)\||active_query.rs\|(QueryCompletion|ActiveQuery\|untracked_read|ActiveQuery\|ownership)','state','E3 revisions cluster','revisions.md: M1 origin kind, M2 extra, M3 contributions, M4 standing, M5 wire'),
(r'cycle.rs\|Completion|anchored.rs\|Anchor\|converged','token','E3 round','the Converged token, carried and not mirrored'),
(r'active_query.rs\|(Link\|up)|round.rs\|Round\|parent|zalsa_local.rs\|Local\|below','data','list end','the end of a stack of links: a recursive enum would be the same value'),
(r'active_query.rs\|Pending\|pools', 'state','E3 revisions cluster','Pending is a phase of the completion'),
(r'active_query.rs\|CapturedHead\|iteration','state','E3 round','Head::{Plain, Iterating(n)}'),
(r'zalsa_local.rs\|DbLocal\|called_from|backdate.rs\|BackdateViolation|spill/error.rs\|SpillErrorInner|certify.rs\|Pass','data','diagnostics','error and diagnostic detail'),
# ---- verification / certify
(r'function.rs\|CertifyView\|(edges|unshown)','state','E5 certify (P5/P6)','Certify::{Edges, Unshown(reason)}: a sum, not two Options'),
(r'function.rs\|CertifyView\|valid_by_durability|flatten.rs\|Closure\|trusted','token','E5 certify (P5/P6)','the Certified proof'),
(r'flatten.rs\|EdgeFlattener\|(owner|met_no_memo)|flatten.rs\|SetVerdicts','state','S2 restore / flatten','a walk returns Complete|Incomplete; the flattener is owned by the pass'),
(r'flatten.rs\|EdgeFlattener\|(diagnostics|localize_micros)','config','diagnostics','an options value, not a field of the state'),
# ---- execute / memo facts derived from enums
(r'execute.rs\|KeptView|execute.rs\|Search|memo.rs\|(MemoRef|TracingDebug)\|has_value|execute.rs\|PreviousIteration|execute.rs\|Searched','token','E4 fetch','derivable from Residence/Kept: read once at the boundary'),
(r'memo.rs\|Spilled\|(from_state|saved_as_current)','state','S4 spill','Origin::{Made, Restored{as_current}}'),
(r'memo.rs\|(MappedMemo|Spilled\|restored)','state','S3 save','Saving vs Verifying as the type of the pass'),
# ---- save / container / spill / rows
(r'save.rs\|(Looking|Looked|Writer)\|(plan|keeping|shares)','state','S3 save','save.md V1-V4: Keep verdict, Plan enum, TableOf reasons, Tally separate from state'),
(r'save.rs\|Looking\|(tally_kinds|counting_use|explain)|spill.rs\|SpillBatch\|ignore_encode_errors|zalsa/exclusive.rs\|DropValue\|include_persisted','config','S3 save','SaveOptions'),
(r'function.rs\|SaveReport|function.rs\|SavedVariant|save.rs\|VariantParts','state','S3 save','the report carries its facts as states'),
(r'function.rs\|IngredientImpl\|restored_sets','state','S2 restore','Restored or not is the ingredient\'s Residue'),
(r'save.rs\|SaveContext','keep','S3 save','serde-imposed: Serialize returns S::Error, whose only constructor is custom(msg), so a typed error is stashed; ends when ingredient bodies stop going through serde (save.md Q1 ii)'),
(r'spill.rs\|SpillCounters','remove','S3 save','a save that returns a report and carries its typed error'),
(r'zalsa.rs\|Zalsa\|save_flattener','remove','S3 save','owned by the save'),
(r'zalsa/exclusive.rs\|(RetireOwned|SpillTransaction)','state','S4 spill','Prepared->Flushed as types'),
(r'zalsa/exclusive.rs\|Frame','data','traversal','a found flag of a traversal frame'),
(r'container.rs\|(Chunk|ChunkInfo)\|skippable|container.rs\|IngredientSave\|copied|container.rs\|Writer\|onto_last','state','S7 container','Chunk::{Essential, Skippable}, Origin::{Copied, Written}'),
(r'container.rs\|(SavedFile\|file|ContainerSink)','keep','S7 container','file handle and previous file: unread, kept until the container is read'),
(r'set_table.rs\|Table\|packed','state','S6 set tables','Packed|Unpacked as types of the table'),
(r'rows.rs\|','state','S1 rows','a traversal salsa owns end to end (decided: RefCell imposed by serde)'),
(r'accumulator/accumulated_map.rs\|Saved\|decode_lock','remove','S2 restore','decode once at restore: a state, not a lock'),
(r'storage_layout.rs\|Wired\|pending','remove','setup','a setup cell filled once'),
# ---- pass caches and aggregates (keep pass)
(r'(accumulator_graph|contribution_snapshot|scalar_reads)\.rs\|[A-Za-z]*\|nodes|variants.rs\|KeepPass','remove','E11 pass caches','owned by the pass (&mut) or one per thread and joined'),
(r'accumulator_graph.rs\|AccumulatorGraph\|(shared|retain_native)','state','E11 pass caches','Retain::{Native, Bypass} and the pass\'s table'),
(r'(accumulator_graph.rs\|(Node|Below)|contribution_snapshot.rs\||variants.rs\|(ReadNode|Read\||TrackedOutputs))','data','aggregates','subtree facts combined by OR: a semilattice value; persistable/has_outputs become tokens at the save boundary'),
(r'accumulated.rs\|AccCell','keep','pool cell','once-written cell'),
# ---- allocation
(r'table/owned.rs|table/column.rs\|Shared\|queries|wishing_tree.rs\|Lane','keep','A1 pool','the pool cell and a thread marker'),
(r'table.rs\|Table\|non_full_pages','remove','A3 table','lanes owned by the writer'),
# ---- storage phase
(r'zalsa.rs\|Zalsa\|(events|has_accumulators)','state','G1 identity','Staged|Live zalsa as two types; has_accumulators is a const of the jars'),
(r'zalsa.rs\|Decode\|deserializer','keep','armed idiom','consumed once'),
(r'input/setter.rs\|SetterImpl\|durability','state','R1 input','builder typestate: WithDurability'),
(r'ingredient_at.rs\|','state','typed ops','Op as a family of typed operations, not one struct with optional parameters'),
(r'function.rs\|SerializeIngredient\|errors','state','S3 save','save.md V5 and Q2: the save owns its errors; the stash stays until ingredient bodies leave serde'),
(r'round.rs\|Round\|cells','state','E3 round','cells exist once a head is met: a phase of the round'),
(r'scratch.rs\|ScratchCell','state','scratch (unread)','per-handle scratch reached through & with Cell: owned by the Local (&mut) instead; the epoch is a type of the restore'),
(r'zalsa_local.rs\|Parked\|pooled','state','E1 session','a handle\'s pooled state is lent to a session and returned: Idle|Lent'),
(r'zalsa_local.rs\|ActiveQueryGuard\|link','state','E2 frame','the guard\'s link is present once it runs: Fresh|Running already exist'),
(r'database.rs\|(SegmentHeader|IngredientInfo|SlotInfo)','data','diagnostics','inspection output: unknown is a value of the report'),
(r'scalar_reads.rs\|Open\|key|zalsa_local.rs\|DbLocal','data','diagnostics','traversal detail'),
]


def ledger():
    out, missing = [], []
    for kind, f, struct, name, ty, doc in rows:
        key = "%s|%s|%s" % (f.replace('src/', ''), struct, name)
        for pat, disp, mach, note in R:
            if re.search(pat, key):
                out.append((kind, f, struct, name, disp, mach, note))
                break
        else:
            missing.append((kind, key, ty))
    return out, missing


if __name__ == '__main__':
    out, missing = ledger()
    mode = sys.argv[1] if len(sys.argv) > 1 else '--summary'
    if mode == '--tsv':
        print('kind\tfile\tstruct\tfield\tdisposition\tmachine\tnote')
        for r in out:
            print('\t'.join(r))
    elif mode == '--markdown':
        kinds = [('lock', 'mutex / rwlock'), ('cell', '`OnceLock` / `Cell` / `UnsafeCell`'), ('atomicbool', '`AtomicBool` (a flag in disguise)'), ('atomic', 'numeric / optional atomic'), ('bool', '`bool` field'), ('option', '`Option` field'), ('variant-bool', '`bool` in an enum variant'), ('variant-option', '`Option` in an enum variant'), ('static', 'process-wide static')]
        disps = ['remove', 'state', 'token', 'latch', 'config', 'move', 'data', 'keep']
        c = collections.Counter((r[0], r[4]) for r in out)
        print('| Cluster | ' + ' | '.join(disps) + ' | total |')
        print('|---|' + '---|' * (len(disps) + 1))
        for k, label in kinds:
            cells = [str(c[(k, d)]) if c[(k, d)] else '' for d in disps]
            print('| %s | %s | **%d** |' % (label, ' | '.join(cells), sum(c[(k, d)] for d in disps)))
        tot = [sum(c[(k, d)] for k, _ in kinds) for d in disps]
        print('| **all** | ' + ' | '.join('**%d**' % x for x in tot) + ' | **%d** |' % sum(tot))
    elif mode == '--unassigned':
        for m in missing:
            print(m)
        sys.exit(1 if missing else 0)
    else:
        print('sites %d, unassigned %d' % (len(out) + len(missing), len(missing)))
        kinds = ['lock', 'cell', 'atomicbool', 'atomic', 'bool', 'option', 'variant-bool', 'variant-option', 'static']
        disps = ['remove', 'state', 'token', 'latch', 'config', 'move', 'data', 'keep']
        c = collections.Counter((r[0], r[4]) for r in out)
        print('%-15s' % '' + ''.join('%-8s' % d for d in disps) + 'total')
        for k in kinds:
            print('%-15s' % k + ''.join('%-8d' % c[(k, d)] for d in disps) + str(sum(c[(k, d)] for d in disps)))
