# IronForge — AI 协作上下文（Codex 等工具入口）

> ⚠️ **本文件已合并去重**：IronForge 的 AI 深度协作上下文现已统一维护在 [`CLAUDE.md`](./CLAUDE.md)。
> Codex / 其他默认读取本文件的 AI 工具，请改读 `CLAUDE.md` 获取完整内容（项目背景、约定、命令、依赖版本、实现现状、踩坑记录、常见错误排查）。
> 本文件仅保留兼容性指针，避免工具读取习惯断裂。

---

- 完整 AI 协作上下文 → **[CLAUDE.md](./CLAUDE.md)** ⭐
- **Agent 生命周期护栏（权限边界规则）** → **[.ai/guardrails.md](./.ai/guardrails.md)** ⭐
- 轻量级项目概览 → **[AGENT.md](./AGENT.md)**
- 文档索引（设计 / 协议 / 性能 / 运维）→ **[docs/README.md](./docs/README.md)**

<!-- cargoy:managed:start -->
## Rust build workflow (cargoy)

- Prefer `cargoy check` over raw `cargo check` after editing `.rs` files: it returns compact root-cause diagnostics (span labels with expected/found, caret + continuation lines, fix suggestions, downstream cascades folded into the root cause) and hides warnings while errors remain. Subdirectory Cargo workspaces (e.g. `src-tauri/Cargo.toml`) are discovered automatically, or pass `--dir PATH`.
- Use `cargoy build`, `cargoy clippy --all-targets`, `cargoy test` (add `--no-run` for compile-only), or `cargoy nextest` for the same treatment. Pass `--timeout SECONDS` on long builds to flush partial diagnostics on timeout or interrupt, and `--include-warnings` only after errors reach 0. `cargoy check --format json` emits `schema: "cargoy.check/1"`.
- Trust the exit code and `ok` field: `FAIL` with `[cargo stderr]` means cargo itself failed (bad manifest, sccache wrapper refusal, build script) even when no compiler diagnostics were parsed.
- Run `cargoy doctor` to audit effective Cargo config (global vs project sccache/incremental conflicts, endpoint reachability, `[profile.dev]` bloat, linker/OS mismatch, shared `CARGO_TARGET_DIR`, outdated setup block — verify with `cargoy setup --check`). Apply its fix hint, e.g. `cargoy init --profile local-fast --write` (single repo) or `cargoy init --profile multi-worktree --write` (parallel git worktrees with sccache).
- Never share one `CARGO_TARGET_DIR` across parallel worktree agents; keep per-worktree `target/` and run `cargoy gc --apply` (add `--merged` or `--merged-only` for clean merged worktrees, `--match PATTERN` to scope by branch/path, `--remove-merged-worktrees` to remove clean merged worktrees themselves, `--sweep-build-hashes` / `--superseded` for Cargo 1.100 per-unit build hashes, `--sweep-incremental` for unused incremental dirs under sccache, `--scan-root` / `--all` across repos) to reclaim space.
- Full workflow: https://github.com/lengyuqu/cargoy/blob/main/SKILL.md
<!-- cargoy:managed:end -->
