#!/usr/bin/env bash
# Wait until every listed CobDeck worker has published a completion marker.
#
# Usage:
#   watch-workers.sh [--timeout SECONDS] [--interval SECONDS] <worktree-basename>...
#
# Workers publish to <main-repo>/.worktrees/reports/<worktree-basename>.md and
# <worktree-basename>.done (see cob-worker-delivery). A marker is accepted only
# when status is `done`, the report file exists, the marker branch/commit match
# the current worktree HEAD, and the worktree is clean.
#
# Exit codes: 0 all done, 2 blocked/missing/stale error, 3 timeout.
set -u

timeout=14400
interval=20
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout)
      [ $# -ge 2 ] || { echo "watch-workers: --timeout needs a value" >&2; exit 2; }
      timeout="$2"; shift 2 ;;
    --interval)
      [ $# -ge 2 ] || { echo "watch-workers: --interval needs a value" >&2; exit 2; }
      interval="$2"; shift 2 ;;
    -h|--help)
      sed -n '2,13p' "$0"; exit 0 ;;
    --) shift; break ;;
    -*)
      echo "watch-workers: unknown option $1" >&2; exit 2 ;;
    *) break ;;
  esac
done

if [ $# -eq 0 ]; then
  echo "watch-workers: at least one worktree basename is required" >&2
  exit 2
fi

# Locate the main repository root even when invoked from a linked worktree.
common_dir="$(git rev-parse --git-common-dir 2>/dev/null)" || {
  echo "watch-workers: not inside a git repository" >&2
  exit 2
}
case "$common_dir" in
  /*|[A-Za-z]:/*) ;;
  *) common_dir="$(cd "$common_dir" 2>/dev/null && pwd)" || exit 2 ;;
esac
repo_root="$(cd "$(dirname "$common_dir")" && pwd)" || exit 2
worktrees_dir="$repo_root/.worktrees"
reports_dir="$worktrees_dir/reports"

for name in "$@"; do
  if [ ! -d "$worktrees_dir/$name" ]; then
    echo "error: missing worktree .worktrees/$name" >&2
    exit 2
  fi
done

declare -A last_state=()
for name in "$@"; do
  last_state["$name"]="pending"
done

now_utc() { date -u +%H:%M:%SZ; }
emit() { printf '%s %s %s\n' "$(now_utc)" "$1" "$2"; }

deadline=$(( $(date +%s) + timeout ))

while :; do
  all_done=1
  blocked_name=""

  for name in "$@"; do
    wt="$worktrees_dir/$name"
    done_file="$reports_dir/$name.done"
    md_file="$reports_dir/$name.md"

    if [ ! -f "$done_file" ]; then
      all_done=0
      if [ "${last_state[$name]}" != "waiting" ]; then
        emit "$name" "waiting"
        last_state["$name"]="waiting"
      fi
      continue
    fi

    status="$(sed -n 's/^status:[[:space:]]*//p' "$done_file" | head -n 1 | tr -d '\r')"
    branch="$(sed -n 's/^branch:[[:space:]]*//p' "$done_file" | head -n 1 | tr -d '\r')"
    commit="$(sed -n 's/^commit:[[:space:]]*//p' "$done_file" | head -n 1 | tr -d '\r')"

    if [ "$status" = "blocked" ]; then
      all_done=0
      if [ "${last_state[$name]}" != "blocked" ]; then
        emit "$name" "blocked ($md_file)"
        last_state["$name"]="blocked"
      fi
      blocked_name="$name"
      continue
    fi

    actual_branch="$(git -C "$wt" rev-parse --abbrev-ref HEAD 2>/dev/null || echo '?')"
    actual_head="$(git -C "$wt" rev-parse --short HEAD 2>/dev/null || echo '?')"
    dirty="$(git -C "$wt" status --porcelain 2>/dev/null | wc -l | tr -d ' ')"

    if [ "$status" = "done" ] && [ -f "$md_file" ] \
      && [ "$branch" = "$actual_branch" ] && [ "$commit" = "$actual_head" ] \
      && [ "$dirty" = "0" ]; then
      if [ "${last_state[$name]}" != "done" ]; then
        emit "$name" "done $actual_head"
        last_state["$name"]="done"
      fi
      continue
    fi

    all_done=0
    detail="stale-marker (status=$status branch=$branch commit=$commit actual_branch=$actual_branch actual_head=$actual_head dirty=$dirty)"
    if [ "${last_state[$name]}" != "$detail" ]; then
      emit "$name" "$detail"
      last_state["$name"]="$detail"
    fi
  done

  if [ -n "$blocked_name" ]; then
    emit "$blocked_name" "STOPPED: blocked worker; see $reports_dir/$blocked_name.md"
    exit 2
  fi
  if [ "$all_done" = "1" ]; then
    emit "${#@}" "all workers done"
    exit 0
  fi
  if [ "$(date +%s)" -ge "$deadline" ]; then
    emit "watch" "TIMEOUT after ${timeout}s"
    for name in "$@"; do
      printf '  %s: %s\n' "$name" "${last_state[$name]}"
    done
    exit 3
  fi
  sleep "$interval"
done