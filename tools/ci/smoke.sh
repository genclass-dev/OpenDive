#!/bin/sh
# The smoke test for macOS: what a built `opendive` must do on any machine. It is plain POSIX
# sh. Without --doctor it touches nothing real: no window is read, no key is pressed and the
# pointer is not moved.
#
# Usage: sh tools/ci/smoke.sh [--doctor] [path/to/opendive]
#        (the program defaults to target/debug/opendive of this checkout)
#
# It runs, each with a time limit:
#   --version
#   models
#   bench --floor    every scripted practice task must pass
#   update --check   asks the release page whether a newer version exists (needs the network)
#
# With --doctor it also runs `opendive doctor --no-model`, which asks the system which
# permissions are granted and reads the frontmost window. The doctor must end by itself and
# its words must match its exit code: with a permission off it has to say which one, in a
# sentence, and exit with 1; with nothing off it has to say that everything is ready and exit
# with 0. Both answers pass, because the answer depends on the machine: GitHub's macOS runners
# grant Accessibility and Screen Recording to the runner itself, a fresh Mac grants neither.
# When both are granted, `opendive state` is run once as well and must end without a crash.
#
# The same checks for Windows are in smoke.ps1.
#
# Invariants: OPENDIVE_HOME is a fresh temporary folder, so no real settings or saved keys are
# read, and the self-update is off; all checks run even after one fails; the exit code is 1
# when any check failed and 2 when the program was not found.

set -u

usage() {
  sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'
}

doctor=0
exe=""
for arg in "$@"; do
  case "$arg" in
    --doctor) doctor=1 ;;
    -h | --help)
      usage
      exit 0
      ;;
    -*)
      echo "smoke.sh: unknown option $arg" >&2
      exit 2
      ;;
    *) exe=$arg ;;
  esac
done

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
[ -n "$exe" ] || exe="$here/../../target/debug/opendive"
if [ ! -x "$exe" ]; then
  echo "smoke.sh: the opendive program was not found at $exe. Build it first: cargo build -p opendive-cli --locked" >&2
  exit 2
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/opendive-smoke.XXXXXX") || exit 2
trap 'rm -rf "$tmp"' EXIT
trap 'exit 130' INT TERM
mkdir -p "$tmp/home"
OPENDIVE_HOME="$tmp/home"
OPENDIVE_NO_UPDATE=1
NO_COLOR=1
export OPENDIVE_HOME OPENDIVE_NO_UPDATE NO_COLOR

count=0
passed=0
failed=0
out=""
status=0

# Run a command with a time limit in seconds. macOS has no `timeout`, so perl's alarm stands
# in for it: the alarm stays set when perl turns into the command, and ends it when it rings.
limit() {
  secs=$1
  shift
  if command -v timeout > /dev/null 2>&1; then
    timeout "$secs" "$@"
  else
    perl -e 'alarm shift; exec { $ARGV[0] } @ARGV or die "cannot start $ARGV[0]: $!\n"' "$secs" "$@"
  fi
}

# How a command ended, in words.
ending() {
  case "$1" in
    101) echo "exit 101 (a Rust panic)" ;;
    124 | 142) echo "stopped after the time limit" ;;
    *)
      if [ "$1" -ge 128 ]; then
        echo "killed by signal $(($1 - 128))"
      else
        echo "exit $1"
      fi
      ;;
  esac
}

# True when a command ended by itself with an ordinary exit code.
clean() {
  [ "$1" -lt 128 ] && [ "$1" -ne 101 ] && [ "$1" -ne 124 ]
}

# run NAME SECONDS COMMAND...: run it and print what it printed. Afterwards $out is the file
# with its output and $status is its exit code.
run() {
  name=$1
  secs=$2
  shift 2
  count=$((count + 1))
  out="$tmp/out.$count"
  printf '\n=== %s ===\n' "$name"
  limit "$secs" "$@" > "$out" 2>&1
  status=$?
  cat "$out"
  printf -- '--- %s\n' "$(ending "$status")"
}

pass() {
  passed=$((passed + 1))
  printf 'PASS  %s\n' "$1"
  printf 'pass  %s\n' "$1" >> "$tmp/summary"
}

fail() {
  failed=$((failed + 1))
  printf 'FAIL  %s: %s\n' "$1" "$2"
  printf 'FAIL  %s: %s\n' "$1" "$2" >> "$tmp/summary"
  if [ "${GITHUB_ACTIONS:-}" = "true" ]; then
    printf '::error title=%s::%s\n' "$1" "$2"
  fi
}

note() {
  printf 'note  %s\n' "$1"
  printf 'note  %s\n' "$1" >> "$tmp/summary"
  if [ "${GITHUB_ACTIONS:-}" = "true" ]; then
    printf '::notice::%s\n' "$1"
  fi
}

# ---- the checks that are safe everywhere ---------------------------------------------------

run "opendive --version" 30 "$exe" --version
if [ "$status" -eq 0 ] && grep -Eq '^opendive [0-9]' "$out"; then
  pass "--version prints the version"
