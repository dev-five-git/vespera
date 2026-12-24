#!/usr/bin/env bash
# Run a Gradle wrapper build that RESOLVES dependencies / plugins, retrying it
# only when it failed on a network error of a remote repository (Maven
# Central / Gradle Plugin Portal rate limits, 5xx, resets, timeouts).
#
#   scripts/gradle-retry.sh <gradle project dir> <task>... [gradle args]
#
# CI uses it for the dependency-warming steps before the test steps (which
# are never retried) and for the SBOMs: a build that fails for any other
# reason (a compile error, a failing task) fails at once with its own exit code
# and output, so real failures are not hidden. Attempts: GRADLE_RETRY_ATTEMPTS
# (default 3), backoff 20 s, 40 s, ...
set -euo pipefail

dir=$1
shift
attempts=${GRADLE_RETRY_ATTEMPTS:-3}
# Transient repository failures (Gradle's own messages around them).
network_errors='Received status code (429|5[0-9][0-9])|status code 429|Too Many Requests|Could not GET|Could not HEAD|Connection reset|Connect timed out|Read timed out|connect timed out|read timed out|Remote host terminated the handshake|Could not resolve plugin artifact|Plugin \[id: .*\] was not found|Premature end of Content-Length'

log=$(mktemp)
trap 'rm -f "$log"' EXIT
for ((attempt = 1; ; attempt++)); do
  set +e
  (cd "$dir" && sh ./gradlew "$@" --console=plain --no-daemon) 2>&1 | tee "$log"
  status=${PIPESTATUS[0]}
  set -e
  if [ "$status" -eq 0 ]; then
    exit 0
  fi
  if [ "$attempt" -ge "$attempts" ] || ! grep -Eq "$network_errors" "$log"; then
    exit "$status"
  fi
  delay=$((20 * attempt))
  echo "gradle-retry: attempt $attempt/$attempts in $dir failed on a repository network error; retrying in ${delay}s" >&2
  sleep "$delay"
done
