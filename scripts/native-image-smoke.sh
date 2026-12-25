#!/usr/bin/env bash
# Smoke test of the rust-jni-demo GraalVM native images (vespera-bridge's
# shipped reachability metadata + Spring AOT hints, end to end).
#
#   scripts/native-image-smoke.sh <native executable> [port] [servlet|webflux]
#
# servlet (demo-app, the default): starts the executable three times --
# platform threads; spring.threads.virtual.enabled=true (SYNC dispatches poll
# first on the caller, AsyncDispatch.dispatchPollFirst0, and these requests all
# complete inline there); then virtual threads with
# -Dvespera.virtualThread.pollFirst=false (SYNC dispatches park on
# dispatchAsync, i.e. the CompletableFuture.complete JNI callback from a
# Tokio worker) -- and drives every dispatch path whose JNI lookups the
# metadata must cover:
#   DIRECT        GET  /health                    (dispatchDirect0)
#   overflow      GET  /stream/big                (DirectStash fetch/stream)
#   SYNC          POST /echo                      (dispatchBytes; in the parked round the
#                                                 SYNC dispatch goes through dispatchAsync)
#   STREAMING     GET  /stream/events (SSE)       (Consumer.accept, OutputStream.write/flush)
#   BIDI          POST /echo/stream  (1 MiB, x3)  (InputStream.read/close)
#   422 hoisting  POST /documents/register {"title":"","pageCount":0} (garde rules)
#   panic         POST /echo/panic                (HTTP 500 only: the panic metadata and
#                                                 WARN log are not asserted here)
# webflux (demo-reactive-app): the same requests through the WebFlux proxy
# (dispatchAsync, streaming for the SSE one), plus one to an endpoint of the
# Java app; first as it comes, then with vespera.bridge.reactive-poll-first=true
# (dispatchPollFirst0 on the event loop).
# Exit 1 on the first failed check. Needs: bash, curl, head, cmp.
# Env: KEEP_LOG=<file> keeps the last application log (for crash reports).
set -euo pipefail

BIN=${1:?usage: native-image-smoke.sh <native executable> [port] [servlet|webflux]}
PORT=${2:-18080}
KIND=${3:-servlet}
BASE="http://127.0.0.1:$PORT"
WORK=$(mktemp -d)
PID=

cleanup() {
  if [ -n "$PID" ]; then kill "$PID" 2>/dev/null || true; wait "$PID" 2>/dev/null || true; fi
  if [ -n "${KEEP_LOG:-}" ]; then cp "$WORK/app.log" "$KEEP_LOG" 2>/dev/null || true; fi
  rm -rf "$WORK"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  echo "---- application log (tail) ----" >&2
  tail -n 80 "$WORK/app.log" >&2 || true
  exit 1
}

expect() { # <name> <expected-status> <curl args...>
  local name=$1 want=$2
  shift 2
  local got
  got=$(curl -sS -o "$WORK/body" -w '%{http_code}' --max-time 30 "$@") || fail "$name: curl failed"
  [ "$got" = "$want" ] || fail "$name: HTTP $got (want $want): $(head -c 400 "$WORK/body")"
  echo "ok   $name ($got)"
}

body_contains() { # <name> <needle>
  grep -q -- "$2" "$WORK/body" || fail "$1: body lacks '$2': $(head -c 400 "$WORK/body")"
}

run_round() { # <label> [extra app args...]
  local label=$1
  shift
  echo "== $label"
  # Extra args first: -D system properties lead a native image's arguments.
  "$BIN" "$@" --server.port="$PORT" --logging.level.root=WARN >"$WORK/app.log" 2>&1 &
  PID=$!
  for _ in $(seq 1 120); do
    if curl -fsS --max-time 2 "$BASE/health" >/dev/null 2>&1; then break; fi
    kill -0 "$PID" 2>/dev/null || fail "$label: the native image exited during startup"
    sleep 0.5
  done

  expect "GET /health" 200 "$BASE/health"
  [ "$(cat "$WORK/body")" = "ok" ] || fail "GET /health: body $(cat "$WORK/body")"

  if [ "$KIND" = webflux ]; then
    expect "GET /java/hello (the app's own)" 200 "$BASE/java/hello"
    body_contains "GET /java/hello" 'hello from WebFlux'
  fi

  expect "GET /stream/big (over 64 KiB)" 200 "$BASE/stream/big"
  [ "$(wc -c <"$WORK/body")" -gt 65536 ] || fail "GET /stream/big: short body"

  expect "POST /echo" 200 -H 'Content-Type: application/json' \
    --data-binary '{"hello":"native"}' "$BASE/echo"
  body_contains "POST /echo" '"hello":"native"'

  expect "GET /stream/events (sse)" 200 -H 'Accept: text/event-stream' "$BASE/stream/events"
  body_contains "GET /stream/events" 'data: event-2'

  # Repeated: a missing jni-crate binding only surfaced from the 2nd upload on
  # (its lookup recursed until the request thread's stack overflowed).
  head -c 1048576 /dev/urandom >"$WORK/upload"
  for i in 1 2 3; do
    got=$(curl -sS --max-time 60 -o "$WORK/echoed" -w '%{http_code}' \
      -H 'Content-Type: application/octet-stream' \
      --data-binary "@$WORK/upload" "$BASE/echo/stream") || fail "POST /echo/stream #$i: curl failed"
    [ "$got" = 200 ] || fail "POST /echo/stream #$i: HTTP $got (want 200): $(head -c 400 "$WORK/echoed")"
    cmp -s "$WORK/upload" "$WORK/echoed" || fail "POST /echo/stream #$i: 1 MiB echo differs"
  done
  echo "ok   POST /echo/stream (bidirectional, 1 MiB, x3)"

  # camelCase wire names: the 422 must come from the garde rules (empty
  # title), not from a missing-field deserialization error.
  expect "POST /documents/register (422)" 422 -H 'Content-Type: application/json' \
    --data-binary '{"title":"","pageCount":0}' "$BASE/documents/register"
  body_contains "POST /documents/register" '"path":"title"'

  # Empty body (Content-Length: 0) so the smart resolver buffers it (SYNC).
  expect "POST /echo/panic (500)" 500 --data-binary '' "$BASE/echo/panic"

  kill -0 "$PID" 2>/dev/null || fail "$label: the native image died"
  kill "$PID"
  wait "$PID" 2>/dev/null || true
  PID=
}

case "$KIND" in
servlet)
  run_round "platform threads"
  run_round "virtual threads (poll-first)" --spring.threads.virtual.enabled=true
  run_round "virtual threads (parked dispatchAsync)" -Dvespera.virtualThread.pollFirst=false \
    --spring.threads.virtual.enabled=true
  ;;
webflux)
  run_round "WebFlux"
  run_round "WebFlux (poll-first)" --vespera.bridge.reactive-poll-first=true
  ;;
*)
  echo "unknown kind of app: $KIND" >&2
  exit 2
  ;;
esac
echo "native-image smoke ($KIND): all checks passed"
