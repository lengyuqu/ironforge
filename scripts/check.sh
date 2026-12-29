#!/usr/bin/env bash
# Use -p for focused development tests. The broader modes also check
# documentation, formatting and Clippy. Run --full once at integration.
set -euo pipefail

cd "$(dirname "$0")/.."

usage() {
    echo "usage: scripts/check.sh [--quick | --full | --storage | -p PACKAGE [cargo test arguments...]]"
    echo "--storage previews worktree build storage with cargoy (no tests or removals)"
    echo "default: rg-http and rg-core tests, --quick: static checks, --full: workspace tests and doctests"
}

use_cargoy() { [[ -z "${CARGOY_DISABLE:-}" ]] && command -v cargoy >/dev/null 2>&1; }

case "${1:-}" in
    -p|--package)
        if [[ -z "${2:-}" || "$2" == -* ]]; then
            usage >&2
            exit 2
        fi
        if use_cargoy; then
            exec cargoy test --locked "$@"
        fi
        exec cargo test --locked "$@"
        ;;
    --storage)
        if (( $# != 1 )); then usage >&2; exit 2; fi
        if ! command -v cargoy >/dev/null 2>&1; then
            echo "--storage requires cargoy on PATH" >&2
            exit 127
        fi
        df -h .
        cargoy doctor
        # --merged also includes stale targets. Never forward deletion flags.
        exec cargoy gc --merged --sizes
        ;;
    -h|--help) usage; exit 0 ;;
    --quick) mode=quick ;;
    --full) mode=full ;;
    "") mode=default ;;
    *) usage >&2; exit 2 ;;
esac
if (( $# > 1 )); then
    usage >&2
    exit 2
fi

started=$SECONDS
step() {
    step_started=$SECONDS
    printf '\n==> %s\n' "$*"
}
elapsed() { printf '    (%ss)\n' "$((SECONDS - step_started))"; }

step "python3 scripts/check-docs.py"
python3 scripts/check-docs.py
elapsed

step "cargo fmt --all --check"
cargo fmt --all --check
elapsed

step "cargo clippy --workspace --all-targets -D warnings"
if use_cargoy; then
    cargoy clippy --workspace --all-targets -- -D warnings
else
    cargo clippy --workspace --all-targets -- -D warnings
fi
elapsed

if [[ "$mode" != quick ]]; then
    if [[ "$mode" == full ]]; then
        scope=(--workspace)
    else
        scope=(-p rg-http -p rg-core)
    fi

    if command -v cargo-nextest >/dev/null 2>&1; then
        step "cargo nextest run ${scope[*]}"
        if use_cargoy; then
            cargoy nextest "${scope[@]}"
        else
            cargo nextest run "${scope[@]}"
        fi
        elapsed

        # Nextest excludes doctests. Cargo's normal test run already includes them.
        if [[ "$mode" == full ]]; then
            step "cargo test --doc --workspace"
            if use_cargoy; then
                cargoy test --doc --workspace
            else
                cargo test --doc --workspace
            fi
            elapsed
        fi
    else
        step "cargo test ${scope[*]}"
        if use_cargoy; then
            cargoy test "${scope[@]}"
        else
            cargo test "${scope[@]}"
        fi
        elapsed
    fi
fi

printf '\n==> checks passed in %ss (%s)\n' "$((SECONDS - started))" "$mode"
