#!/usr/bin/env bash
# Interleaved JNI dispatch regression gate: merge-base vs. the current checkout.
#
#   scripts/jni-bench-interleaved.sh <base-rev>
#
# The JNI counterpart of scripts/bench-interleaved.sh (criterion). Both sides
# are built once -- the rust-jni-demo cdylib (release, fat LTO, pinned code
# alignment) plus the vespera-bridge JAR -- then the harness
# libs/vespera-bridge/bench/JniDispatchBench.java (taken from the CURRENT
# checkout, compiled against each side's JAR) runs in ROUNDS rounds
# alternating base,head / head,base / ..., ONE FRESH JVM per side per round
# (a JVM can load a vespera cdylib only once). Each JVM prints the median
# block ns/op of every mode; scripts/jni-bench-compare.ts pairs round i of
# both sides and applies the criterion gate's rule:
#   FAIL  iff  median(c_i) > REGRESS_MEAN (+10%)  AND  min(c_i) > REGRESS_LOWER (+5%)
# with c_i = head_i / base_i - 1. Byte-identical cdylibs with an unchanged
# libs/vespera-bridge (Markdown aside) are not timed at all (exit 0).
#
# Pinned alignment: under fat LTO + one codegen unit an unrelated change
# shifts function / loop alignment and swung identical code by up to +/-40%
# (PR #161), so both cdylibs are built with JNI_BENCH_RUSTFLAGS (default:
# 64 B function / 32 B non-fallthrough block alignment). It REPLACES any
# ambient RUSTFLAGS (setup-rust-toolchain exports `-D warnings`) and is passed
# as CARGO_ENCODED_RUSTFLAGS together with a path remap shared by both sides.
#
# Env: ROUNDS (5) CARGO_JOBS (cargo default) WORK_DIR (mktemp)
#      JNI_BENCH_RUSTFLAGS  JAVA_HOME (else java/javac on PATH)
#      BENCH_JVM_OPTS ("-Xms256m -Xmx256m -XX:+UseParallelGC")
#      BENCH_WARMUP_MS (1500) BENCH_BLOCK_MS (20) BENCH_BLOCKS (40)
#      REGRESS_MEAN (0.10) REGRESS_LOWER (0.05)
#      GITHUB_STEP_SUMMARY (markdown report appended when set)
# Needs: git, cargo, a JDK 17+, bun. Exit 1 when any mode regresses, 2 on
# unusable results (a mode missing on the head or not paired in every round).
set -euo pipefail

if [ "$#" -lt 1 ]; then
  sed -n '2,33p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
fi
base_rev=$1
rounds=${ROUNDS:-5}
export RUSTFLAGS=${JNI_BENCH_RUSTFLAGS:-"-C llvm-args=-align-all-functions=6 -C llvm-args=-align-all-nofallthru-blocks=5"}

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
# A caller-supplied WORK_DIR may hold an earlier run's rounds: clear them so the
# compare step cannot pair stale base-N / head-N files with this run's.
rm -rf "$work/results"
mkdir -p "$work/results"
base_tree="$work/base-tree"

if [ -n "${JAVA_HOME:-}" ]; then
  java="$JAVA_HOME/bin/java"
  javac="$JAVA_HOME/bin/javac"
else
  java=java
  javac=javac
fi

# Git Bash / MSYS: hand native Windows paths to the JDK.
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) cp_sep=';'; to_native() { cygpath -w "$1"; } ;;
  *) cp_sep=':'; to_native() { printf '%s' "$1"; } ;;
esac

# Installed before `worktree add`: a failing add under `set -e` must still
# remove the work dir this run created (the worktree remove is best-effort).
cleanup() {
  git -C "$repo" worktree remove --force "$base_tree" >/dev/null 2>&1 || true
  if [ -n "$owned_work" ]; then rm -rf "$owned_work"; fi
}
trap cleanup EXIT
git -C "$repo" -c core.longpaths=true worktree add --detach "$base_tree" "$base_rev" >/dev/null

# Both cdylibs see ONE set of rustc flags: the pinned-alignment RUSTFLAGS plus
# a path remap mapping either tree and either target dir to the same virtual
# path, so absolute checkout / OUT_DIR paths compiled into the library cannot
# make identical code differ. Twin of `remap_rustflags` in
# scripts/bench-interleaved.sh.
remap_rustflags() { # <tree-a> <tree-b> <target-a> <target-b>
  local sep=$'\x1f' flags words from to
  read -r -a words <<<"${RUSTFLAGS:-}"
  flags=$(IFS=$sep; printf '%s' "${words[*]:-}")
  # Later mappings win in rustc, so the target dirs come last.
  for from in "$1" "$2" "$3" "$4"; do
    if [ "$from" = "$1" ] || [ "$from" = "$2" ]; then to=/vespera-bench/src
    else to=/vespera-bench/target; fi
    flags+="${flags:+$sep}--remap-path-prefix=$(to_native "$from")=$to"
  done
  printf '%s' "$flags"
}
CARGO_ENCODED_RUSTFLAGS=$(remap_rustflags "$repo" "$base_tree" "$work/target-base" "$work/target-head")
export CARGO_ENCODED_RUSTFLAGS
unset RUSTFLAGS
# C code from dependency build scripts may embed __DATE__ / __TIME__; GCC and
# Clang take both from SOURCE_DATE_EPOCH, so one value keeps them equal (see
# scripts/bench-interleaved.sh).
SOURCE_DATE_EPOCH=$(git -C "$repo" log -1 --format=%ct "$base_rev")
export SOURCE_DATE_EPOCH

