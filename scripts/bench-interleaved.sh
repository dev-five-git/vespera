#!/usr/bin/env bash
# Interleaved Criterion regression gate: merge-base vs. the current checkout.
#
#   scripts/bench-interleaved.sh <base-rev> [bench-filter-regex]
#
# Why: shared CI runners drift (noisy neighbours, frequency scaling, cache
# state) on a minutes scale. Measuring the baseline in one block and the PR in
# a later block turns that drift into a fake "regression" (PR #144, whose two
# sides held byte-identical Rust, swung -12%..+15% and tripped a different
# bench each run). Here both sides are built once, then measured in ROUNDS
# alternating rounds (base,head / head,base / base,head / ...), each side in
# its own CRITERION_HOME so no state leaks between them. Within a round the two
# measurements are seconds apart and see the same machine conditions, so the
# PAIRED per-round change  c_i = head_mean_i / base_mean_i - 1  cancels drift.
#
# Decision per benchmark, on the paired data:
#   FAIL  iff  median(c_i) > REGRESS_MEAN (+10%)   -- the "mean change" estimate
#         AND  min(c_i)    > REGRESS_LOWER (+5%)   -- the confidence lower bound
# min of N paired samples is the distribution-free lower confidence limit of
# the median (one-sided sign test: 1 - 1/2^N, i.e. 96.875% for N=5): a
# regression must show up in EVERY round, so one noisy round cannot trip the
# gate. The limits were +30% / +20% until a +22.5% slowdown present in every
# round (min +14.9%) passed. Over 61 gate runs (2026-12, 1098 paired benches)
# the closest calls were median +5.8% with min +5.3% and median +17.2% with
# min +0.5%; the only run past +10% / +5% was PR #900, whose .text matched its
# base (a .rodata-only difference, like the C __TIME__ string that
# SOURCE_DATE_EPOCH below now normalises).
# Keep the defaults in sync with DEFAULT_THRESHOLDS in
# scripts/jni-bench-compare.ts.
#
# Env: ROUNDS (5) WARMUP_SECS (1) MEASURE_SECS (2) REGRESS_MEAN (0.10)
#      REGRESS_LOWER (0.05) WORK_DIR (mktemp)
# Needs: git, cargo, jq, awk, sort. Exit 1 when any benchmark regresses, and
# also when NO benchmark could be compared (a filter that matches nothing, a
# renamed group, criterion output that did not parse): a gate that measured
# nothing must not pass. Exception: base and head binaries with byte-identical
# code and data sections (checked with objcopy) are not timed at all.
set -euo pipefail

if [ "$#" -lt 1 ]; then
  sed -n '2,37p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
