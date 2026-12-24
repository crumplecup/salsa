#!/bin/zsh
# Runs each case of the persistence benches once, natively, and prints how long it took (setup included). One case to a process, as a
# storage is one to a process; for instruction counts use the checkpoint scripts. Needs the benches built:
#
#   cargo bench --features persistence --bench persistence --bench memo_layers --bench spill --bench accumulator_persistence --no-run
set -e
zmodload zsh/datetime
cd "${0:A:h}/.."
bin() { # the newest executable of a bench, from cargo
  cargo bench --features persistence --bench $1 --no-run --message-format=json 2>/dev/null |
    python3 -c "import sys,json
for l in sys.stdin:
    try: m=json.loads(l)
    except Exception: continue
    if m.get('reason')=='compiler-artifact' and m.get('executable') and 'bench' in m['target']['kind']: print(m['executable'])" | tail -1
}
work=$(mktemp -d "${TMPDIR:-/tmp}/persistence-benches.XXXXXX")
run() { s=$EPOCHREALTIME; "$@" >/dev/null 2>&1; printf '%-24s %-30s %6.0f ms\n' "${${1:t}%%-*}" "${2} ${3}" $(( (EPOCHREALTIME - s) * 1000 )); }

for cells in 256 2048; do
  p=$(bin persistence)
  $p snapshot $cells $work/p.bin; $p snapshot_segments $cells $work/ps.bin
  for c in save save_segments read_live; do run $p $c $cells; done
  for c in save_restored_unread restore first_read_after_restore verify_after_restore verify_after_edit verify_by_closure_after_edit; do run $p $c $cells $work/p.bin; done
  run $p restore_segments $cells $work/ps.bin
  a=$(bin accumulator_persistence)
  $a snapshot $cells $work/a.bin
  for c in save collect_live; do run $a $c $cells; done
  run $a restore $cells $work/a.bin; run $a collect_after_restore $cells $work/a.bin
  m=$(bin memo_layers); for c in flip_by_running_again record_layer flip_by_swapping_layer; do run $m $c $cells; done
  sp=$(bin spill); for c in spill spill_again read_resident read_back; do run $sp $c $cells; done
done
command rm -rf $work
