#!/usr/bin/env bash
# Keep a long, quiet CI step visible to GitLab.
#
# GitLab drops a *running* job as `no_updates_running` once it sees no runner
# activity for 30 minutes. Nix/cargo builds go silent whenever a single crate,
# C build script or final link occupies the build without emitting a line, and
# the whole job is then dropped despite making progress:
#
#   deploy job 9487 (pipeline 3833): `nix flake check -L --max-jobs 1` trace
#   ends at `Compiling libp2p-quic v0.13.0` and the job is dropped 55 min
#   later with no error; build job 9410 (pipeline 3804) ends mid-`Compiling`
#   the same way and is dropped 57 min later.
#
# This wrapper runs the command unchanged and prints one status line per
# interval, so the trace keeps moving and the next failure is attributable to
# an elapsed time, memory/disk pressure or the processes actually running
# instead of a wall of silence.
#
# Each line carries: elapsed, cgroup memory (total plus the anon/file/shmem/slab
# breakdown, so a ceiling held by page cache is distinguishable from one held
# by process memory), the summed RSS of build processes, the top RSS leaders
# and free disk.
#
# Usage: scripts/ci-heartbeat.sh [--interval SECONDS] [--label NAME] -- CMD [ARG...]
#
#   --interval  seconds between status lines (default 60)
#   --label     name shown in each line (default: basename of CMD)
#
# Exit status is the command's own.
set -euo pipefail

interval=60
label=""
while [ $# -gt 0 ]; do
  case "$1" in
    --interval) interval=${2:?--interval needs a value}; shift 2 ;;
    --label)    label=${2:?--label needs a value}; shift 2 ;;
    --)         shift; break ;;
    *)          break ;;
  esac
done
if [ $# -eq 0 ]; then
  echo "usage: $0 [--interval SECONDS] [--label NAME] -- CMD [ARG...]" >&2
  exit 2
fi
label=${label:-$(basename "$1")}

started=$SECONDS
child=

elapsed() {
  local s=$(( SECONDS - started ))
  printf '%dm%02ds' $(( s / 60 )) $(( s % 60 ))
}

memory() {
  local cur max
  if [ -r /sys/fs/cgroup/memory.current ] && [ -r /sys/fs/cgroup/memory.max ]; then
    cur=$(cat /sys/fs/cgroup/memory.current 2>/dev/null || echo 0)
    max=$(cat /sys/fs/cgroup/memory.max 2>/dev/null || echo 0)
  elif [ -r /sys/fs/cgroup/memory/memory.usage_in_bytes ]; then
    cur=$(cat /sys/fs/cgroup/memory/memory.usage_in_bytes 2>/dev/null || echo 0)
    max=$(cat /sys/fs/cgroup/memory/memory.limit_in_bytes 2>/dev/null || echo 0)
  else
    return 0
  fi
  case "$max" in ''|*[!0-9]*) max=0 ;; esac
  if [ "$max" -gt 0 ]; then
    printf ' mem=%d/%dMiB' $(( cur / 1048576 )) $(( max / 1048576 ))
  else
    printf ' mem=%dMiB' $(( cur / 1048576 ))
  fi
  if [ -r /sys/fs/cgroup/memory.stat ]; then
    awk '$1=="anon" || $1=="file" || $1=="shmem" || $1=="slab" {
           printf " %s=%dMiB", $1, $2 / 1048576 }' /sys/fs/cgroup/memory.stat 2>/dev/null || true
  fi
}

procs() {
  local out=""
  out=$(ps -eo rss=,comm= --sort=-rss 2>/dev/null | awk 'NR<=3 && $1+0 >= 32768 { printf " %s=%dMiB", $2, $1/1024 }') || out=""
  if [ -z "$out" ]; then
    out=$(ps -eo rss=,comm= 2>/dev/null | sort -rn | awk 'NR<=3 && $1+0 >= 32768 { printf " %s=%dMiB", $2, $1/1024 }') || out=""
  fi
  [ -n "$out" ] && printf ' top=%s' "${out# }"
}

procs_total() {
  ps -eo rss=,comm= 2>/dev/null | awk '
    $2 ~ /^(rustc|cargo|node|nix|nix-daemon|ld|ld\.lld|cc1plus|cc1|clang|zig|qemu-system.*|python3?|dx|ld-wrapper)$/ {
      n++; s += $1 }
    END { if (n) printf " build_procs=%d build_rss=%dMiB", n, s / 1024 }' || true
}

disk() {
  local free
  free=$(df -Pk . 2>/dev/null | awk 'NR==2 { print int($4 / 1048576) }' || true)
  [ -n "${free:-}" ] && printf ' disk_free=%sGiB' "$free"
  return 0
}

tick() {
  printf '[heartbeat] %s elapsed=%s' "$label" "$(elapsed)"
  memory
  procs_total
  procs
  disk
  printf '\n'
}

cleanup() {
  if [ -n "$child" ] && kill -0 "$child" 2>/dev/null; then
    kill -TERM "$child" 2>/dev/null || true
    wait "$child" 2>/dev/null || true
  fi
}
trap cleanup EXIT
trap 'cleanup; exit 143' TERM INT

printf '[heartbeat] %s start: %s\n' "$label" "$*"
"$@" &
child=$!

# Sleep in one-second slices so a cancelled job tears down promptly instead of
# sitting out the rest of the interval, and so ticks stop the moment the child
# exits.
rc=0
while kill -0 "$child" 2>/dev/null; do
  i=0
  while [ "$i" -lt "$interval" ]; do
    kill -0 "$child" 2>/dev/null || break
    sleep 1
    i=$((i + 1))
  done
  kill -0 "$child" 2>/dev/null && tick
done
wait "$child" || rc=$?
child=
printf '[heartbeat] %s command exited rc=%d after %s\n' "$label" "$rc" "$(elapsed)"
exit "$rc"