fi
base_rev=$1
filter=${2:-${BENCH_FILTER:-}}
rounds=${ROUNDS:-5}
warmup=${WARMUP_SECS:-1}
measure=${MEASURE_SECS:-2}
limit_mean=${REGRESS_MEAN:-0.10}
limit_lower=${REGRESS_LOWER:-0.05}
# awk reads `30%` as 30 (= +3000%) and `abc` as 0: reject anything that is
# not a plain non-negative fraction instead of gating on a nonsense limit.
for limit in "$limit_mean" "$limit_lower"; do
  if ! [[ $limit =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
    echo "::error::REGRESS_MEAN / REGRESS_LOWER must be non-negative numbers (fractions, e.g. 0.10), got '$limit'" >&2
    exit 2
  fi
done

repo=$(cd "$(dirname "$0")/.." && pwd)
# A work dir this script created (no WORK_DIR) is removed on exit: it holds
# two release target dirs (several GB). A caller-supplied WORK_DIR is kept.
if [ -n "${WORK_DIR:-}" ]; then
  # Absolute at once: the steps below run from other directories (`cd` in
  # subshells, `git -C`), so a relative WORK_DIR would resolve against each.
  mkdir -p "$WORK_DIR"
  work=$(cd "$WORK_DIR" && pwd)
  owned_work=
else
  work=$(mktemp -d)
  owned_work=$work
fi
base_tree="$work/base-tree"

# Installed before `worktree add`: a failing add under `set -e` must still
# remove the work dir this run created (the worktree remove is best-effort).
cleanup() {
  git -C "$repo" worktree remove --force "$base_tree" >/dev/null 2>&1 || true
  if [ -n "$owned_work" ]; then rm -rf "$owned_work"; fi
}
trap cleanup EXIT
git -C "$repo" worktree add --detach "$base_tree" "$base_rev" >/dev/null

# Each side gets its OWN fresh target dir. A shared (or pre-existing) one is
# unsafe: cargo keys workspace members relative to the workspace root, so both
# trees map to one fingerprint and the second build is judged "fresh" by mtime
# -- silently benchmarking the same binary on both sides.
#
# Both builds see ONE set of rustc flags: the ambient ones plus a path remap
# that maps either source tree and either target dir to the same virtual path,
# so an absolute checkout / OUT_DIR path compiled into the binary (panic
# locations of build-script-generated code, `env!` paths) would read the same
# on both sides (none did in 2026-12; the remap keeps a future one from
# silently disabling `same_code`, as the base tree and the checkout paths
# differ in length). The flag list is identical for both builds, so cargo's
# per-crate metadata hash stays equal between them. Twin of
# `remap_rustflags` in scripts/jni-bench-interleaved.sh.
native_path() {
  case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) cygpath -w "$1" ;;
    *) printf '%s' "$1" ;;
  esac
}
remap_rustflags() { # <tree-a> <tree-b> <target-a> <target-b>
  local sep=$'\x1f' flags words from to
  # cargo's own precedence: CARGO_ENCODED_RUSTFLAGS (0x1f-separated) over
  # RUSTFLAGS (whitespace-separated).
  if [ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]; then
    flags=$CARGO_ENCODED_RUSTFLAGS
  else
    read -r -a words <<<"${RUSTFLAGS:-}"
    flags=$(IFS=$sep; printf '%s' "${words[*]:-}")
  fi
  # Later mappings win in rustc, so the target dirs (possibly inside a tree)
  # come last.
  for from in "$1" "$2" "$3" "$4"; do
    if [ "$from" = "$1" ] || [ "$from" = "$2" ]; then to=/vespera-bench/src
    else to=/vespera-bench/target; fi
    flags+="${flags:+$sep}--remap-path-prefix=$(native_path "$from")=$to"
  done
  printf '%s' "$flags"
}
CARGO_ENCODED_RUSTFLAGS=$(remap_rustflags "$repo" "$base_tree" "$work/target-base" "$work/target-head")
export CARGO_ENCODED_RUSTFLAGS
unset RUSTFLAGS
# C code built by dependency build scripts (cc) may embed __DATE__ / __TIME__:
# on the Linux runner the two builds, minutes apart, carried different time
# strings in .rodata (and so shifted RIP-relative offsets in .text), which
# defeated the identical-build check on every PR. GCC and Clang take both
# from SOURCE_DATE_EPOCH; one fixed value (the base commit's time) for both
# sides makes them equal.
SOURCE_DATE_EPOCH=$(git -C "$repo" log -1 --format=%ct "$base_rev")
export SOURCE_DATE_EPOCH
build_side() { # <source-tree> <target-dir>
  (cd "$1" && cargo bench -p vespera_inprocess --bench dispatch --no-run \
    --message-format=json --target-dir "$2" |
    jq -r 'select(.reason == "compiler-artifact" and .target.name == "dispatch"
                  and (.target.kind | index("bench")) and .executable != null)
           | .executable' | tail -n 1)
}
base_bin=$(build_side "$base_tree" "$work/target-base")
head_bin=$(build_side "$repo" "$work/target-head")
[ "$base_bin" != "$head_bin" ] || { echo "base and head resolved to one binary" >&2; exit 1; }
echo "base: $base_rev  ($base_bin)"
echo "head: $(git -C "$repo" rev-parse HEAD)  ($head_bin)"

# Two binaries whose code and data are byte-identical cannot differ in speed,
# yet timing them can still "regress": PR #900 changed only vespera_macro (not
# a dependency of the bench), both dispatch binaries held the same .text, and
# the 64 KiB JSON-echo cases measured +34..40% on head in all five paired rounds.
# Those cases are bistable (their 64 KiB buffers are 4 KiB-aligned and the
# response copy runs 9 bytes ahead of its source, a 4K-aliasing pattern), so
# machine state the binaries do not control can flip them. When every code /
# data section matches there is nothing to measure: report it and pass. Needs
# objcopy (binutils); without it, or on any difference, the gate runs. The
# per-section result is printed either way.
# Where two dumped sections differ: the size of each side, the number of
# differing bytes and the first few differing regions (base / head, `od -c`),
# so a build-environment difference that leaks into the binary is visible in
# the log instead of silently disabling the identical-build skip.
show_diff() { # <section>
  local sizes n regions off
  sizes="$(wc -c <"$work/sec-base") / $(wc -c <"$work/sec-head") bytes"
  n=$(cmp -l "$work/sec-base" "$work/sec-head" 2>/dev/null | wc -l || true)
  echo "::group::$1 differs: $sizes, $n differing bytes (in the common length)"
  # First differing offset of each 256-byte window, at most 6 windows.
  regions=$(cmp -l "$work/sec-base" "$work/sec-head" 2>/dev/null |
    awk '{w=int(($1-1)/256); if (!(w in s)) {s[w]=1; print $1-1; if (++k==6) exit}}' || true)
  for off in $regions; do
    off=$(( off >= 32 ? off - 32 : 0 ))
    echo "-- offset $off base"
    od -A d -c -j "$off" -N 96 "$work/sec-base"
    echo "-- offset $off head"
    od -A d -c -j "$off" -N 96 "$work/sec-head"
  done
  echo "::endgroup::"
}
same_code() {
  command -v objcopy >/dev/null 2>&1 || return 1
  local sec side bin status="" same=1
  for sec in .text .rodata .data.rel.ro .data .rdata; do
    for side in base head; do
      rm -f "$work/sec-$side"
      if [ "$side" = base ]; then bin=$base_bin; else bin=$head_bin; fi
      objcopy --dump-section "$sec=$work/sec-$side" "$bin" "$work/sec-copy" \
        >/dev/null 2>&1 || : >"$work/sec-$side"
    done
    if [ ! -s "$work/sec-base" ] && [ ! -s "$work/sec-head" ]; then
      status+=" $sec=absent"
      # No code section at all means the dump did not work: never skip then.
      if [ "$sec" = .text ]; then same=0; fi
    elif cmp -s "$work/sec-base" "$work/sec-head"; then
      status+=" $sec=same"
    else
      status+=" $sec=differs"
      same=0
      show_diff "$sec"
    fi
  done
  echo "binary sections:$status"
  [ "$same" = 1 ]
}
if same_code; then
  echo "::notice::base and head bench binaries have byte-identical code and data; nothing to compare, not gated."
  exit 0
