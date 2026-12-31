#!/usr/bin/env bash
# Self-check for scripts/ci-heartbeat.sh: bash scripts/ci-heartbeat.test.sh
#
# Not part of any build. It checks the parts CI depends on:
#   * a passing command's output is kept and its exit status is preserved;
#   * a failing command's exit status is propagated (not masked by the wrapper);
#   * at least one heartbeat line is printed while the command runs;
#   * arguments containing spaces reach the command unchanged;
#   * the command runs without a shell (so `-- echo a; echo b` is literal).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fail=0
check() { # check <name> <pattern...>
  local name=$1; shift
  local p
  for p in "$@"; do
    if ! grep -qF -- "$p" "$work/out"; then
      echo "FAIL $name: output lacks \"$p\""
      sed 's/^/     /' "$work/out"
      fail=1
      return
    fi
  done
  echo "ok   $name"
}

# 1. success: output kept, ticks emitted, exit 0
bash "$here/ci-heartbeat.sh" --interval 1 --label unit -- \
  bash -c 'echo child-output; sleep 2' >"$work/out" 2>&1
check "success output and tick" \
  "child-output" "[heartbeat] unit start:" "[heartbeat] unit elapsed=" \
  "[heartbeat] unit command exited rc=0 after"

# 2. failure status propagated
rc=0
bash "$here/ci-heartbeat.sh" --interval 1 --label fail -- \
  bash -c 'exit 7' >"$work/out" 2>&1 || rc=$?
if [ "$rc" = 7 ] && grep -qF '[heartbeat] fail command exited rc=7 after' "$work/out"; then
  echo "ok   failure status propagated"
else
  echo "FAIL failure status propagated: exit $rc"
  sed 's/^/     /' "$work/out"
  fail=1
fi

# 3. arguments with spaces are preserved verbatim
bash "$here/ci-heartbeat.sh" --interval 1 -- \
  printf '%s|' 'two words' 'third arg' >"$work/out" 2>&1
check "arguments with spaces" "two words|third arg|"

# 4. no shell interpretation of command arguments: the semicolon must arrive
# inside the single printf argument, not split the command.
bash "$here/ci-heartbeat.sh" --interval 1 -- \
  printf '%s\n' 'a; echo injected' >"$work/out" 2>&1
if grep -qxF 'a; echo injected' "$work/out"; then
  echo "ok   literal arguments"
else
  echo "FAIL literal arguments"
  sed 's/^/     /' "$work/out"
  fail=1
fi

if [ "$fail" -ne 0 ]; then
  echo "ci-heartbeat: FAILED"
  exit 1
fi
echo "ci-heartbeat: all checks passed"