# Each side gets its OWN target dir: cargo keys workspace members relative to
# the workspace root, so a shared one would judge the second build fresh and
# benchmark one cdylib against itself (see scripts/bench-interleaved.sh).
build_side() { # <side> <source-tree>
  local side=$1 tree=$2 lib
  echo "::group::build $side"
  (cd "$tree" && cargo build -p rust-jni-demo --lib --release ${CARGO_JOBS:+-j "$CARGO_JOBS"} \
    --target-dir "$work/target-$side")
  mkdir -p "$work/lib-$side"
  for lib in librust_jni_demo.so rust_jni_demo.dll librust_jni_demo.dylib; do
    [ -f "$work/target-$side/release/$lib" ] && cp "$work/target-$side/release/$lib" "$work/lib-$side/"
  done
  [ -n "$(ls -A "$work/lib-$side")" ] || { echo "no cdylib built for $side" >&2; exit 1; }

  (cd "$tree/libs/vespera-bridge" && sh ./gradlew jar --console=plain -q)
  # The JAR of THIS tree's version: build/libs may still hold older ones.
  local jar version
  version=$(sed -n 's/^version = "\([^"]*\)".*/\1/p' "$tree/libs/vespera-bridge/build.gradle.kts" | head -n 1)
  jar="$tree/libs/vespera-bridge/build/libs/vespera-bridge-$version.jar"
  [ -n "$version" ] && [ -f "$jar" ] || { echo "no vespera-bridge $version jar built for $side" >&2; exit 1; }
  cp "$jar" "$work/bridge-$side.jar"

  mkdir -p "$work/classes-$side"
  "$javac" -encoding UTF-8 -d "$(to_native "$work/classes-$side")" \
    -cp "$(to_native "$work/bridge-$side.jar")" \
    "$(to_native "$repo/libs/vespera-bridge/bench/JniDispatchBench.java")"
  echo "::endgroup::"
}
build_side base "$base_tree"
build_side head "$repo"
echo "base: $(git -C "$base_tree" rev-parse HEAD)"
echo "head: $(git -C "$repo" rev-parse HEAD)"
# A byte-identical cdylib with an unchanged bridge (the harness comes from the
# current checkout for both sides) cannot differ in speed: report and pass
# instead of letting machine noise judge two copies of one build. Markdown
# (README, docs/) is not part of the JAR, so it does not count as a change.
if cmp -s "$work/lib-base/"* "$work/lib-head/"*; then
  if git -C "$repo" diff --quiet "$(git -C "$base_tree" rev-parse HEAD)" HEAD -- \
    libs/vespera-bridge ':(exclude,glob)libs/vespera-bridge/**/*.md'; then
    echo "::notice::base and head cdylibs are byte-identical and libs/vespera-bridge is unchanged; nothing to compare, not gated."
    exit 0
  fi
  echo "::notice::base and head cdylibs are byte-identical; libs/vespera-bridge changed, so the gate runs."
else
  echo "base and head cdylibs differ ($(wc -c <"$work/lib-base/"*) / $(wc -c <"$work/lib-head/"*) bytes)."
fi

run_side() { # <side> <round>
  local side=$1 round=$2
  # shellcheck disable=SC2086 # BENCH_JVM_OPTS is a word list
  "$java" ${BENCH_JVM_OPTS:--Xms256m -Xmx256m -XX:+UseParallelGC} \
    -Djava.library.path="$(to_native "$work/lib-$side")" \
    -Dvespera.native.cleanupLegacy=false \
    -Dbench.warmupMillis="${BENCH_WARMUP_MS:-1500}" \
    -Dbench.blockMillis="${BENCH_BLOCK_MS:-20}" \
    -Dbench.blocks="${BENCH_BLOCKS:-40}" \
    -cp "$(to_native "$work/bridge-$side.jar")$cp_sep$(to_native "$work/classes-$side")" \
    JniDispatchBench >"$work/$side-$round.out" 2>"$work/$side-$round.log" ||
    { cat "$work/$side-$round.out" "$work/$side-$round.log"; exit 1; }
  grep '^RESULT ' "$work/$side-$round.out" | cut -d' ' -f2- >"$work/results/$side-$round.txt" ||
    { cat "$work/$side-$round.out" "$work/$side-$round.log"; echo "::error::$side round $round printed no RESULT lines" >&2; exit 1; }
  echo "[$side round $round]"
  cat "$work/$side-$round.log"
}
for round in $(seq 1 "$rounds"); do
  echo "::group::round $round/$rounds"
  if [ $((round % 2)) -eq 1 ]; then order="base head"; else order="head base"; fi
  for side in $order; do run_side "$side" "$round"; done
  echo "::endgroup::"
done

bun "$repo/scripts/jni-bench-compare.ts" "$work/results"
