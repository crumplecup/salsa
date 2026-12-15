#!/bin/zsh
# Instruction counts of the wide_queries cases, for a checkpoint: what a read through a plain database costs next to
# what the same read through a session costs. Whole-process counts, set-up included, which the pairs share, so it is
# the difference of a pair that says what a read costs.
#
# usage: benches/checkpoint_wide.sh BIN LABEL > counts.tsv
#
# BIN is the wide_queries bench built with one codegen unit, so that the layout of the code does not move the counts:
#
#   CARGO_PROFILE_BENCH_CODEGEN_UNITS=1 cargo bench --features persistence --bench wide_queries --no-run
#
# A line is `LABEL<TAB>case<TAB>instructions`.
bin=$1; label=$2
[ -x "$bin" ] || { echo "usage: $0 BIN LABEL" >&2; exit 1; }
tmp=$(mktemp -d "${TMPDIR:-/tmp}/checkpoint.XXXXXX") || exit 1

count() { # case, then the options that leave out the cases whose name it is a part of
  name=$1; shift
  valgrind --tool=callgrind --callgrind-out-file=$tmp/out $bin --bench $name "$@" --sample-count 1 --sample-size 1 \
    >/dev/null 2>$tmp/err
  n=$(awk '/Collected/ {print $NF}' $tmp/err)
  [ -n "$n" ] || { echo "no count for $name" >&2; return 1; }
  printf '%s\t%s\t%d\n' "$label" "$name" $n
}

for pair in cached field_reads tracked_reads interned_reads; do
  count $pair --skip ${pair}_in
  count ${pair}_in
done
count adopt_cells
count attach_cells
count players_sessions
count players_movement
command rm -rf "$tmp"
