#!/usr/bin/env bash
# Local gate: the checks CI runs, in one command.
#
#   scripts/check.sh            # formatting + clippy + rg-http/rg-core tests
#   scripts/check.sh --quick    # docs + formatting + clippy only (seconds)
#   scripts/check.sh --full     # everything CI runs, including the whole workspace
#
# Run this before pushing. CI (.github/workflows/regression.yml) executes the
# same steps, so a green run here means the push should stay green there.
set -euo pipefail

cd "$(dirname "$0")/.."

mode="default"
case "${1:-}" in
    --quick) mode="quick" ;;
    --full) mode="full" ;;
    "") ;;
    -h|--help)
        sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
    *)
        echo "unknown option: $1 (try --quick, --full or --help)" >&2
        exit 2
        ;;
esac

started=$SECONDS
step() {
    step_started=$SECONDS
    printf '\n==> %s\n' "$*"
}
elapsed() { printf '    (%ss)\n' "$((SECONDS - step_started))"; }

# cargo-nextest：每个测试独立进程 + 跨测试二进制并行调度，比 `cargo test`
# 快 2-5×，且单个测试 panic/abort 不会污染同文件其它测试。没装就回退到
# `cargo test`，本地环境不该因为少一个可选工具而卡住。
# 注意 nextest 不执行 doctest —— 全量模式下面单独补一条 `cargo test --doc`。
run_tests() {
    if command -v cargo-nextest >/dev/null 2>&1; then
        cargo nextest run "$@"
    else
        cargo test "$@"
    fi
}

step "python3 scripts/check-docs.py"
python3 scripts/check-docs.py
elapsed

step "cargo fmt --all --check"
cargo fmt --all --check
elapsed

step "cargo clippy --workspace --all-targets -D warnings"
cargo clippy --workspace --all-targets -- -D warnings
elapsed

if [ "$mode" != "quick" ]; then
    step "run_tests -p rg-http -p rg-core"
    run_tests -p rg-http -p rg-core
    elapsed
fi

if [ "$mode" = "full" ]; then
    step "run_tests --workspace"
    run_tests --workspace
    elapsed

    # nextest 跳过 doctest，这里补上，否则文档示例失去编译校验。
    step "cargo test --doc --workspace"
    cargo test --doc --workspace
    elapsed
fi

printf '\n==> checks passed in %ss (%s)\n' "$((SECONDS - started))" "$mode"