else
  fail "--version prints the version" "$(ending "$status")"
fi

run "opendive models" 30 "$exe" models
if [ "$status" -eq 0 ] && grep -q 'openai' "$out"; then
  pass "models lists the model services"
else
  fail "models lists the model services" "$(ending "$status")"
fi

run "opendive bench --floor" 180 "$exe" bench --floor
if [ "$status" -eq 0 ]; then
  pass "bench --floor exits with 0"
else
  fail "bench --floor exits with 0" "$(ending "$status")"
fi
# The same again as JSON, so the count does not depend on how a terminal shows a check mark.
limit 180 "$exe" bench --floor --json > "$tmp/bench.json" 2> "$tmp/bench.err"
good=$(grep -c '"passed": *true' "$tmp/bench.json")
bad=$(grep -c '"passed": *false' "$tmp/bench.json")
if [ "$good" -gt 0 ] && [ "$bad" -eq 0 ]; then
  pass "every scripted practice task passes ($good tasks)"
else
  cat "$tmp/bench.json" "$tmp/bench.err"
  fail "every scripted practice task passes" "$good passed, $bad failed"
fi

# The one check that needs the network, so it gets three tries.
try=1
while :; do
  run "opendive update --check (try $try)" 60 "$exe" update --check
  if [ "$status" -eq 0 ] || [ "$try" -ge 3 ]; then
    break
  fi
  try=$((try + 1))
  sleep 5
done
if [ "$status" -eq 0 ]; then
  pass "update --check gets an answer"
else
  fail "update --check gets an answer" "$(ending "$status")"
fi

# ---- the doctor ----------------------------------------------------------------------------

if [ "$doctor" -eq 1 ]; then
  run "opendive doctor --no-model" 90 "$exe" doctor --no-model
  doc=$out
  doc_status=$status

  if clean "$doc_status" && ! grep -q 'panicked at' "$doc"; then
    pass "doctor ends by itself"
  else
    fail "doctor ends by itself" "$(ending "$doc_status")"
  fi

  if grep -Eq '^ *Accessibility ' "$doc" && grep -Eq '^ *Screen capture ' "$doc"; then
    pass "doctor reports both permissions"
  else
    fail "doctor reports both permissions" "no Accessibility line or no Screen capture line in its output"
  fi

  acc_off=0
  rec_off=0
  grep -Eq '^ *Accessibility .*not granted' "$doc" && acc_off=1
  grep -Eq '^ *Screen capture .*not granted' "$doc" && rec_off=1

  case "$doc_status" in
    0)
      if grep -q 'Everything is ready' "$doc" && [ "$acc_off" -eq 0 ] && [ "$rec_off" -eq 0 ]; then
        pass "doctor's words match its exit code"
        note "doctor: Accessibility and Screen Recording are both granted on this machine, and it says everything is ready"
      else
        fail "doctor's words match its exit code" "it exited with 0 but does not say that everything is ready, or it lists a permission as not granted"
      fi
      ;;
    1)
      words=1
      grep -q 'To fix:' "$doc" || words=0
      [ $((acc_off + rec_off)) -gt 0 ] || words=0
      if [ "$acc_off" -eq 1 ] && ! grep -q 'Accessibility permission is off' "$doc"; then
        words=0
      fi
      if [ "$rec_off" -eq 1 ] && ! grep -q 'Screen Recording permission is off' "$doc"; then
        words=0
      fi
      if [ "$words" -eq 1 ]; then
        pass "doctor's words match its exit code"
        note "doctor: it says in words which permission is off (Accessibility off: $acc_off, Screen Recording off: $rec_off) and exits with 1"
      else
        fail "doctor's words match its exit code" "it exited with 1 but does not name, in a sentence under To fix, each permission it lists as not granted"
      fi
      ;;
    *)
      fail "doctor's words match its exit code" "$(ending "$doc_status"); only 0 (ready) and 1 (something to fix) are answers"
      ;;
  esac

  # With both permissions the frontmost window can be read. What is in front on a runner is
  # not known, so only the ending is checked: 0 (read) and 2 (nothing to read) are both fine.
  if [ "$doc_status" -eq 0 ] && [ "$acc_off" -eq 0 ]; then
    run "opendive state (reads the frontmost window, changes nothing)" 60 "$exe" state
    if [ "$status" -eq 0 ] || [ "$status" -eq 2 ]; then
      pass "state ends without a crash"
      note "state: $(ending "$status") on this machine"
    else
      fail "state ends without a crash" "$(ending "$status")"
    fi
  fi
fi

# ---- summary -------------------------------------------------------------------------------

printf '\n=== Smoke test: %s of %s checks passed ===\n' "$passed" "$((passed + failed))"
sed 's/^/  /' "$tmp/summary"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    printf '### Smoke test (%s): %s of %s checks passed\n\n```\n' "$(uname -sm)" "$passed" "$((passed + failed))"
    cat "$tmp/summary"
    printf '```\n\n'
  } >> "$GITHUB_STEP_SUMMARY"
fi

[ "$failed" -eq 0 ] || exit 1
exit 0
