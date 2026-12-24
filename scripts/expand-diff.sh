#!/usr/bin/env bash
# Hit-vs-miss differential of the compile-time caches.
#
# The macros keep build caches under `target/vespera` (route cache, storage
# verdicts, cron summaries and marks, spec sidecars). Whatever state those are
# in, a crate must expand to the same tokens and write the same `openapi.json`.
# For each crate directory given, this script expands the library target
#
#   1. cold        - with the crate's cache files removed (every cache misses),
#   2. warm        - again, untouched (every cache hits),
#   3. control     - with a route path changed inside the cached route metadata
#                    (a planted stale cache). This run MUST differ from the cold
#                    one: it is the negative control that shows the comparison
#                    below can fail. The planted files are removed afterwards,
#   4. checkout    - after giving every source file a new, old-enough mtime
#                    (a CI checkout over a restored target dir: the caches are
#                    verified by content),
#   5. touched     - after touching source files one at a time with the mtime
#                    of "now" (inside the racy window: verified by content),
#
# and compares the expanded tokens (`-Zunpretty=expanded`) and every
# `openapi*.json` of the crate directory with the cold run. Any difference is
# a stale or diverging cache and fails the script; so does a control run that
# shows no difference (the comparison would then prove nothing).
#
# Usage:
#   scripts/expand-diff.sh [--each] [--sample N] <crate dir>...
#
#   --each       touch EVERY `.rs` file under `src/` in step 5 (one expansion
#                per file; minutes for a large crate)
#   --sample N   touch the first N files (sorted) plus the crate roots in
#                step 5 (default 3)
#
# Examples:
#   scripts/expand-diff.sh examples/axum-example examples/rust-jni-demo
#   pwsh scripts/gen-stress-app.ps1 -Routes 500
#   scripts/expand-diff.sh target/stress-app/r500
#
# `-Zunpretty=expanded` needs `RUSTC_BOOTSTRAP=1` on a stable toolchain (set
# below); nothing is installed and no source file's content is changed (their
# modification times are). The planted cache of step 3 is removed however the
# script ends (a failed expansion, Ctrl-C): a build that found it would mount
# the control's route paths.
#
# One run at a time per cache directory: the run takes `<target>/vespera/
# .expand-diff.lock` (a directory, mkdir) and a second run on the same caches
# exits 2 at once. Two runs would delete each other's planted control and fail
# it (the control then "expanded like the cold run", a false failure).
#
# Needs bash 4+ and GNU `touch` / `sed` (Linux, WSL, Git Bash on Windows). The
# tools macOS ships (bash 3.2, BSD `touch` / `sed`) are refused before anything
# is touched: install `bash`, `coreutils` and `gnu-sed` and put them first in
# `PATH`.
set -euo pipefail

each=0
sample=3
crates=()
while [ $# -gt 0 ]; do
  case "$1" in
    --each) each=1 ;;
    --sample) shift; sample="$1" ;;
    -h|--help) sed -n '2,${ /^#/!q; s/^# \{0,1\}//p; }' "$0"; exit 0 ;;
    *) crates+=("$1") ;;
  esac
  shift
