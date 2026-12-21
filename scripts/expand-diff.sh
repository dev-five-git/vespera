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
#   3. checkout    - after giving every source file a new, old-enough mtime
#                    (a CI checkout over a restored target dir: the caches are
#                    verified by content),
#   4. touched     - after touching source files one at a time with the mtime
#                    of "now" (inside the racy window: verified by content),
#
# and compares the expanded tokens (`-Zunpretty=expanded`) and every
# `openapi*.json` of the crate directory with the cold run. Any difference is
# a stale or diverging cache and fails the script.
#
# Usage:
#   scripts/expand-diff.sh [--each] [--sample N] <crate dir>...
#
#   --each       touch EVERY `.rs` file under `src/` in step 4 (one expansion
#                per file; minutes for a large crate)
#   --sample N   touch the first N files (sorted) plus the crate roots in
#                step 4 (default 3)
#
# Examples:
#   scripts/expand-diff.sh examples/axum-example examples/rust-jni-demo
#   pwsh scripts/gen-stress-app.ps1 -Routes 500
#   scripts/expand-diff.sh target/stress-app/r500
#
# `-Zunpretty=expanded` needs `RUSTC_BOOTSTRAP=1` on a stable toolchain (set
# below); nothing is installed and no source file's content is changed.
set -euo pipefail

each=0
sample=3
crates=()
while [ $# -gt 0 ]; do
  case "$1" in
    --each) each=1 ;;
    --sample) shift; sample="$1" ;;
    -h|--help) sed -n '2,36p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) crates+=("$1") ;;
  esac
  shift
done
if [ ${#crates[@]} -eq 0 ]; then
  echo "usage: $0 [--each] [--sample N] <crate dir>..." >&2
  exit 2
fi

export RUSTC_BOOTSTRAP=1
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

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
  echo "expand-diff: $dir: cold, warm, checkout and ${#touched[@]} touched run(s) compared"
done

if [ "$failures" -ne 0 ]; then
  echo "expand-diff: $failures difference(s)" >&2
  exit 1
fi
echo "expand-diff: every run expanded to the cold run's tokens and outputs"
