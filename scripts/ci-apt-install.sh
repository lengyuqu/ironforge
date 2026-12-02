#!/usr/bin/env bash
# apt-get update + install with retries, for CI runners with flaky mirrors.
#
#   scripts/ci-apt-install.sh [--reuse-index] package...
#
# `Acquire::Retries` retries single downloads; the outer retry covers a mirror
# that is unreachable for longer than that.
#
# The timeouts are the point: apt's own defaults allow a stalled connection to
# hold a job for many minutes, which is how a Clippy job once spent 32 minutes
# here and timed out before it could save its cache. `ForceIPv4` avoids the
# same symptom when an IPv6 route exists but goes nowhere.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
refresh_index=true
if [ "${1:-}" = "--reuse-index" ]; then
  refresh_index=false
  shift
fi
[ "$#" -gt 0 ] || { echo "usage: $0 [--reuse-index] package..." >&2; exit 2; }
export DEBIAN_FRONTEND=noninteractive
apt_opts=(
  -o Acquire::Retries=5
  -o Acquire::http::Timeout=30
  -o Acquire::https::Timeout=30
  -o Acquire::ForceIPv4=true
)
# One attempt gets 5 minutes; four attempts plus backoff stays under 25.
if [ "$refresh_index" = true ]; then
  "$here/ci-retry.sh" -t 300 -- sudo apt-get "${apt_opts[@]}" update
fi
"$here/ci-retry.sh" -t 300 -- sudo apt-get "${apt_opts[@]}" install -y "$@"
