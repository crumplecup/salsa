#!/bin/zsh
# Instruction counts of the persistence_gain cases, for a checkpoint: what a restore, an edit after a restore, a
# live edit, a save and a start from nothing cost, in instructions, which are the same from one run to the next.
#
# usage: benches/checkpoint.sh BIN LABEL > counts.tsv
#
# BIN is the persistence_gain bench built with one codegen unit, so that the layout of the code does not move the
# counts, from the commit being measured:
#
#   CARGO_PROFILE_BENCH_CODEGEN_UNITS=1 cargo bench --features persistence --bench persistence_gain --no-run
#
# One case to a process (a storage is one to a process), and only the timed part of each is counted (the set-up is not):
# `timed_*` for all but save, which counts the fn `save`. A case that restores reads a state that an earlier process wrote
# (`snapshot`), which is not counted. A line is `LABEL<TAB>case<TAB>instructions`.
bin=$1; label=$2
[ -x "$bin" ] || { echo "usage: $0 BIN LABEL" >&2; exit 1; }
tmp=$(mktemp -d "${TMPDIR:-/tmp}/checkpoint.XXXXXX") || exit 1

count() { # name, toggle pattern, mode and its arguments
  name=$1; toggle=$2; shift 2
  valgrind --tool=callgrind --callgrind-out-file=$tmp/out --collect-atstart=no --toggle-collect="$toggle" \
    $bin "$@" >/dev/null 2>$tmp/err
  n=$(awk '/Collected/ {print $NF}' $tmp/err)
  [ -n "$n" ] || { echo "no count for $name" >&2; return 1; }
  printf '%s\t%s\t%d\n' "$label" "$name" $n
}

timed='*persistence_gain::timed_*'
for work in 0 1000 20000; do
  $bin snapshot $work $tmp/state-$work || exit 1
  count "scratch::$work" "$timed" scratch $work
  count "restore_unchanged::$work" "$timed" restore_unchanged $work $tmp/state-$work
  count "save_all::$work" '*persistence_gain::save' save_all $work
done
for case in "0 10 1%" "1000 10 1%" "1000 100 10%" "1000 1000 100%"; do
  set -- ${=case}
  count "restore_then_edit::work $1 changed $3" "$timed" restore_then_edit $1 $2 $tmp/state-$1
  count "live_incremental::work $1 changed $3" "$timed" live_incremental $1 $2
done
command rm -rf "$tmp"