done
if [ ${#crates[@]} -eq 0 ]; then
  echo "usage: $0 [--each] [--sample N] <crate dir>..." >&2
  exit 2
fi
if [ "${BASH_VERSINFO[0]}" -lt 4 ] || ! touch -d '-3 minutes' --version > /dev/null 2>&1 \
    || ! sed --version > /dev/null 2>&1; then
  echo "expand-diff: needs bash 4+ and GNU touch / sed (see the header of $0)" >&2
  exit 2
fi

export RUSTC_BOOTSTRAP=1
work="$(mktemp -d)"
failures=0
# Where a stale route cache is planted right now (the cache directory and the
# package whose files it is), empty otherwise.
planted_dir=""
planted_package=""

# Drop the crate's cache files of a planted control: the next build is a cold
# one instead of a hit on the planted metadata.
drop_planted() {
  if [ -n "$planted_dir" ]; then
    find "$planted_dir" -maxdepth 1 -type f -name "*-${planted_package}*" -delete 2> /dev/null || true
    planted_dir=""
  fi
}

# The lock of the cache directory this run is using (a directory, so no file
# matches the cache patterns above): a second run on the same caches would
# delete this run's planted control and fail it, so it is refused instead.
held_lock=""

cleanup() {
  drop_planted
  if [ -n "$held_lock" ]; then rmdir "$held_lock" 2> /dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# The value of a top-level `key` of `cargo metadata`'s JSON (a path: `\\` is a
# JSON-escaped backslash).
metadata_value() {
  cargo metadata --no-deps --format-version 1 --manifest-path "$1/Cargo.toml" \
    | sed -E "s/.*\"$2\":\"([^\"]*)\".*/\1/" | sed 's/\\\\/\//g'
}

# Expand the library target of crate dir $1 into file $2.
expand() {
  if ! cargo rustc --quiet --lib --manifest-path "$1/Cargo.toml" -- -Zunpretty=expanded \
      > "$2" 2> "$2.err"; then
    cat "$2.err" >&2
    echo "expand-diff: expansion of $1 failed" >&2
    exit 1
  fi
}

# Copy the crate's `openapi*.json` outputs into directory $2.
snapshot_outputs() {
  mkdir -p "$2"
  find "$1" -maxdepth 2 -name 'openapi*.json' -not -path '*/target/*' -not -path '*/node_modules/*' \
    -exec cp {} "$2/" \;
}

# Whether run $2 differs from run $1 (expanded tokens or openapi outputs).
differs() {
  ! cmp -s "$1.rs" "$2.rs" || ! diff -r "$1.out" "$2.out" > /dev/null
}

# The negative control of crate dir $1 (caches in $2, package $3, runs in $4):
# plant a stale route cache, expect a difference, then drop the planted files.
negative_control() {
  local dir="$1" vespera_dir="$2" package="$3" out="$4" planted=0 cache
  # From here on the exit trap removes what is planted.
  planted_dir="$vespera_dir"
  planted_package="$package"
  while IFS= read -r cache; do
    # Line 2 of a route cache is the cached route metadata (line 1: the header
    # that decides freshness, which stays as it is).
    if sed -n '2p' "$cache" | grep -q '"path":"/'; then
      sed -i '2s|"path":"/|"path":"/expand-diff-negative-control/|' "$cache"
      planted=$((planted + 1))
    fi
  done < <(find "$vespera_dir" -maxdepth 1 -type f -name "*routes-${package}*.cache")
  if [ "$planted" -eq 0 ]; then
    echo "expand-diff: $dir: negative control: no route cache with a route under $vespera_dir" >&2
    failures=$((failures + 1))
    planted_dir=""
    return
  fi
  expand "$dir" "$out/control.rs"
  snapshot_outputs "$dir" "$out/control.out"
  if differs "$out/cold" "$out/control"; then
    echo "expand-diff: $dir: negative control: the planted stale cache ($planted file(s)) was detected"
  else
    echo "expand-diff: $dir: negative control FAILED: a planted stale cache expanded like the cold run" >&2
    failures=$((failures + 1))
  fi
  # Back to the caches of a cold run for the steps below.
  drop_planted
  expand "$dir" "$out/restored.rs"
  snapshot_outputs "$dir" "$out/restored.out"
  compare "$dir" "restored after the negative control" "$out/cold" "$out/restored"
}

# Compare run $2 of crate $1 with its cold run.
compare() {
  local dir="$1" label="$2" base="$3" run="$4"
  if ! cmp -s "$base.rs" "$run.rs"; then
    echo "expand-diff: $dir: expanded tokens differ between cold and $label" >&2
    diff "$base.rs" "$run.rs" | head -20 >&2 || true
    failures=$((failures + 1))
  fi
  if ! diff -r "$base.out" "$run.out" > /dev/null; then
    echo "expand-diff: $dir: openapi output differs between cold and $label" >&2
    diff -r "$base.out" "$run.out" | head -20 >&2 || true
    failures=$((failures + 1))
  fi
}

for dir in "${crates[@]}"; do
  dir="${dir%/}"
  package="$(sed -n 's/^name *= *"\(.*\)"/\1/p' "$dir/Cargo.toml" | head -1)"
  vespera_dir="${VESPERA_TARGET_DIR:-$(metadata_value "$dir" target_directory)}/vespera"
  mkdir -p "$vespera_dir"
  if ! mkdir "$vespera_dir/.expand-diff.lock" 2> /dev/null; then
    echo "expand-diff: $dir: another run uses the caches in $vespera_dir (lock $vespera_dir/.expand-diff.lock); run one at a time" >&2
    exit 2
  fi
  held_lock="$vespera_dir/.expand-diff.lock"
  out="$work/$package"
  mkdir -p "$out"
  mapfile -t sources < <(find "$dir/src" -name '*.rs' | LC_ALL=C sort)
  echo "expand-diff: $dir (${#sources[@]} source files, caches in $vespera_dir)"

  # Build the dependencies (and write the caches once), then drop the crate's
  # own cache files: the tag of each starts with the package name. A merged
  # child's files (another package) stay, as in a real build.
  expand "$dir" "$out/prime.rs"
  find "$vespera_dir" -maxdepth 1 -type f -name "*-${package}*" -delete 2> /dev/null || true

  expand "$dir" "$out/cold.rs"
  snapshot_outputs "$dir" "$out/cold.out"

  expand "$dir" "$out/warm.rs"
  snapshot_outputs "$dir" "$out/warm.out"
  compare "$dir" "warm" "$out/cold" "$out/warm"

  negative_control "$dir" "$vespera_dir" "$package" "$out"

  # A checkout: every mtime new, all of them old enough to be trusted again.
  for file in "${sources[@]}"; do touch -d '-3 minutes' "$file"; done
  expand "$dir" "$out/checkout.rs"
  snapshot_outputs "$dir" "$out/checkout.out"
  compare "$dir" "checkout (every mtime reset)" "$out/cold" "$out/checkout"

  # One file at a time, modified "now".
  touched=()
  if [ "$each" -eq 1 ]; then
    touched=("${sources[@]}")
  else
    for root in "$dir/src/lib.rs" "$dir/src/main.rs"; do
      if [ -f "$root" ]; then touched+=("$root"); fi
    done
    touched+=("${sources[@]:0:$sample}")
  fi
  index=0
  for file in "${touched[@]}"; do
    index=$((index + 1))
    touch "$file"
    expand "$dir" "$out/touch$index.rs"
    snapshot_outputs "$dir" "$out/touch$index.out"
    compare "$dir" "touched ${file#"$dir"/}" "$out/cold" "$out/touch$index"
    rm -rf "$out/touch$index.rs" "$out/touch$index.rs.err" "$out/touch$index.out"
  done
  echo "expand-diff: $dir: cold, warm, control, checkout and ${#touched[@]} touched run(s) compared"
  rmdir "$held_lock"
  held_lock=""
done

if [ "$failures" -ne 0 ]; then
  echo "expand-diff: $failures difference(s)" >&2
  exit 1
fi
echo "expand-diff: every run expanded to the cold run's tokens and outputs"
