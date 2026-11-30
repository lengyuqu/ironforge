#!/usr/bin/env bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IRONFORGE_BIN="${IRONFORGE_BIN:-${ROOT_DIR}/target/release/ironforge}"

if [[ "${IRONFORGE_BIN}" != /* ]]; then
  IRONFORGE_BIN="${ROOT_DIR}/${IRONFORGE_BIN}"
fi

for command in curl git openssl python3 ssh ssh-keygen; do
  if ! command -v "${command}" >/dev/null 2>&1; then
    echo "missing required command: ${command}" >&2
    exit 1
  fi
done

if [[ ! -x "${IRONFORGE_BIN}" ]]; then
  echo "IronForge binary not found: ${IRONFORGE_BIN}" >&2
  echo "build it first with: cargo build --release -p rg-cli" >&2
  exit 1
fi

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ironforge-git-e2e.XXXXXX")"
SERVER_PID=""

cleanup() {
  local status=$?
  trap - EXIT INT TERM
  if [[ -n "${SERVER_PID}" ]] && kill -0 "${SERVER_PID}" 2>/dev/null; then
    kill "${SERVER_PID}" 2>/dev/null || true
    wait "${SERVER_PID}" 2>/dev/null || true
  fi
  if [[ ${status} -ne 0 ]]; then
    echo "git protocol E2E failed; server log follows:" >&2
    tail -200 "${WORK_DIR}/server.log" >&2 || true
  fi
  if [[ "${IRONFORGE_E2E_KEEP_TMP:-0}" == "1" ]]; then
    echo "kept E2E workspace: ${WORK_DIR}" >&2
  else
    rm -rf "${WORK_DIR}"
  fi
  exit "${status}"
}
trap cleanup EXIT INT TERM

free_port() {
  python3 - <<'PY'
import socket
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    print(sock.getsockname()[1])
PY
}

assert_equal() {
  local expected=$1
  local actual=$2
  local message=$3
  if [[ "${expected}" != "${actual}" ]]; then
    echo "assertion failed: ${message}: expected=${expected} actual=${actual}" >&2
    return 1
  fi
}

assert_trace_v2() {
  local trace_file=$1
  local case_name=$2
  if ! grep -q "version 2" "${trace_file}"; then
    echo "${case_name} did not negotiate Protocol V2" >&2
    return 1
  fi
}

git_http() {
  local version=$1
  shift
  git \
    -c "protocol.version=${version}" \
    -c "http.extraHeader=Authorization: Bearer ${TOKEN}" \
    "$@"
}

git_ssh() {
  local version=$1
  shift
  git \
    -c "protocol.version=${version}" \
    -c "core.sshCommand=${SSH_COMMAND}" \
    "$@"
}

HTTP_PORT="$(free_port)"
SSH_PORT="$(free_port)"
while [[ "${SSH_PORT}" == "${HTTP_PORT}" ]]; do
  SSH_PORT="$(free_port)"
done

HTTP_BASE="http://127.0.0.1:${HTTP_PORT}"
USERNAME="protocol-user"
REPO_NAME="protocol-matrix"
HTTP_REPO="${HTTP_BASE}/git/${USERNAME}/${REPO_NAME}"
SSH_REPO="ssh://git@127.0.0.1:${SSH_PORT}/${USERNAME}/${REPO_NAME}"

mkdir -p "${WORK_DIR}/repos"
"${IRONFORGE_BIN}" serve \
  --repo-root "${WORK_DIR}/repos" \
  --http-addr "127.0.0.1:${HTTP_PORT}" \
  --ssh-addr "127.0.0.1:${SSH_PORT}" \
  --host-key "${WORK_DIR}/host-key" \
  --db-url "sqlite://${WORK_DIR}/ironforge.db?mode=rwc" \
  --jwt-secret "git-protocol-e2e-secret-2026" \
  >"${WORK_DIR}/server.log" 2>&1 &
SERVER_PID=$!

for _ in $(seq 1 120); do
  if curl -fsS "${HTTP_BASE}/health" >/dev/null 2>&1; then
    break
  fi
  if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
    echo "IronForge server exited before becoming healthy" >&2
    exit 1
  fi
  sleep 0.25
done
curl -fsS "${HTTP_BASE}/health" >/dev/null

REGISTER_RESPONSE="$(curl -fsS \
  -X POST "${HTTP_BASE}/api/v1/users/register" \
  -H "Content-Type: application/json" \
  -d '{"username":"protocol-user","email":"protocol-user@example.com","password":"Qz7$wRtm"}')"
TOKEN="$(printf '%s' "${REGISTER_RESPONSE}" | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')"

curl -fsS \
  -X POST "${HTTP_BASE}/api/v1/repos" \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"name":"protocol-matrix","is_private":true,"default_branch":"main"}' \
  >/dev/null

ssh-keygen -q -t ed25519 -N "" -f "${WORK_DIR}/client-key"
SSH_PUBLIC_KEY="$(<"${WORK_DIR}/client-key.pub")"
export SSH_PUBLIC_KEY
python3 - <<'PY' >"${WORK_DIR}/ssh-key.json"
import json
import os
print(json.dumps({"title": "git-protocol-e2e", "key": os.environ["SSH_PUBLIC_KEY"]}))
PY
curl -fsS \
  -X POST "${HTTP_BASE}/api/v1/users/ssh-keys" \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  --data-binary "@${WORK_DIR}/ssh-key.json" \
  >/dev/null

SSH_COMMAND="ssh -i ${WORK_DIR}/client-key -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR"

git init -q --initial-branch=main "${WORK_DIR}/seed"
git -C "${WORK_DIR}/seed" config user.name "Protocol Matrix"
git -C "${WORK_DIR}/seed" config user.email "protocol-matrix@example.com"
printf 'initial\n' >"${WORK_DIR}/seed/README.md"
python3 - <<'PY' >"${WORK_DIR}/seed/payload.txt"
print("ironforge-protocol-matrix-" * 4096)
PY
git -C "${WORK_DIR}/seed" add README.md payload.txt
GIT_AUTHOR_DATE="2026-01-01T00:00:00Z" \
  GIT_COMMITTER_DATE="2026-01-01T00:00:00Z" \
  git -C "${WORK_DIR}/seed" commit -q -m "initial protocol matrix commit"

echo "[1/12] HTTP V1 push"
git_http 1 -C "${WORK_DIR}/seed" push "${HTTP_REPO}" main

echo "[2/12] HTTP V1 clone and fetch"
HTTP_V1_TRACE="${WORK_DIR}/http-v1.trace"
GIT_TRACE_PACKET="${HTTP_V1_TRACE}" git_http 1 clone -q "${HTTP_REPO}" "${WORK_DIR}/http-v1"
if grep -q "version 2" "${HTTP_V1_TRACE}"; then
  echo "HTTP V1 case unexpectedly negotiated Protocol V2" >&2
  exit 1
fi
printf 'http-v1-fetch\n' >>"${WORK_DIR}/seed/README.md"
git -C "${WORK_DIR}/seed" add README.md
GIT_AUTHOR_DATE="2026-02-01T00:00:00Z" \
  GIT_COMMITTER_DATE="2026-02-01T00:00:00Z" \
  git -C "${WORK_DIR}/seed" commit -q -m "http v1 fetch commit"
git_http 1 -C "${WORK_DIR}/seed" push "${HTTP_REPO}" main
git_http 1 -C "${WORK_DIR}/http-v1" fetch -q origin
assert_equal \
  "$(git -C "${WORK_DIR}/seed" rev-parse HEAD)" \
  "$(git -C "${WORK_DIR}/http-v1" rev-parse origin/main)" \
  "HTTP V1 fetch result"

echo "[3/12] HTTP V2 clone and fetch"
HTTP_V2_TRACE="${WORK_DIR}/http-v2.trace"
GIT_TRACE_PACKET="${HTTP_V2_TRACE}" git_http 2 clone -q "${HTTP_REPO}" "${WORK_DIR}/http-v2"
assert_trace_v2 "${HTTP_V2_TRACE}" "HTTP clone"
printf 'http-v2-fetch\n' >>"${WORK_DIR}/seed/README.md"
git -C "${WORK_DIR}/seed" add README.md
GIT_AUTHOR_DATE="2026-03-01T00:00:00Z" \
  GIT_COMMITTER_DATE="2026-03-01T00:00:00Z" \
  git -C "${WORK_DIR}/seed" commit -q -m "http v2 fetch commit"
git_http 1 -C "${WORK_DIR}/seed" push "${HTTP_REPO}" main
: >"${HTTP_V2_TRACE}"
GIT_TRACE_PACKET="${HTTP_V2_TRACE}" git_http 2 -C "${WORK_DIR}/http-v2" fetch -q origin
assert_trace_v2 "${HTTP_V2_TRACE}" "HTTP fetch"
assert_equal \
  "$(git -C "${WORK_DIR}/seed" rev-parse HEAD)" \
  "$(git -C "${WORK_DIR}/http-v2" rev-parse origin/main)" \
  "HTTP V2 fetch result"

echo "[4/12] SSH V1 clone"
SSH_V1_TRACE="${WORK_DIR}/ssh-v1.trace"
GIT_TRACE_PACKET="${SSH_V1_TRACE}" git_ssh 1 clone -q "${SSH_REPO}" "${WORK_DIR}/ssh-v1"
if grep -q "version 2" "${SSH_V1_TRACE}"; then
  echo "SSH V1 case unexpectedly negotiated Protocol V2" >&2
  exit 1
fi

echo "[5/12] SSH V1 push and fetch"
git -C "${WORK_DIR}/ssh-v1" config user.name "Protocol Matrix"
git -C "${WORK_DIR}/ssh-v1" config user.email "protocol-matrix@example.com"
printf 'ssh-v1-push\n' >>"${WORK_DIR}/ssh-v1/README.md"
git -C "${WORK_DIR}/ssh-v1" add README.md
GIT_AUTHOR_DATE="2026-04-01T00:00:00Z" \
  GIT_COMMITTER_DATE="2026-04-01T00:00:00Z" \
  git -C "${WORK_DIR}/ssh-v1" commit -q -m "ssh v1 push commit"
git_ssh 1 -C "${WORK_DIR}/ssh-v1" push -q origin main
git_http 2 -C "${WORK_DIR}/http-v2" fetch -q origin
assert_equal \
  "$(git -C "${WORK_DIR}/ssh-v1" rev-parse HEAD)" \
  "$(git -C "${WORK_DIR}/http-v2" rev-parse origin/main)" \
  "SSH V1 push result"

echo "[6/12] SSH V2 clone"
SSH_V2_TRACE="${WORK_DIR}/ssh-v2.trace"
GIT_TRACE_PACKET="${SSH_V2_TRACE}" git_ssh 2 clone -q "${SSH_REPO}" "${WORK_DIR}/ssh-v2"
assert_trace_v2 "${SSH_V2_TRACE}" "SSH clone"

echo "[7/12] SSH V2 fetch"
printf 'ssh-v2-fetch\n' >>"${WORK_DIR}/ssh-v1/README.md"
git -C "${WORK_DIR}/ssh-v1" add README.md
GIT_AUTHOR_DATE="2026-05-01T00:00:00Z" \
  GIT_COMMITTER_DATE="2026-05-01T00:00:00Z" \
  git -C "${WORK_DIR}/ssh-v1" commit -q -m "ssh v2 fetch commit"
git_ssh 1 -C "${WORK_DIR}/ssh-v1" push -q origin main
: >"${SSH_V2_TRACE}"
GIT_TRACE_PACKET="${SSH_V2_TRACE}" git_ssh 2 -C "${WORK_DIR}/ssh-v2" fetch -q origin
assert_trace_v2 "${SSH_V2_TRACE}" "SSH fetch"
assert_equal \
  "$(git -C "${WORK_DIR}/ssh-v1" rev-parse HEAD)" \
  "$(git -C "${WORK_DIR}/ssh-v2" rev-parse origin/main)" \
  "SSH V2 fetch result"

echo "[8/12] HTTP V2 shallow clone, deepen, and unshallow"
HTTP_SHALLOW_TRACE="${WORK_DIR}/http-shallow.trace"
GIT_TRACE_PACKET="${HTTP_SHALLOW_TRACE}" git_http 2 clone -q --depth=1 \
  "${HTTP_REPO}" "${WORK_DIR}/http-shallow"
assert_trace_v2 "${HTTP_SHALLOW_TRACE}" "HTTP shallow clone"
assert_equal "1" "$(git -C "${WORK_DIR}/http-shallow" rev-list --count HEAD)" \
  "HTTP depth=1 commit count"
if [[ ! -s "${WORK_DIR}/http-shallow/.git/shallow" ]]; then
  echo "HTTP depth=1 clone did not record a shallow boundary" >&2
  exit 1
fi
git_http 2 -C "${WORK_DIR}/http-shallow" fetch -q --deepen=2 origin
assert_equal "3" "$(git -C "${WORK_DIR}/http-shallow" rev-list --count origin/main)" \
  "HTTP deepen=2 commit count"
git_http 2 -C "${WORK_DIR}/http-shallow" fetch -q --unshallow origin
if [[ -e "${WORK_DIR}/http-shallow/.git/shallow" ]]; then
  echo "HTTP unshallow left a shallow boundary file" >&2
  exit 1
fi
assert_equal \
  "$(git -C "${WORK_DIR}/ssh-v1" rev-list --count HEAD)" \
  "$(git -C "${WORK_DIR}/http-shallow" rev-list --count origin/main)" \
  "HTTP unshallow history"

echo "[9/12] SSH V2 shallow clone"
SSH_SHALLOW_TRACE="${WORK_DIR}/ssh-shallow.trace"
GIT_TRACE_PACKET="${SSH_SHALLOW_TRACE}" git_ssh 2 clone -q --depth=2 \
  "${SSH_REPO}" "${WORK_DIR}/ssh-shallow"
assert_trace_v2 "${SSH_SHALLOW_TRACE}" "SSH shallow clone"
assert_equal "2" "$(git -C "${WORK_DIR}/ssh-shallow" rev-list --count HEAD)" \
  "SSH depth=2 commit count"
if [[ ! -s "${WORK_DIR}/ssh-shallow/.git/shallow" ]]; then
  echo "SSH depth=2 clone did not record a shallow boundary" >&2
  exit 1
fi

echo "[10/12] HTTP V2 shallow-exclude clone"
SHALLOW_ROOT="$(git -C "${WORK_DIR}/ssh-v1" rev-list --max-parents=0 HEAD)"
git -C "${WORK_DIR}/ssh-v1" tag shallow-cut "${SHALLOW_ROOT}"
git_ssh 1 -C "${WORK_DIR}/ssh-v1" push -q origin refs/tags/shallow-cut
HTTP_EXCLUDE_TRACE="${WORK_DIR}/http-shallow-exclude.trace"
GIT_TRACE_PACKET="${HTTP_EXCLUDE_TRACE}" git_http 2 clone -q \
  --shallow-exclude=refs/tags/shallow-cut \
  "${HTTP_REPO}" "${WORK_DIR}/http-shallow-exclude"
assert_trace_v2 "${HTTP_EXCLUDE_TRACE}" "HTTP shallow-exclude clone"
assert_equal \
  "$(( $(git -C "${WORK_DIR}/ssh-v1" rev-list --count HEAD) - 1 ))" \
  "$(git -C "${WORK_DIR}/http-shallow-exclude" rev-list --count HEAD)" \
  "HTTP shallow-exclude history"
if [[ ! -s "${WORK_DIR}/http-shallow-exclude/.git/shallow" ]]; then
  echo "HTTP shallow-exclude clone did not record a shallow boundary" >&2
  exit 1
fi

echo "[11/12] HTTP V2 shallow-since clone"
HTTP_SINCE_TRACE="${WORK_DIR}/http-shallow-since.trace"
GIT_TRACE_PACKET="${HTTP_SINCE_TRACE}" git_http 2 clone -q \
  --shallow-since=2026-03-15T00:00:00Z \
  "${HTTP_REPO}" "${WORK_DIR}/http-shallow-since"
assert_trace_v2 "${HTTP_SINCE_TRACE}" "HTTP shallow-since clone"
assert_equal "2" \
  "$(git -C "${WORK_DIR}/http-shallow-since" rev-list --count HEAD)" \
  "HTTP shallow-since history"
if [[ ! -s "${WORK_DIR}/http-shallow-since/.git/shallow" ]]; then
  echo "HTTP shallow-since clone did not record a shallow boundary" >&2
  exit 1
fi

echo "[12/12] HTTP and SSH V2 partial clone filters"
HTTP_PARTIAL_TRACE="${WORK_DIR}/http-partial.trace"
GIT_TRACE_PACKET="${HTTP_PARTIAL_TRACE}" git_http 2 clone -q --no-checkout \
  --filter=blob:none "${HTTP_REPO}" "${WORK_DIR}/http-partial"
assert_trace_v2 "${HTTP_PARTIAL_TRACE}" "HTTP blob:none partial clone"
if ! grep -q "filter blob:none" "${HTTP_PARTIAL_TRACE}"; then
  echo "HTTP partial clone did not request blob:none" >&2
  exit 1
fi
assert_equal "true" \
  "$(git -C "${WORK_DIR}/http-partial" config --get remote.origin.promisor)" \
  "HTTP promisor configuration"
if ! GIT_NO_LAZY_FETCH=1 git -C "${WORK_DIR}/http-partial" \
  rev-list --objects --missing=print HEAD | grep -q '^?'; then
  echo "HTTP blob:none clone did not omit any objects" >&2
  exit 1
fi
HTTP_PAYLOAD_OID="$(git -C "${WORK_DIR}/http-partial" rev-parse HEAD:payload.txt)"
HTTP_LAZY_TRACE="${WORK_DIR}/http-partial-lazy.trace"
GIT_TRACE_PACKET="${HTTP_LAZY_TRACE}" git_http 2 \
  -C "${WORK_DIR}/http-partial" checkout -q main
if ! grep -q "want ${HTTP_PAYLOAD_OID}" "${HTTP_LAZY_TRACE}"; then
  echo "HTTP checkout did not lazily request the missing payload blob" >&2
  exit 1
fi
git -C "${WORK_DIR}/http-partial" cat-file -e "${HTTP_PAYLOAD_OID}"
test -f "${WORK_DIR}/http-partial/payload.txt"

SSH_PARTIAL_TRACE="${WORK_DIR}/ssh-partial.trace"
GIT_TRACE_PACKET="${SSH_PARTIAL_TRACE}" git_ssh 2 clone -q --no-checkout \
  --filter=tree:0 "${SSH_REPO}" "${WORK_DIR}/ssh-partial"
assert_trace_v2 "${SSH_PARTIAL_TRACE}" "SSH tree:0 partial clone"
git -C "${WORK_DIR}/ssh-partial" config core.sshCommand "${SSH_COMMAND}"
git -C "${WORK_DIR}/ssh-partial" config protocol.version 2
if ! grep -q "filter tree:0" "${SSH_PARTIAL_TRACE}"; then
  echo "SSH partial clone did not request tree:0" >&2
  exit 1
fi
if ! GIT_NO_LAZY_FETCH=1 git -C "${WORK_DIR}/ssh-partial" \
  rev-list --objects --missing=print HEAD | grep -q '^?'; then
  echo "SSH tree:0 clone did not omit any objects" >&2
  exit 1
fi
SSH_LAZY_TRACE="${WORK_DIR}/ssh-partial-lazy.trace"
GIT_TRACE_PACKET="${SSH_LAZY_TRACE}" git_ssh 2 \
  -C "${WORK_DIR}/ssh-partial" checkout -q main
if ! grep -q "want " "${SSH_LAZY_TRACE}"; then
  echo "SSH checkout did not lazily request missing objects" >&2
  exit 1
fi
git -C "${WORK_DIR}/ssh-partial" cat-file -e 'HEAD^{tree}'
test -f "${WORK_DIR}/ssh-partial/payload.txt"

# combine: / object:type filters. `object:type=tree` keeps trees and the tip
# commit but no blobs, so the checkout has to lazily fetch every file.
HTTP_COMBINE_TRACE="${WORK_DIR}/http-combine.trace"
GIT_TRACE_PACKET="${HTTP_COMBINE_TRACE}" git_http 2 clone -q --no-checkout \
  --filter=combine:object:type=tree+blob:none "${HTTP_REPO}" "${WORK_DIR}/http-combine"
assert_trace_v2 "${HTTP_COMBINE_TRACE}" "HTTP combine: partial clone"
if ! grep -q "filter combine:object:type=tree+blob:none" "${HTTP_COMBINE_TRACE}"; then
  echo "HTTP combine: clone did not send the combined filter" >&2
  exit 1
fi
# A combined filter that keeps trees must omit blobs.
if ! GIT_NO_LAZY_FETCH=1 git -C "${WORK_DIR}/http-combine" \
  rev-list --objects --missing=print HEAD | grep -q '^?'; then
  echo "HTTP combine: clone did not omit any objects" >&2
  exit 1
fi
# Trees survive object:type=tree, so they are present without a lazy fetch.
git -C "${WORK_DIR}/http-combine" cat-file -e 'HEAD^{tree}'
HTTP_COMBINE_PAYLOAD_OID="$(git -C "${WORK_DIR}/http-combine" rev-parse HEAD:payload.txt)"
HTTP_COMBINE_LAZY_TRACE="${WORK_DIR}/http-combine-lazy.trace"
GIT_TRACE_PACKET="${HTTP_COMBINE_LAZY_TRACE}" git_http 2 \
  -C "${WORK_DIR}/http-combine" checkout -q main
if ! grep -q "want ${HTTP_COMBINE_PAYLOAD_OID}" "${HTTP_COMBINE_LAZY_TRACE}"; then
  echo "HTTP combine: checkout did not lazily request the missing payload blob" >&2
  exit 1
fi
git -C "${WORK_DIR}/http-combine" cat-file -e "${HTTP_COMBINE_PAYLOAD_OID}"
test -f "${WORK_DIR}/http-combine/payload.txt"

# ── git push --delete ──────────────────────────────────────────────────
# The deletion goes through the same guard as DELETE /repos/{o}/{n}/branches/
# {x}: token branch limits, the default branch, protection rules and open pull
# requests. Refusals come back per ref in report-status, which the client shows
# as `remote: <reason>`.
echo "delete: git push --delete runs the branch policy (HTTP and SSH)"

# A branch pushed over HTTP can be deleted over HTTP.
git_http 1 -C "${WORK_DIR}/seed" push -q "${HTTP_REPO}" main:refs/heads/delete-over-http
if ! git_http 1 ls-remote --heads "${HTTP_REPO}" delete-over-http | grep -q delete-over-http; then
  echo "delete: the branch to delete was not created" >&2
  exit 1
fi
git_http 1 -C "${WORK_DIR}/seed" push -q "${HTTP_REPO}" --delete delete-over-http
if git_http 1 ls-remote --heads "${HTTP_REPO}" delete-over-http | grep -q delete-over-http; then
  echo "delete: HTTP push --delete left the branch behind" >&2
  exit 1
fi

# ... and the same over SSH.
git_ssh 1 -C "${WORK_DIR}/seed" push -q "${SSH_REPO}" main:refs/heads/delete-over-ssh
git_ssh 1 -C "${WORK_DIR}/seed" push -q "${SSH_REPO}" --delete delete-over-ssh
if git_ssh 1 ls-remote --heads "${SSH_REPO}" delete-over-ssh | grep -q delete-over-ssh; then
  echo "delete: SSH push --delete left the branch behind" >&2
  exit 1
fi

# Both deletions left an audit row: the same action the REST endpoint writes,
# with `via` saying which transport it came through. (The e2e user is the first
# registered one, so it may read /admin/audit/logs.)
AUDIT_ECHO="$(curl -fsS -H "Authorization: Bearer ${TOKEN}" \
  "${HTTP_BASE}/api/v1/admin/audit/logs?per_page=50")"
# `details` comes back as a JSON string, so the markers are matched unquoted.
for want in 'git_push' 'git_ssh' 'delete-over-http' 'delete-over-ssh'; do
  if ! printf '%s' "${AUDIT_ECHO}" | grep -q -- "${want}"; then
    echo "delete: the audit log is missing ${want}:" >&2
    printf '%s\n' "${AUDIT_ECHO}" >&2
    exit 1
  fi
done

# The default branch is refused, and the client is told why.
if git_http 1 -C "${WORK_DIR}/seed" push -q "${HTTP_REPO}" --delete main 2>"${WORK_DIR}/delete-main.out"; then
  echo "delete: deleting the default branch over HTTP must fail" >&2
  exit 1
fi
if ! grep -q "default branch" "${WORK_DIR}/delete-main.out"; then
  echo "delete: the refusal did not explain that this is the default branch:" >&2
  cat "${WORK_DIR}/delete-main.out" >&2
  exit 1
fi
if git_http 1 ls-remote --heads "${HTTP_REPO}" main | grep -q main; then
  :
else
  echo "delete: the default branch disappeared" >&2
  exit 1
fi

# A protected branch is refused too (the rule is created over the REST API with
# the same token the push uses).
git_http 1 -C "${WORK_DIR}/seed" push -q "${HTTP_REPO}" main:refs/heads/release/keep
if ! curl -fsS -X POST -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' \
  -d '{"branch_name": "release/keep"}' \
  "${HTTP_BASE}/api/v1/repos/${USERNAME}/${REPO_NAME}/branches/protection" >/dev/null; then
  echo "delete: could not create the branch protection rule" >&2
  exit 1
fi
if git_http 1 -C "${WORK_DIR}/seed" push -q "${HTTP_REPO}" --delete release/keep 2>"${WORK_DIR}/delete-protected.out"; then
  echo "delete: deleting a protected branch must fail" >&2
  exit 1
fi
if ! grep -q "protected" "${WORK_DIR}/delete-protected.out"; then
  echo "delete: the refusal did not mention the protection rule:" >&2
  cat "${WORK_DIR}/delete-protected.out" >&2
  exit 1
fi

# Tags keep their own rules: deleting one through the branch path is refused.
git_http 1 -C "${WORK_DIR}/seed" tag delete-me-tag
git_http 1 -C "${WORK_DIR}/seed" push -q "${HTTP_REPO}" delete-me-tag
if git_http 1 -C "${WORK_DIR}/seed" push -q "${HTTP_REPO}" --delete delete-me-tag 2>"${WORK_DIR}/delete-tag.out"; then
  echo "delete: deleting a tag over the branch path must fail" >&2
  exit 1
fi
if ! grep -q "only branches can be deleted" "${WORK_DIR}/delete-tag.out"; then
  echo "delete: the tag refusal did not say why:" >&2
  cat "${WORK_DIR}/delete-tag.out" >&2
  exit 1
fi

# A successful SSH push must update the existing PR head and trigger push CI.
echo "SSH post-push: sync PR head and trigger CI"
git -C "${WORK_DIR}/seed" checkout -qb ssh-hooks main
printf 'SSH review branch\n' >"${WORK_DIR}/seed/review.txt"
git -C "${WORK_DIR}/seed" add review.txt
git -C "${WORK_DIR}/seed" commit -qm "open a review branch"
git_ssh 1 -C "${WORK_DIR}/seed" push -q "${SSH_REPO}" ssh-hooks
REPO_API="${HTTP_BASE}/api/v1/repos/${USERNAME}/${REPO_NAME}"
PR_NUMBER="$(curl -fsS -X POST "${REPO_API}/pulls" \
  -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' \
  -d '{"title":"SSH post-push regression","head":"ssh-hooks","base":"main"}' \
  | python3 -c 'import json, sys; print(json.load(sys.stdin)["number"])')"

cat >"${WORK_DIR}/seed/.ironforge-ci.yml" <<'YAML'
stages: [verify]
review:
  stage: verify
  when: manual
  script:
    - echo review
YAML
git -C "${WORK_DIR}/seed" add .ironforge-ci.yml
git -C "${WORK_DIR}/seed" commit -qm "add CI to the review branch"
SSH_HOOK_SHA="$(git -C "${WORK_DIR}/seed" rev-parse HEAD)"
git_ssh 1 -C "${WORK_DIR}/seed" push -q "${SSH_REPO}" ssh-hooks

for _ in $(seq 1 60); do
  PR_SHA="$(curl -fsS -H "Authorization: Bearer ${TOKEN}" "${REPO_API}/pulls/${PR_NUMBER}" \
    | python3 -c 'import json, sys; print(json.load(sys.stdin)["head_sha"])')"
  PIPELINE_FOUND="$(curl -fsS -H "Authorization: Bearer ${TOKEN}" "${REPO_API}/pipelines" \
    | python3 -c 'import json, sys
print(any(p["commit_sha"] == sys.argv[1] and p["trigger_type"] == "push"
          for p in json.load(sys.stdin)["data"]))' "${SSH_HOOK_SHA}")"
  if [[ "${PR_SHA}" == "${SSH_HOOK_SHA}" && "${PIPELINE_FOUND}" == "True" ]]; then
    break
  fi
  sleep 0.15
done
assert_equal "${SSH_HOOK_SHA}" "${PR_SHA}" "SSH push updates the PR head in the API"
assert_equal "True" "${PIPELINE_FOUND}" "SSH push creates a pipeline for the new commit"
PUBLISHED_PR_SHA="$(git --git-dir="${WORK_DIR}/repos/${USERNAME}/${REPO_NAME}.git" \
  rev-parse "refs/pull/${PR_NUMBER}/head")"
assert_equal "${SSH_HOOK_SHA}" "${PUBLISHED_PR_SHA}" "SSH push updates the PR fetch ref"

# HTTPS: a second instance serving a throwaway certificate generated for this
# run (the same generator the `load_tls_config` unit tests use). This is the only
# place the real binary is started in TLS mode, which is where a missing rustls
# crypto provider shows up (it panics on start-up and nothing else in this
# matrix would notice).
TLS_FIXTURES="${WORK_DIR}/tls"
"${ROOT_DIR}/scripts/gen-test-tls.sh" "${TLS_FIXTURES}"
TLS_HOST="ironforge-test.invalid"
TLS_HTTP_PORT="$(free_port)"
TLS_SSH_PORT="$(free_port)"
while [[ "${TLS_HTTP_PORT}" == "${HTTP_PORT}" || "${TLS_HTTP_PORT}" == "${SSH_PORT}" || "${TLS_SSH_PORT}" == "${TLS_HTTP_PORT}" ]]; do
  TLS_HTTP_PORT="$(free_port)"
  TLS_SSH_PORT="$(free_port)"
done
mkdir -p "${WORK_DIR}/tls-repos"
"${IRONFORGE_BIN}" serve \
  --repo-root "${WORK_DIR}/tls-repos" \
  --http-addr "127.0.0.1:${TLS_HTTP_PORT}" \
  --ssh-addr "127.0.0.1:${TLS_SSH_PORT}" \
  --host-key "${WORK_DIR}/host-key" \
  --db-url "sqlite://${WORK_DIR}/ironforge-tls.db?mode=rwc" \
  --jwt-secret "git-protocol-e2e-secret-2026" \
  --tls-cert "${TLS_FIXTURES}/ec.crt" \
  --tls-key "${TLS_FIXTURES}/ec-pkcs8.key" \
  >"${WORK_DIR}/server-tls.log" 2>&1 &
TLS_SERVER_PID=$!
tls_curl() {
  # `--noproxy '*'`: the test host name is a made-up .invalid name that only
  # `--resolve` maps to 127.0.0.1. no_proxy matches names, not the resolved
  # address, so on a runner with https_proxy set curl would hand the name to the
  # proxy, which cannot resolve it (the symptom is a connection reset).
  curl -fsS --noproxy '*' --max-time 5 --cacert "${TLS_FIXTURES}/ec.crt" \
    --resolve "${TLS_HOST}:${TLS_HTTP_PORT}:127.0.0.1" "$@"
}
for _ in $(seq 1 120); do
  if tls_curl "https://${TLS_HOST}:${TLS_HTTP_PORT}/health" >/dev/null 2>&1; then
    break
  fi
  if ! kill -0 "${TLS_SERVER_PID}" 2>/dev/null; then
    echo "IronForge TLS server exited before becoming healthy" >&2
    tail -50 "${WORK_DIR}/server-tls.log" >&2 || true
    exit 1
  fi
  sleep 0.25
done
if ! tls_curl "https://${TLS_HOST}:${TLS_HTTP_PORT}/health" | grep -q '"status":"ok"'; then
  echo "HTTPS: /health did not answer over a verified TLS connection" >&2
  echo "--- TLS server alive: $(kill -0 "${TLS_SERVER_PID}" 2>/dev/null && echo yes || echo no); port ${TLS_HTTP_PORT}" >&2
  { ss -ltnp 2>/dev/null || netstat -ltn 2>/dev/null; } | grep -E ":(${TLS_HTTP_PORT}|${TLS_SSH_PORT}|${HTTP_PORT}|${SSH_PORT}) " >&2 || true
  echo "--- TLS server log (last 60 lines)" >&2
  tail -60 "${WORK_DIR}/server-tls.log" >&2 || true
  echo "--- one verbose attempt" >&2
  tls_curl -v "https://${TLS_HOST}:${TLS_HTTP_PORT}/health" >&2 || true
  kill "${TLS_SERVER_PID}" 2>/dev/null || true
  exit 1
fi
# The listener must not also answer plain HTTP.
if curl -fsS --max-time 3 "http://127.0.0.1:${TLS_HTTP_PORT}/health" >/dev/null 2>&1; then
  echo "HTTPS: the TLS port answered a plain HTTP request" >&2
  kill "${TLS_SERVER_PID}" 2>/dev/null || true
  exit 1
fi
kill "${TLS_SERVER_PID}" 2>/dev/null || true
wait "${TLS_SERVER_PID}" 2>/dev/null || true

echo "Git protocol E2E matrix passed:"
echo "  HTTP V1: clone/fetch/push"
echo "  HTTP V2: clone/fetch"
echo "  SSH V1: clone/fetch/push"
echo "  SSH V2: clone/fetch"
echo "  SSH post-push: PR API head, PR fetch ref, and CI trigger"
echo "  shallow/deepen: HTTP clone/deepen/unshallow/exclude/since and SSH clone"
echo "  partial clone filter: HTTP blob:none, SSH tree:0, HTTP combine:object:type=tree+blob:none with lazy fetch"
echo "  HTTPS: server starts with a PEM certificate and answers over verified TLS"
echo "  delete: git push --delete over HTTP and SSH, default/protected/tag refusals"