fi

run_side() { # <side> <round> <binary> <package-dir>
  (cd "$4" && CRITERION_HOME="$work/criterion/$1/$2" "$3" --bench \
    --noplot --warm-up-time "$warmup" --measurement-time "$measure" ${filter:+"$filter"})
}
# A caller-supplied WORK_DIR may hold an earlier run's estimates: clear them so a
# run that measures nothing cannot read them back as its own.
rm -rf "$work/criterion"
for round in $(seq 1 "$rounds"); do
  echo "::group::round $round/$rounds"
  if [ $((round % 2)) -eq 1 ]; then order="base head"; else order="head base"; fi
  for side in $order; do
    if [ "$side" = base ]; then bin=$base_bin; dir=$base_tree/crates/vespera_inprocess
    else bin=$head_bin; dir=$repo/crates/vespera_inprocess; fi
    run_side "$side" "$round" "$bin" "$dir" >"$work/$side-$round.log" 2>&1 ||
      { cat "$work/$side-$round.log"; exit 1; }
  done
  echo "::endgroup::"
done

mean_of() { jq -r '.mean.point_estimate' "$1"; }
fail=0
found=0
while IFS= read -r est; do
  bench=${est#"$work/criterion/head/1/"}
  bench=${bench%/new/estimates.json}
  changes=""
  for round in $(seq 1 "$rounds"); do
    h="$work/criterion/head/$round/$bench/new/estimates.json"
    b="$work/criterion/base/$round/$bench/new/estimates.json"
    [ -f "$h" ] && [ -f "$b" ] || continue
    changes+=$(awk -v h="$(mean_of "$h")" -v b="$(mean_of "$b")" 'BEGIN{printf "%.6f\n", h/b-1}')$'\n'
  done
  [ -n "$changes" ] || { echo "::notice::$bench exists on one side only; not gated."; continue; }
  # Every round must contribute a pair: a partial sample (a missing estimate)
  # would otherwise gate on fewer rounds than the run promised.
  pairs=$(printf '%s' "$changes" | grep -c .)
  if [ "$pairs" -ne "$rounds" ]; then
    echo "::error::${bench} has ${pairs} of ${rounds} paired rounds; refusing to gate a partial sample"
    fail=1
    continue
  fi
  found=1
  sorted=$(printf '%s' "$changes" | sort -g)
  read -r median lower < <(printf '%s\n' "$sorted" | awk '
    {v[NR]=$1}
    END{m=(NR%2)?v[(NR+1)/2]:(v[NR/2]+v[NR/2+1])/2; print m, v[1]}')
  printf '%s: median %+.2f%% (min of %d paired rounds %+.2f%%)  [%s]\n' "$bench" \
    "$(awk -v v="$median" 'BEGIN{print v*100}')" "$(printf '%s\n' "$sorted" | wc -l)" \
    "$(awk -v v="$lower" 'BEGIN{print v*100}')" "$(printf '%s' "$changes" | tr '\n' ' ')"
  if awk -v m="$median" -v l="$lower" -v lm="$limit_mean" -v ll="$limit_lower" \
    'BEGIN{exit !(m > lm && l > ll)}'; then
    echo "::error::Performance regression: ${bench} median change exceeds ${limit_mean} with every paired round > ${limit_lower}"
    fail=1
  fi
done < <(find "$work/criterion/head/1" -path '*/new/estimates.json' 2>/dev/null | sort)

# A benchmark the base measured but the head did not (removed, or renamed while
# regressed) can no longer be gated: fail rather than pass silently. Mirrors
# `missingOnHead` in scripts/jni-bench-compare.ts.
while IFS= read -r est; do
  bench=${est#"$work/criterion/base/1/"}
  bench=${bench%/new/estimates.json}
  if [ ! -f "$work/criterion/head/1/$bench/new/estimates.json" ]; then
    echo "::error::${bench} is reported by the base but missing from the head; it cannot be gated"
    fail=1
  fi
done < <(find "$work/criterion/base/1" -path '*/new/estimates.json' 2>/dev/null | sort)

if [ "$found" -ne 1 ]; then
  echo "::error::No comparable benchmarks found (filter '${filter}'): the gate measured nothing." >&2
  exit 1
fi
exit "$fail"
