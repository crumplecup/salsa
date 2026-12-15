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
# Only the timed part of each case is counted (the set-up is not): `timed_*` for all but save, which counts the
# fn `save`, four calls of it to a run, so its count is divided by four. A line is `LABEL<TAB>case<TAB>instructions`.
bin=$1; label=$2
[ -x "$bin" ] || { echo "usage: $0 BIN LABEL" >&2; exit 1; }
tmp=$(mktemp -d "${TMPDIR:-/tmp}/checkpoint.XXXXXX") || exit 1

count() { # case, toggle pattern, divisor
  valgrind --tool=callgrind --callgrind-out-file=$tmp/out --collect-atstart=no --toggle-collect="$2" \
    $bin --bench "$1" --sample-count 1 --sample-size 1 >/dev/null 2>$tmp/err
  n=$(awk '/Collected/ {print $NF}' $tmp/err)
  [ -n "$n" ] || { echo "no count for $1" >&2; return 1; }
  printf '%s\t%s\t%d\n' "$label" "$1" $(( n / $3 ))
}

timed='*persistence_gain::timed_*'
for work in 0 1000 20000; do
  count "scratch::$work" "$timed" 1
  count "restore_unchanged::$work" "$timed" 1
  count "save_all::$work" '*persistence_gain::save' 4
done
for case in "work 0 changed 1%" "work 1000 changed 1%" "work 1000 changed 10%" "work 1000 changed 100%"; do
  count "restore_then_edit::$case" "$timed" 1
  count "live_incremental::$case" "$timed" 1
done
command rm -rf "$tmp"
