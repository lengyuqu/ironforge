//! T11 (and the MCP part of T09): the real `ironforge-mcp` binary over stdio,
//! against a recording stub of the IronForge REST API.
//!
//! The stub lets the tests assert exactly what the tools send (paths, headers,
//! bodies) and inject error responses. Behaviour against the real server is
//! covered by the C06 end-to-end run.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

const SECRET: &str = "ifs_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";

// ── stub REST API ─────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

type Handler = Box<dyn Fn(&Req) -> (u16, String) + Send + Sync>;

struct Stub {
    url: String,
    requests: Arc<Mutex<Vec<Req>>>,
}

impl Stub {
    fn spawn(handler: Handler) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        // One thread per connection: a connection that never sends a request
        // (a client that connected and went quiet) must not stop the stub from
        // answering everyone else.
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = handler.clone();
                let log = log.clone();
                std::thread::spawn(move || serve(stream, &handler, &log));
            }
        });
        Stub { url, requests }
    }

    fn requests(&self) -> Vec<Req> {
        self.requests.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, handler: &Handler, log: &Arc<Mutex<Vec<Req>>>) {
    // A peer that stops talking is dropped after a while instead of holding the
    // connection (and, before, the whole stub) forever.
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(20)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, path) = (
        parts.next().unwrap_or("").to_string(),
        parts.next().unwrap_or("").to_string(),
    );
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 {
            return;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut raw = vec![0u8; len];
    if reader.read_exact(&mut raw).is_err() {
        return;
    }
    let body = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let req = Req {
        method,
        path,
        headers,
        body,
    };
    let (status, text) = handler(&req);
    log.lock().unwrap().push(req);
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
}

/// A server that behaves like a minimal collaboration API.
fn happy_handler() -> Handler {
    Box::new(|req| {
        let p = req.path.as_str();
        if req.method == "POST" && p.ends_with("/collaboration/sessions") {
            (201, json!({"session": {"id": SESSION_ID, "display_name": req.body["display_name"], "client_kind": req.body["client_kind"], "state": "online", "origin": "user_content"}, "session_secret": SECRET}).to_string())
        } else if p.ends_with("/heartbeat") {
            (
                200,
                json!({"id": SESSION_ID, "state": "online"}).to_string(),
            )
        } else if p.ends_with("/end") {
            (204, String::new())
        } else if p.contains("/messages") && req.method == "POST" {
            (
                201,
                json!({"id": "m1", "seq": 1, "client_message_id": req.body["client_message_id"]})
                    .to_string(),
            )
        } else {
            (200, json!({"ok": true, "path": p}).to_string())
        }
    })
}

// ── MCP client over stdio ───────────────────────────────────────────

/// How long one JSON-RPC round trip may take before the child is killed.
///
/// This file runs its tests in parallel (21 of them), each with its own
/// `ironforge-mcp` child, on a two-core CI runner; 60 seconds was not enough
/// there -- four tests timed out at exactly 60s while the other 17 passed.
/// Override with `IRONFORGE_MCP_TEST_TIMEOUT_SECS` when bisecting.
fn reply_timeout() -> std::time::Duration {
    let secs = std::env::var("IRONFORGE_MCP_TEST_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(180);
    std::time::Duration::from_secs(secs)
}

struct Mcp {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn start(api: &str, session_file: Option<&std::path::Path>) -> Mcp {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ironforge-mcp"));
        cmd.env("IRONFORGE_URL", api)
            .env("IRONFORGE_PAT", "pat-for-tests")
            .env("RUST_LOG", "trace")
            .env_remove("IRONFORGE_COLLAB_SESSION_FILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(file) = session_file {
            cmd.env("IRONFORGE_COLLAB_SESSION_FILE", file);
        }
        let mut child = cmd.spawn().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        Mcp {
            child,
            reader,
            next_id: 1,
        }
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        // If the server never answers, fail with what it said instead of
        // hanging until the CI job's own deadline.
        let (done, watch) = std::sync::mpsc::channel::<()>();
        let pid = self.child.id();
        let watchdog = std::thread::spawn(move || {
            if matches!(
                watch.recv_timeout(reply_timeout()),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
                true
            } else {
                false
            }
        });
        let mut out = String::new();
        let read = self.reader.read_line(&mut out);
        drop(done);
        let killed = watchdog.join().unwrap_or(false);
        if killed || read.map(|n| n == 0).unwrap_or(true) {
            let mut stderr = String::new();
            if let Some(mut err) = self.child.stderr.take() {
                let _ = err.read_to_string(&mut stderr);
            }
            let tail: String = stderr
                .chars()
                .rev()
                .take(4000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            panic!(
                "ironforge-mcp gave no answer to `{method}` (request id {id}, {}); its stderr ends with:\n{tail}",
                if killed {
                    "no reply within the timeout, killed".to_string()
                } else {
                    "stdout closed".to_string()
                },
            );
        }
        let resp: Value =
            serde_json::from_str(&out).unwrap_or_else(|_| panic!("bad response {out:?}"));
        assert_eq!(resp["id"], id);
        resp
    }

    /// Call a tool; returns `(isError, text)`.
    fn tool(&mut self, name: &str, args: Value) -> (bool, String) {
        let resp = self.rpc("tools/call", json!({"name": name, "arguments": args}));
        let result = &resp["result"];
        assert!(result.is_object(), "no result: {resp}");
        (
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"].as_str().unwrap().to_string(),
        )
    }

    fn tool_json(&mut self, name: &str, args: Value) -> (bool, Value) {
        let (is_error, text) = self.tool(name, args);
        (
            is_error,
            serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text}")),
        )
    }

    /// Stop the process and return everything it wrote to stderr.
    fn stop(mut self) -> String {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        stderr
    }
}

fn start_args() -> Value {
    json!({"owner": "o", "repo": "r", "display_name": "Agent A", "client_kind": "test"})
}

// ── tests ───────────────────────────────────────────────────────────

#[test]
fn message_pages_stay_json_and_resume_after_the_last_returned_message() {
    let message = "é\n".repeat(10_000);
    let stub = Stub::spawn(Box::new(move |req| {
        let after_seq = req
            .path
            .split_once("?after_seq=")
            .map_or(0, |(_, seq)| seq.parse().unwrap());
        let items: Vec<_> = (after_seq + 1..=8)
            .map(|seq| json!({"seq": seq, "body": message}))
            .collect();
        (
            200,
            json!({"items": items, "next_after_seq": 8, "has_more": false}).to_string(),
        )
    }));
    let mut mcp = Mcp::start(&stub.url, None);

    let mut received = Vec::new();
    let mut after_seq = 0;
    loop {
        let (is_error, text) = mcp.tool(
            "collab_list_messages",
            json!({"owner": "o", "repo": "r", "task_id": "t1", "after_seq": after_seq}),
        );
        assert!(!is_error);
        assert!(text.len() <= 256 * 1024);
        let page: Value =
            serde_json::from_str(&text).expect("a bounded message page is valid JSON");
        let messages = page["items"].as_array().unwrap();
        assert!(!messages.is_empty());
        for message in messages {
            assert_eq!(message["body"].as_str().unwrap().len(), 30_000);
            received.push(message["seq"].as_i64().unwrap());
        }
        let cursor = page["next_after_seq"].as_i64().unwrap();
        assert_eq!(Some(&cursor), received.last());
        assert!(cursor > after_seq && cursor <= 8);
        if !page["has_more"].as_bool().unwrap() {
            break;
        }
        after_seq = cursor;
    }
    assert_eq!(received, (1..=8).collect::<Vec<_>>());
    assert!(
        stub.requests().len() > 1,
        "the first page reaches the byte limit"
    );
    mcp.stop();
}

#[test]
fn an_oversize_collaboration_result_is_a_structured_tool_error() {
    let stub = Stub::spawn(Box::new(|_| {
        (200, json!({"items": ["x".repeat(256 * 1024)]}).to_string())
    }));
    let mut mcp = Mcp::start(&stub.url, None);
    let (is_error, output) = mcp.tool_json("collab_list_tasks", json!({"owner": "o", "repo": "r"}));
    assert!(is_error);
    assert_eq!(output["error"]["code"], "OUTPUT_TOO_LARGE");
    mcp.stop();
}

#[test]
fn t11_tools_list_advertises_complete_schemas() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let resp = mcp.rpc("tools/list", json!({}));
    let tools = resp["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for expected in [
        "list_repos",
        "read_file",
        "collab_start_session",
        "collab_list_sessions",
        "collab_create_task",
        "collab_get_task",
        "collab_update_task",
        "collab_list_messages",
        "collab_send_message",
        "collab_mark_read",
        "collab_create_handoff",
        "collab_list_handoffs",
        "collab_accept_handoff",
        "collab_cancel_handoff",
        "collab_heartbeat",
        "collab_end_session",
        "collab_list_tasks",
        "collab_get_rules",
        "collab_get_inbox",
        "collab_claim_task",
        "collab_list_takeovers",
        "collab_ask_question",
        "collab_list_questions",
        "collab_get_question",
        "collab_answer_question",
        "collab_cancel_question",
        "collab_create_work_package",
        "collab_list_work_packages",
        "collab_get_work_package",
        "collab_get_completion_status",
        "collab_get_dependencies",
        "collab_add_dependency",
        "collab_remove_dependency",
        "collab_list_notices",
        "collab_ack_notice",
        "collab_confirm_receipt",
        "collab_get_delivery",
    ] {
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }
    let by = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap();

    let update = &by("collab_update_task")["inputSchema"];
    assert!(
        update["required"]
            .as_array()
            .unwrap()
            .contains(&json!("expected_version")),
        "version condition"
    );
    assert_eq!(
        update["properties"]["status"]["enum"],
        json!(["open", "in_progress", "waiting", "blocked", "done"])
    );
    let send = &by("collab_send_message")["inputSchema"];
    assert_eq!(
        send["properties"]["kind"]["enum"],
        json!(["note", "help", "blocker"])
    );
    assert_eq!(send["properties"]["body"]["maxLength"], 32768);
    assert_eq!(send["properties"]["body"]["minLength"], 1);
    assert_eq!(
        by("collab_create_task")["inputSchema"]["properties"]["title"]["maxLength"],
        200
    );
    for t in tools
        .iter()
        .filter(|t| t["name"].as_str().unwrap().starts_with("collab_"))
    {
        assert_eq!(
            t["inputSchema"]["additionalProperties"], false,
            "{}",
            t["name"]
        );
    }
    // The secret is not an input of any tool.
    assert!(!resp.to_string().contains("session_secret"));
    mcp.stop();
}

/// T09 (MCP): the secret never reaches the model, logs or later tool output,
/// yet later calls authenticate with it.
#[test]
fn t09_t11_secret_is_used_but_never_shown() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let mut seen = Vec::new();

    let (err, start) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err, "{start}");
    assert_eq!(
        (start["id"].as_str(), start["resumed"].as_bool()),
        (Some(SESSION_ID), Some(false))
    );
    seen.push(start.to_string());

    for (tool, args) in [
        (
            "collab_create_task",
            json!({"owner": "o", "repo": "r", "title": "t", "owner_session_id": "self"}),
        ),
        (
            "collab_send_message",
            json!({"owner": "o", "repo": "r", "task_id": "t1", "kind": "note", "body": "hi"}),
        ),
        ("collab_heartbeat", json!({"owner": "o", "repo": "r"})),
        ("collab_list_sessions", json!({"owner": "o", "repo": "r"})),
    ] {
        let (err, out) = mcp.tool(tool, args);
        assert!(!err, "{tool}: {out}");
        seen.push(out);
    }

    for text in &seen {
        assert!(
            !text.contains(SECRET),
            "tool output leaked the secret: {text}"
        );
        assert!(!text.contains("session_secret"), "{text}");
    }

    let reqs = stub.requests();
    // Registration carried only the account PAT; later calls carried the session pair.
    assert_eq!(
        reqs[0].headers.get("authorization").map(String::as_str),
        Some("Bearer pat-for-tests")
    );
    assert!(!reqs[0].headers.contains_key("x-ironforge-session-secret"));
    for r in &reqs[1..] {
        if r.method == "GET" && r.path.contains("/sessions") {
            continue; // discovery needs no session
        }
        assert_eq!(
            r.headers
                .get("x-ironforge-session-secret")
                .map(String::as_str),
            Some(SECRET),
            "{} {}",
            r.method,
            r.path
        );
        assert_eq!(
            r.headers.get("x-ironforge-session").map(String::as_str),
            Some(SESSION_ID)
        );
        assert!(!r.path.contains(SECRET), "secret in URL");
        assert!(!r.body.to_string().contains(SECRET), "secret in body");
    }
    // "self" was resolved to the real session id before it left the process.
    let create = reqs
        .iter()
        .find(|r| r.path.ends_with("/tasks") && r.method == "POST")
        .unwrap();
    assert_eq!(create.body["owner_session_id"], SESSION_ID);

    let stderr = mcp.stop();
    assert!(!stderr.contains(SECRET), "process log leaked the secret");
}

#[test]
fn t11_server_errors_become_structured_tool_errors() {
    let stub = Stub::spawn(Box::new(|req| {
        match req.path.as_str() {
        p if p.ends_with("/sessions") && req.method == "POST" => (201, json!({"session": {"id": SESSION_ID}, "session_secret": SECRET}).to_string()),
        p if p.contains("/tasks/conflict") => (409, json!({"error": {"code": "VERSION_CONFLICT", "message": "stale", "details": {"current_version": 3}}}).to_string()),
        p if p.contains("/tasks/echo") => (400, json!({"error": {"code": "BAD_REQUEST", "message": format!("you sent {SECRET}")}}).to_string()),
        p if p.contains("/tasks/html") => (502, "<html>bad gateway</html>".to_string()),
        p if p.contains("/tasks/missing") => (404, json!({"error": {"code": "NOT_FOUND", "message": "task not found"}}).to_string()),
        _ => (200, "{}".to_string()),
    }
    }));
    let mut mcp = Mcp::start(&stub.url, None);
    mcp.tool("collab_start_session", start_args());

    let (is_error, v) = mcp.tool_json(
        "collab_get_task",
        json!({"owner": "o", "repo": "r", "task_id": "conflict"}),
    );
    assert!(is_error, "errors must set isError");
    assert_eq!(v["error"]["status"], 409);
    assert_eq!(v["error"]["code"], "VERSION_CONFLICT");
    assert_eq!(v["error"]["details"]["current_version"], 3);

    let (is_error, v) = mcp.tool_json(
        "collab_get_task",
        json!({"owner": "o", "repo": "r", "task_id": "missing"}),
    );
    assert!(is_error);
    assert_eq!(
        (v["error"]["status"].as_i64(), v["error"]["code"].as_str()),
        (Some(404), Some("NOT_FOUND"))
    );

    let (is_error, v) = mcp.tool_json(
        "collab_get_task",
        json!({"owner": "o", "repo": "r", "task_id": "html"}),
    );
    assert!(is_error);
    assert_eq!(v["error"]["status"], 502);
    assert_eq!(v["error"]["code"], "HTTP_ERROR");

    // Even a server that echoes the secret cannot get it through.
    let (is_error, text) = mcp.tool(
        "collab_get_task",
        json!({"owner": "o", "repo": "r", "task_id": "echo"}),
    );
    assert!(is_error);
    assert!(!text.contains(SECRET), "{text}");
    assert!(text.contains("[redacted]"));
    mcp.stop();
}

#[test]
fn t11_unreachable_server_is_a_transport_error_not_a_success() {
    // A port with nothing behind it.
    let dead = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", dead.local_addr().unwrap());
    drop(dead);
    let mut mcp = Mcp::start(&url, None);
    let (is_error, v) = mcp.tool_json("collab_start_session", start_args());
    assert!(is_error);
    assert_eq!(v["error"]["code"], "TRANSPORT_ERROR");
    mcp.stop();
}

#[test]
fn t11_invalid_arguments_are_rejected_before_any_request() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    mcp.tool("collab_start_session", start_args());
    let before = stub.requests().len();

    let cases = [
        (
            "collab_get_task",
            json!({"owner": "../x", "repo": "r", "task_id": "t"}),
        ),
        (
            "collab_get_task",
            json!({"owner": "o", "repo": "r", "task_id": "../../etc"}),
        ),
        ("collab_get_task", json!({"owner": "o", "repo": "r"})),
        ("collab_get_task", json!({"repo": "r", "task_id": "t"})),
        (
            "collab_send_message",
            json!({"owner": "o", "repo": "r", "task_id": "t", "kind": "note"}),
        ),
        (
            "collab_update_task",
            json!({"owner": "o", "repo": "r", "task_id": "t", "title": "no version"}),
        ),
        (
            "collab_update_task",
            json!({"owner": "o", "repo": "r", "task_id": "t", "expected_version": "3"}),
        ),
        (
            "collab_mark_read",
            json!({"owner": "o", "repo": "r", "task_id": "t"}),
        ),
        (
            "collab_accept_handoff",
            json!({"owner": "o", "repo": "r", "handoff_id": "h"}),
        ),
        (
            "collab_create_handoff",
            json!({"owner": "o", "repo": "r", "task_id": "t", "summary": "s"}),
        ),
        ("collab_create_task", json!({"owner": "o", "repo": "r"})),
        ("collab_start_session", json!({"owner": "o", "repo": "r"})),
    ];
    for (tool, args) in cases {
        let (is_error, v) = mcp.tool_json(tool, args.clone());
        assert!(is_error, "{tool} {args}");
        assert_eq!(
            v["error"]["code"], "INVALID_ARGUMENTS",
            "{tool} {args}: {v}"
        );
    }
    let (is_error, _) = mcp.tool("collab_get_task", json!("not an object"));
    assert!(is_error);
    assert_eq!(
        stub.requests().len(),
        before,
        "invalid calls must not reach the API"
    );
    mcp.stop();
}

#[test]
fn t11_session_bound_tools_need_a_session_and_say_so() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    for (tool, args) in [
        (
            "collab_create_task",
            json!({"owner": "o", "repo": "r", "title": "t"}),
        ),
        ("collab_heartbeat", json!({"owner": "o", "repo": "r"})),
        (
            "collab_send_message",
            json!({"owner": "o", "repo": "r", "task_id": "t", "kind": "note", "body": "b"}),
        ),
    ] {
        let (is_error, v) = mcp.tool_json(tool, args);
        assert!(is_error);
        assert_eq!(v["error"]["code"], "NO_ACTIVE_SESSION", "{tool}");
    }
    // Read-only tools work without a session.
    let (is_error, _) = mcp.tool(
        "collab_get_task",
        json!({"owner": "o", "repo": "r", "task_id": "t"}),
    );
    assert!(!is_error);
    assert!(
        stub.requests().iter().all(|r| r.method == "GET"),
        "no write reached the API"
    );
    mcp.stop();
}

#[test]
fn t11_payload_mapping_keeps_nulls_and_idempotency_keys() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    mcp.tool("collab_start_session", start_args());

    mcp.tool(
        "collab_update_task",
        json!({
            "owner": "o", "repo": "r", "task_id": "t1", "expected_version": 4,
            "branch": null, "status": "done", "owner_session_id": null
        }),
    );
    mcp.tool("collab_send_message", json!({"owner": "o", "repo": "r", "task_id": "t1", "kind": "help", "body": "stuck", "client_message_id": "my-key-1"}));
    let (_, generated) = mcp.tool_json(
        "collab_send_message",
        json!({"owner": "o", "repo": "r", "task_id": "t1", "kind": "note", "body": "x"}),
    );
    mcp.tool(
        "collab_list_messages",
        json!({"owner": "o", "repo": "r", "task_id": "t1", "after_seq": 7, "limit": 20}),
    );
    mcp.tool(
        "collab_accept_handoff",
        json!({"owner": "o", "repo": "r", "handoff_id": "h1", "expected_version": 1}),
    );
    mcp.tool(
        "collab_mark_read",
        json!({"owner": "o", "repo": "r", "task_id": "t1", "last_read_seq": 5}),
    );

    let reqs = stub.requests();
    let find = |m: &str, suffix: &str| {
        reqs.iter()
            .find(|r| r.method == m && r.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("{m} {suffix} in {reqs:?}"))
    };
    let patch = find("PATCH", "/collaboration/tasks/t1");
    assert!(
        patch.body["branch"].is_null() && patch.body.as_object().unwrap().contains_key("branch"),
        "explicit null must be sent"
    );
    assert!(patch.body["owner_session_id"].is_null());
    assert_eq!(
        (
            patch.body["expected_version"].as_i64(),
            patch.body["status"].as_str()
        ),
        (Some(4), Some("done"))
    );
    assert!(
        !patch.body.as_object().unwrap().contains_key("title"),
        "omitted fields stay omitted"
    );

    let sends: Vec<_> = reqs
        .iter()
        .filter(|r| r.method == "POST" && r.path.ends_with("/tasks/t1/messages"))
        .collect();
    assert_eq!(sends[0].body["client_message_id"], "my-key-1");
    let auto = sends[1].body["client_message_id"].as_str().unwrap();
    assert!(uuid_like(auto), "{auto}");
    assert_eq!(
        generated["client_message_id"], auto,
        "the key used is reported for retries"
    );

    assert!(reqs
        .iter()
        .any(|r| r.path.ends_with("/tasks/t1/messages?after_seq=7&limit=20")));
    assert!(reqs.iter().any(|r| r.method == "POST"
        && r.path.ends_with("/handoffs/h1/accept")
        && r.body == json!({"expected_version": 1})));
    assert!(reqs.iter().any(|r| r.method == "PUT"
        && r.path.ends_with("/tasks/t1/read")
        && r.body == json!({"last_read_seq": 5})));
    mcp.stop();
}

fn uuid_like(s: &str) -> bool {
    s.len() == 36 && s.matches('-').count() == 4
}

#[test]
fn t11_expired_session_is_forgotten_and_a_new_one_can_be_registered() {
    let calls = Arc::new(Mutex::new(0u32));
    let c = calls.clone();
    let stub = Stub::spawn(Box::new(move |req| {
        if req.method == "POST" && req.path.ends_with("/collaboration/sessions") {
            let n = {
                let mut g = c.lock().unwrap();
                *g += 1;
                *g
            };
            let secret = format!("ifs_{}", format!("{n:02}").repeat(32));
            (
                201,
                json!({"session": {"id": format!("sess-{n}")}, "session_secret": secret})
                    .to_string(),
            )
        } else if req.path.ends_with("/heartbeat") {
            (409, json!({"error": {"code": "SESSION_EXPIRED", "message": "session has ended or expired"}}).to_string())
        } else {
            (200, "{}".to_string())
        }
    }));
    let mut mcp = Mcp::start(&stub.url, None);
    assert!(!mcp.tool("collab_start_session", start_args()).0);
    let (is_error, v) = mcp.tool_json("collab_heartbeat", json!({"owner": "o", "repo": "r"}));
    assert!(is_error);
    assert_eq!(v["error"]["code"], "SESSION_EXPIRED");
    // The dead credentials are dropped, so the next write says "register" instead of retrying them.
    let (_, v) = mcp.tool_json(
        "collab_create_task",
        json!({"owner": "o", "repo": "r", "title": "t"}),
    );
    assert_eq!(v["error"]["code"], "NO_ACTIVE_SESSION");
    // A fresh registration yields a new session.
    let (is_error, v) = mcp.tool_json("collab_start_session", start_args());
    assert!(!is_error);
    assert_eq!(v["id"], "sess-2");
    mcp.stop();
}

/// T11: process restart. Without a credential file the new process must say it
/// has no session and re-register; with one the same session resumes.
#[test]
fn t11_restart_without_a_credential_file_requires_explicit_re_registration() {
    let registrations = Arc::new(Mutex::new(0u32));
    let r = registrations.clone();
    let stub = Stub::spawn(Box::new(move |req| {
        if req.method == "POST" && req.path.ends_with("/collaboration/sessions") {
            let n = {
                let mut g = r.lock().unwrap();
                *g += 1;
                *g
            };
            (201, json!({"session": {"id": format!("sess-{n}")}, "session_secret": format!("ifs_{}", "ab".repeat(32))}).to_string())
        } else {
            (200, "{}".to_string())
        }
    }));
    let mut first = Mcp::start(&stub.url, None);
    first.tool("collab_start_session", start_args());
    first.stop();

    let mut second = Mcp::start(&stub.url, None);
    let (is_error, v) = second.tool_json(
        "collab_send_message",
        json!({"owner": "o", "repo": "r", "task_id": "t", "kind": "note", "body": "b"}),
    );
    assert!(is_error);
    assert_eq!(
        v["error"]["code"], "NO_ACTIVE_SESSION",
        "an old session cannot be silently continued"
    );
    let (is_error, v) = second.tool_json("collab_start_session", start_args());
    assert!(!is_error);
    assert_eq!(v["id"], "sess-2", "re-registration creates a new session");
    // The read side never needed a session.
    assert!(
        !second
            .tool(
                "collab_list_messages",
                json!({"owner": "o", "repo": "r", "task_id": "t"})
            )
            .0
    );
    second.stop();
}

#[test]
fn t11_restart_with_a_credential_file_resumes_the_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sessions.json");
    let stub = Stub::spawn(happy_handler());

    let mut first = Mcp::start(&stub.url, Some(&file));
    first.tool("collab_start_session", start_args());
    first.stop();

    // The host-provided file holds the credentials, readable by the owner only.
    let stored = std::fs::read_to_string(&file).unwrap();
    assert!(stored.contains(SECRET) && stored.contains(SESSION_ID));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let mut second = Mcp::start(&stub.url, Some(&file));
    let (is_error, v) = second.tool_json("collab_start_session", start_args());
    assert!(!is_error, "{v}");
    assert_eq!(
        (v["resumed"].as_bool(), v["id"].as_str()),
        (Some(true), Some(SESSION_ID))
    );
    assert!(!v.to_string().contains(SECRET));
    let registrations = stub
        .requests()
        .iter()
        .filter(|r| r.method == "POST" && r.path.ends_with("/collaboration/sessions"))
        .count();
    assert_eq!(
        registrations, 1,
        "resuming must not register a duplicate session"
    );

    // It can act as the same session straight away.
    let (is_error, _) = second.tool(
        "collab_send_message",
        json!({"owner": "o", "repo": "r", "task_id": "t", "kind": "note", "body": "after restart"}),
    );
    assert!(!is_error);
    let last = stub
        .requests()
        .into_iter()
        .rev()
        .find(|r| r.path.ends_with("/messages"))
        .unwrap();
    assert_eq!(
        last.headers
            .get("x-ironforge-session-secret")
            .map(String::as_str),
        Some(SECRET)
    );

    // Ending the session removes the credentials from the file.
    assert!(
        !second
            .tool("collab_end_session", json!({"owner": "o", "repo": "r"}))
            .0
    );
    let after = std::fs::read_to_string(&file).unwrap();
    assert!(
        !after.contains(SECRET) && !after.contains(SESSION_ID),
        "{after}"
    );
    let stderr = second.stop();
    assert!(!stderr.contains(SECRET));
}

// ── P0 tools (P14) ───────────────────────────────────────────────────

#[test]
fn p14_p0_tools_map_to_the_rest_api_with_session_credentials_and_idempotency_keys() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let (err, _) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err);
    let base = json!({"owner": "o", "repo": "r"});
    let with = |extra: Value| {
        let mut args = base.clone();
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let tid = "22222222-2222-4222-8222-222222222222";
    let qid = "33333333-3333-4333-8333-333333333333";

    let calls: Vec<(&str, Value)> = vec![
        (
            "collab_get_rules",
            with(json!({"ref": "feature/x", "path": "web/src"})),
        ),
        (
            "collab_get_inbox",
            with(json!({"since": "2026-11-04T00:00:00Z", "limit": 5})),
        ),
        (
            "collab_claim_task",
            with(
                json!({"task_id": tid, "expected_task_version": 3, "expected_owner_session_id": null, "reason": "owner gone"}),
            ),
        ),
        ("collab_list_takeovers", with(json!({"task_id": tid}))),
        (
            "collab_ask_question",
            with(
                json!({"task_id": tid, "recipient": {"kind": "session", "id": "self"}, "title": "Which?", "body": "A or B", "options": ["A", "B"]}),
            ),
        ),
        (
            "collab_list_questions",
            with(json!({"task_id": tid, "status": "open"})),
        ),
        ("collab_get_question", with(json!({"question_id": qid}))),
        (
            "collab_answer_question",
            with(
                json!({"question_id": qid, "expected_version": 1, "acknowledged_context_hash": "abc", "option_id": "o1"}),
            ),
        ),
        (
            "collab_cancel_question",
            with(json!({"question_id": qid, "expected_version": 1})),
        ),
        (
            "collab_create_work_package",
            with(
                json!({"task_id": tid, "goal": "g", "evidence_refs": [{"kind": "pipeline", "reference": "7"}]}),
            ),
        ),
        ("collab_list_work_packages", with(json!({"task_id": tid}))),
        ("collab_get_work_package", with(json!({"package_id": qid}))),
        (
            "collab_get_completion_status",
            with(json!({"task_id": tid})),
        ),
    ];
    for (tool, args) in &calls {
        let (err, out) = mcp.tool(tool, args.clone());
        assert!(!err, "{tool}: {out}");
        assert!(!out.contains(SECRET), "{tool} leaked the secret");
    }

    let reqs = stub.requests();
    let find = |method: &str, suffix: &str| -> Req {
        reqs.iter()
            .find(|r| r.method == method && r.path.contains(suffix))
            .unwrap_or_else(|| {
                panic!(
                    "no {method} …{suffix} in {:?}",
                    reqs.iter()
                        .map(|r| format!("{} {}", r.method, r.path))
                        .collect::<Vec<_>>()
                )
            })
            .clone()
    };
    let session = |r: &Req| {
        assert_eq!(
            r.headers.get("x-ironforge-session").map(String::as_str),
            Some(SESSION_ID),
            "{}",
            r.path
        );
        assert_eq!(
            r.headers
                .get("x-ironforge-session-secret")
                .map(String::as_str),
            Some(SECRET),
            "{}",
            r.path
        );
    };

    let rules = find("GET", "/collaboration/rules");
    assert!(
        rules
            .path
            .ends_with("/rules?ref=feature%2Fx&path=web%2Fsrc"),
        "{}",
        rules.path
    );
    let inbox = find("GET", "/collaboration/inbox");
    assert!(
        inbox.path.contains("since=2026-11-04T00%3A00%3A00Z") && inbox.path.contains("limit=5"),
        "{}",
        inbox.path
    );
    session(&inbox); // the inbox is the session's own

    let claim = find("POST", &format!("/tasks/{tid}/takeovers"));
    session(&claim);
    assert_eq!(claim.body["expected_task_version"], 3);
    assert!(
        claim.body["expected_owner_session_id"].is_null(),
        "explicit null is kept"
    );
    assert!(
        uuid_like(claim.body["client_takeover_id"].as_str().unwrap()),
        "idempotency key generated"
    );

    let ask = find("POST", &format!("/tasks/{tid}/questions"));
    session(&ask);
    assert_eq!(
        ask.body["recipient"],
        json!({"kind": "session", "id": SESSION_ID}),
        "\"self\" resolved"
    );
    assert_eq!(ask.body["options"], json!(["A", "B"]));
    assert!(uuid_like(ask.body["client_question_id"].as_str().unwrap()));

    let answer = find("POST", &format!("/questions/{qid}/answer"));
    session(&answer);
    assert_eq!(answer.body["acknowledged_context_hash"], "abc");
    assert!(uuid_like(answer.body["client_answer_id"].as_str().unwrap()));
    session(&find("POST", &format!("/questions/{qid}/cancel")));

    let package = find("POST", &format!("/tasks/{tid}/work-packages"));
    session(&package);
    assert_eq!(
        package.body["evidence_refs"][0],
        json!({"kind": "pipeline", "reference": "7"})
    );
    assert!(uuid_like(
        package.body["client_package_id"].as_str().unwrap()
    ));

    assert!(find("GET", &format!("/tasks/{tid}/questions?status=open"))
        .path
        .contains("status=open"));
    assert!(find("GET", &format!("/work-packages/{qid}"))
        .path
        .ends_with(&format!("/work-packages/{qid}")));
    assert!(find("GET", &format!("/tasks/{tid}/completion-status"))
        .path
        .ends_with("/completion-status"));

    // The secret never appears in any URL or body.
    for r in &reqs {
        assert!(!r.path.contains(SECRET) && !r.body.to_string().contains(SECRET));
    }
    let stderr = mcp.stop();
    assert!(!stderr.contains(SECRET));
}

#[test]
fn p14_p0_tools_reject_bad_arguments_before_any_request() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let (err, _) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err);
    let before = stub.requests().len();
    let tid = "22222222-2222-4222-8222-222222222222";
    for (tool, args) in [
        (
            "collab_claim_task",
            json!({"owner": "o", "repo": "r", "task_id": tid, "reason": "x"}),
        ), // no version
        (
            "collab_claim_task",
            json!({"owner": "o", "repo": "r", "task_id": tid, "expected_task_version": 1}),
        ), // no reason
        (
            "collab_ask_question",
            json!({"owner": "o", "repo": "r", "task_id": tid, "title": "t", "body": "b"}),
        ), // no recipient
        (
            "collab_ask_question",
            json!({"owner": "o", "repo": "r", "task_id": tid, "recipient": "everyone", "title": "t", "body": "b"}),
        ),
        (
            "collab_answer_question",
            json!({"owner": "o", "repo": "r", "question_id": "q", "expected_version": 1}),
        ), // no hash
        (
            "collab_get_question",
            json!({"owner": "o", "repo": "r", "question_id": "../x"}),
        ),
        (
            "collab_get_work_package",
            json!({"owner": "o", "repo": "r", "package_id": "a/b"}),
        ),
    ] {
        let (err, out) = mcp.tool_json(tool, args);
        assert!(err, "{tool} should be rejected: {out}");
    }
    assert_eq!(stub.requests().len(), before, "no request left the process");
    mcp.stop();
}

#[test]
fn p14_coded_conflicts_reach_the_model_with_their_details() {
    let handler: Handler = Box::new(|req| {
        if req.method == "POST" && req.path.ends_with("/collaboration/sessions") {
            (
                201,
                json!({"session": {"id": SESSION_ID, "state": "online"}, "session_secret": SECRET})
                    .to_string(),
            )
        } else {
            (
                409,
                json!({"error": {"code": "OWNER_MAY_BE_ACTIVE", "message": "owner not gone",
                    "details": {"owner_state": "offline"}}})
                .to_string(),
            )
        }
    });
    let stub = Stub::spawn(handler);
    let mut mcp = Mcp::start(&stub.url, None);
    mcp.tool_json("collab_start_session", start_args());
    let (err, out) = mcp.tool_json(
        "collab_claim_task",
        json!({"owner": "o", "repo": "r", "task_id": "22222222-2222-4222-8222-222222222222", "expected_task_version": 1, "reason": "r"}),
    );
    assert!(err);
    assert_eq!(out["error"]["status"], 409);
    assert_eq!(out["error"]["code"], "OWNER_MAY_BE_ACTIVE");
    assert_eq!(out["error"]["details"]["owner_state"], "offline");
    mcp.stop();
}

// ── P1 U01 task dependency tools ─────────────────────────────────────

#[test]
fn u01_dependency_tools_map_to_the_rest_api_and_validate_before_sending() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let (err, _) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err);
    let tid = "22222222-2222-4222-8222-222222222222";
    let dep = "33333333-3333-4333-8333-333333333333";
    let base = |extra: Value| {
        let mut args = json!({"owner": "o", "repo": "r"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };

    for (tool, args) in [
        ("collab_get_dependencies", base(json!({"task_id": tid}))),
        (
            "collab_add_dependency",
            base(json!({"task_id": tid, "depends_on_task_id": dep, "expected_graph_version": 0})),
        ),
        (
            "collab_remove_dependency",
            base(
                json!({"task_id": tid, "depends_on_task_id": dep, "expected_graph_version": 1, "client_request_id": "mine-1"}),
            ),
        ),
    ] {
        let (err, out) = mcp.tool(tool, args);
        assert!(!err, "{tool}: {out}");
        assert!(!out.contains(SECRET));
    }
    let reqs = stub.requests();
    let find = |method: &str, suffix: &str| -> Req {
        reqs.iter()
            .find(|r| r.method == method && r.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("no {method} …{suffix}"))
            .clone()
    };
    let session = |r: &Req| {
        assert_eq!(
            r.headers.get("x-ironforge-session").map(String::as_str),
            Some(SESSION_ID)
        );
        assert_eq!(
            r.headers
                .get("x-ironforge-session-secret")
                .map(String::as_str),
            Some(SECRET)
        );
    };
    let list = find("GET", &format!("/collaboration/tasks/{tid}/dependencies"));
    assert!(list.body.is_null() || list.body == json!({}));
    let add = find("POST", &format!("/collaboration/tasks/{tid}/dependencies"));
    session(&add);
    assert_eq!(add.body["depends_on_task_id"], dep);
    assert_eq!(add.body["expected_graph_version"], 0);
    assert!(
        uuid_like(add.body["client_request_id"].as_str().unwrap()),
        "idempotency key generated"
    );
    let remove = find(
        "DELETE",
        &format!("/collaboration/tasks/{tid}/dependencies/{dep}"),
    );
    session(&remove);
    assert_eq!(
        remove.body,
        json!({"client_request_id": "mine-1", "expected_graph_version": 1})
    );

    // Missing version / bad ids never leave the process.
    let before = stub.requests().len();
    for (tool, args) in [
        (
            "collab_add_dependency",
            base(json!({"task_id": tid, "depends_on_task_id": dep})),
        ),
        (
            "collab_add_dependency",
            base(json!({"task_id": tid, "expected_graph_version": 0})),
        ),
        (
            "collab_add_dependency",
            base(
                json!({"task_id": tid, "depends_on_task_id": "../x", "expected_graph_version": 0}),
            ),
        ),
        (
            "collab_remove_dependency",
            base(json!({"task_id": tid, "depends_on_task_id": dep})),
        ),
        (
            "collab_remove_dependency",
            base(json!({"task_id": "a/b", "depends_on_task_id": dep, "expected_graph_version": 1})),
        ),
        ("collab_get_dependencies", base(json!({"task_id": "a/b"}))),
    ] {
        let (err, out) = mcp.tool_json(tool, args);
        assert!(err, "{tool} should be rejected: {out}");
    }
    assert_eq!(stub.requests().len(), before);
    let stderr = mcp.stop();
    assert!(!stderr.contains(SECRET));
}

#[test]
fn u01_dependency_conflict_codes_and_details_reach_the_model() {
    let handler: Handler = Box::new(|req| {
        if req.method == "POST" && req.path.ends_with("/collaboration/sessions") {
            (
                201,
                json!({"session": {"id": SESSION_ID, "state": "online"}, "session_secret": SECRET})
                    .to_string(),
            )
        } else {
            (
                409,
                json!({"error": {"code": "DEPENDENCY_CYCLE", "message": "loop",
                    "details": {"cycle_path": ["a", "b", "a"]}}})
                .to_string(),
            )
        }
    });
    let stub = Stub::spawn(handler);
    let mut mcp = Mcp::start(&stub.url, None);
    mcp.tool_json("collab_start_session", start_args());
    let (err, out) = mcp.tool_json(
        "collab_add_dependency",
        json!({"owner": "o", "repo": "r", "task_id": "22222222-2222-4222-8222-222222222222",
               "depends_on_task_id": "33333333-3333-4333-8333-333333333333", "expected_graph_version": 3}),
    );
    assert!(err);
    assert_eq!(out["error"]["status"], 409);
    assert_eq!(out["error"]["code"], "DEPENDENCY_CYCLE");
    assert_eq!(
        out["error"]["details"]["cycle_path"],
        json!(["a", "b", "a"])
    );
    mcp.stop();
}

// ── decision tools (U02) ─────────────────────────────────────────────

#[test]
fn u02_decision_tools_map_to_the_rest_api_and_reject_bad_arguments_locally() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let (err, _) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err);
    let tid = "22222222-2222-4222-8222-222222222222";
    let did = "44444444-4444-4444-8444-444444444444";
    let repl = "55555555-5555-4555-8555-555555555555";
    let args = |extra: Value| {
        let mut args = json!({"owner": "o", "repo": "r"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };

    for (tool, a) in [
        (
            "collab_create_decision",
            args(
                json!({"task_id": tid, "title": "Use PG", "rationale": "writers", "question_id": did, "context": {"task_version": 2}}),
            ),
        ),
        (
            "collab_list_decisions",
            args(json!({"task_id": tid, "limit": 5})),
        ),
        ("collab_get_decision", args(json!({"decision_id": did}))),
        (
            "collab_change_decision",
            args(
                json!({"decision_id": did, "kind": "superseded", "replacement_decision_id": repl, "reason": "newer"}),
            ),
        ),
    ] {
        let (err, out) = mcp.tool(tool, a);
        assert!(!err, "{tool}: {out}");
        assert!(!out.contains(SECRET), "{tool} leaked the secret");
    }
    let reqs = stub.requests();
    let find = |method: &str, suffix: &str| -> Req {
        reqs.iter()
            .find(|r| r.method == method && r.path.contains(suffix))
            .unwrap_or_else(|| panic!("no {method} …{suffix}"))
            .clone()
    };
    let session = |r: &Req| {
        assert_eq!(
            r.headers.get("x-ironforge-session").map(String::as_str),
            Some(SESSION_ID)
        );
        assert_eq!(
            r.headers
                .get("x-ironforge-session-secret")
                .map(String::as_str),
            Some(SECRET)
        );
    };
    let create = find("POST", &format!("/tasks/{tid}/decisions"));
    session(&create);
    assert_eq!(create.body["question_id"], did);
    assert_eq!(create.body["context"]["task_version"], 2);
    assert!(
        uuid_like(create.body["client_decision_id"].as_str().unwrap()),
        "idempotency key generated"
    );
    assert!(find("GET", &format!("/tasks/{tid}/decisions?limit=5"))
        .path
        .contains("limit=5"));
    assert!(find("GET", &format!("/decisions/{did}"))
        .path
        .ends_with(&format!("/decisions/{did}")));
    let changed = find("POST", &format!("/decisions/{did}/changes"));
    session(&changed);
    assert_eq!(changed.body["kind"], "superseded");
    assert_eq!(changed.body["replacement_decision_id"], repl);
    assert!(uuid_like(
        changed.body["client_change_id"].as_str().unwrap()
    ));
    for r in &reqs {
        assert!(!r.path.contains(SECRET) && !r.body.to_string().contains(SECRET));
    }

    let before = stub.requests().len();
    for (tool, a) in [
        (
            "collab_create_decision",
            args(json!({"task_id": tid, "title": "t"})),
        ), // no rationale
        (
            "collab_create_decision",
            args(json!({"task_id": "../x", "title": "t", "rationale": "r"})),
        ),
        (
            "collab_change_decision",
            args(json!({"decision_id": did, "kind": "revoked"})),
        ), // no reason
        (
            "collab_change_decision",
            args(json!({"decision_id": did, "reason": "r"})),
        ), // no kind
        ("collab_get_decision", args(json!({"decision_id": "a/b"}))),
    ] {
        let (err, out) = mcp.tool_json(tool, a);
        assert!(err, "{tool} should be rejected: {out}");
    }
    assert_eq!(stub.requests().len(), before, "no request left the process");
    mcp.stop();
}

// ── coordination group tools (P2 X02) ────────────────────────────────

#[test]
fn x02_group_tools_map_to_the_rest_api() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let listed = mcp.rpc("tools/list", json!({}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in [
        "collab_list_groups",
        "collab_create_group",
        "collab_get_group",
        "collab_add_group_link",
        "collab_list_group_links",
        "collab_remove_group_link",
    ] {
        assert!(names.contains(&expected), "missing {expected}");
    }
    let create_def = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "collab_create_group")
        .unwrap();
    assert!(
        create_def["description"]
            .as_str()
            .unwrap()
            .contains("readable by everyone who can read this repository's collaboration data"),
        "the visibility warning is part of the tool contract"
    );

    let (err, _) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err);
    let gid = "44444444-4444-4444-8444-444444444444";
    let lid = "55555555-5555-4555-8555-555555555555";
    let base = json!({"owner": "o", "repo": "r"});
    let with = |extra: Value| {
        let mut args = base.clone();
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    for (tool, args) in [
        (
            "collab_create_group",
            with(json!({"title": "release train", "description": "d"})),
        ),
        (
            "collab_get_group",
            with(json!({"group_id": gid, "limit": 10})),
        ),
        (
            "collab_add_group_link",
            with(
                json!({"group_id": gid, "target_repo_id": 9, "target_task_id": lid, "expected_group_version": 1}),
            ),
        ),
        (
            "collab_list_group_links",
            with(json!({"group_id": gid, "limit": 5, "cursor": "c.d"})),
        ),
        (
            "collab_remove_group_link",
            with(json!({"group_id": gid, "link_id": lid, "expected_group_version": 2})),
        ),
    ] {
        let (err, out) = mcp.tool(tool, args);
        assert!(!err, "{tool}: {out}");
        assert!(!out.contains(SECRET));
    }
    let reqs = stub.requests();
    let find = |method: &str, suffix: &str| -> Req {
        reqs.iter()
            .find(|r| r.method == method && r.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("no {method} …{suffix}"))
            .clone()
    };
    let session = |r: &Req| {
        assert_eq!(
            r.headers.get("x-ironforge-session").map(String::as_str),
            Some(SESSION_ID)
        );
        assert_eq!(
            r.headers
                .get("x-ironforge-session-secret")
                .map(String::as_str),
            Some(SECRET)
        );
    };

    let create = find("POST", "/collaboration/groups");
    session(&create);
    assert_eq!(create.body["title"], "release train");
    assert!(
        uuid_like(create.body["client_request_id"].as_str().unwrap()),
        "idempotency key generated"
    );
    let add = find("POST", &format!("/groups/{gid}/links"));
    session(&add);
    assert_eq!(add.body["target_repo_id"], 9);
    assert_eq!(add.body["target_task_id"], lid);
    assert_eq!(add.body["expected_group_version"], 1);
    assert!(uuid_like(add.body["client_request_id"].as_str().unwrap()));
    let remove = find("DELETE", &format!("/groups/{gid}/links/{lid}"));
    session(&remove);
    assert_eq!(remove.body["expected_group_version"], 2);
    assert!(uuid_like(
        remove.body["client_request_id"].as_str().unwrap()
    ));
    assert!(find("GET", &format!("/groups/{gid}?limit=10"))
        .path
        .ends_with("?limit=10"));
    assert!(
        find("GET", &format!("/groups/{gid}/links?limit=5&cursor=c.d"))
            .path
            .contains("cursor=c.d")
    );

    // Bad arguments never leave the process.
    let before = stub.requests().len();
    for (tool, args) in [
        ("collab_create_group", with(json!({}))),
        (
            "collab_add_group_link",
            with(json!({"group_id": gid, "expected_group_version": 1})),
        ),
        (
            "collab_add_group_link",
            with(json!({"group_id": gid, "target_repo_id": 9})),
        ),
        (
            "collab_remove_group_link",
            with(json!({"group_id": gid, "link_id": lid})),
        ),
        ("collab_get_group", with(json!({"group_id": "../x"}))),
    ] {
        let (err, out) = mcp.tool_json(tool, args);
        assert!(err, "{tool} should be rejected: {out}");
    }
    assert_eq!(stub.requests().len(), before);
    mcp.stop();
}

#[test]
fn group_list_proxies_one_page_without_session_headers() {
    let page = json!({
        "items": [{"id": "group-id", "anchor_repo_id": 9, "title": "a group", "created_at": "2026-12-29T08:00:00Z", "origin": "user_content"}],
        "as_of": "2026-12-29T08:00:02Z", "next_cursor": null
    });
    let response = page.to_string();
    let stub = Stub::spawn(Box::new(move |_| (200, response.clone())));
    let mut mcp = Mcp::start(&stub.url, None);
    let (err, result) = mcp.tool_json(
        "collab_list_groups",
        json!({"owner": "o", "repo": "r", "limit": 4, "cursor": "c.d"}),
    );
    assert!(!err, "{result}");
    assert_eq!(result, page);
    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        "/api/v1/repos/o/r/collaboration/groups?limit=4&cursor=c.d"
    );
    assert!(!requests[0].headers.contains_key("x-ironforge-session"));
    assert!(!requests[0]
        .headers
        .contains_key("x-ironforge-session-secret"));
    mcp.stop();
}

// ── operability tools (O06 templates) ────────────────────────────────

#[test]
fn o06_template_tools_map_to_the_rest_api() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let (err, _) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err);
    let base = json!({"owner": "o", "repo": "r"});
    let with = |extra: Value| {
        let mut args = base.clone();
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let tpl = "44444444-4444-4444-8444-444444444444";
    let calls: Vec<(&str, Value)> = vec![
        (
            "collab_create_template",
            with(
                json!({"name": "Bugfix", "title_pattern": "Fix {area}", "goal": "g", "checklist": [{"text": "tests"}]}),
            ),
        ),
        (
            "collab_create_template",
            with(
                json!({"template_id": tpl, "expected_version": 1, "title_pattern": "Fix {area}", "goal": "g2"}),
            ),
        ),
        ("collab_list_templates", with(json!({"limit": 5}))),
        (
            "collab_get_template",
            with(json!({"template_id": tpl, "version": 1})),
        ),
        (
            "collab_task_from_template",
            with(
                json!({"template_id": tpl, "params": {"area": "auth"}, "owner_session_id": "self", "rules_ref": "main"}),
            ),
        ),
    ];
    for (tool, args) in &calls {
        let (err, out) = mcp.tool(tool, args.clone());
        assert!(!err, "{tool}: {out}");
        assert!(!out.contains(SECRET), "{tool} leaked the secret");
    }
    let reqs = stub.requests();
    let find = |method: &str, suffix: &str| -> Req {
        reqs.iter()
            .rev()
            .find(|r| r.method == method && r.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("no {method} …{suffix}"))
            .clone()
    };
    let create = find("POST", "/collaboration/templates");
    assert_eq!(create.body["name"], "Bugfix");
    assert!(
        uuid_like(create.body["client_template_id"].as_str().unwrap()),
        "idempotency key generated"
    );
    let version = find("POST", &format!("/templates/{tpl}/versions"));
    assert_eq!(version.body["expected_version"], 1);
    assert!(uuid_like(
        version.body["client_version_id"].as_str().unwrap()
    ));
    assert!(find("GET", "/collaboration/templates?limit=5")
        .path
        .contains("limit=5"));
    assert!(find("GET", &format!("/templates/{tpl}?version=1"))
        .path
        .contains("version=1"));
    let task = find("POST", "/collaboration/tasks/from-template");
    assert_eq!(
        task.headers.get("x-ironforge-session").map(String::as_str),
        Some(SESSION_ID)
    );
    assert_eq!(
        task.body["owner_session_id"], SESSION_ID,
        "\"self\" resolved"
    );
    assert_eq!(task.body["params"], json!({"area": "auth"}));
    assert_eq!(task.body["rules_ref"], "main");
    assert!(uuid_like(task.body["client_task_id"].as_str().unwrap()));

    // Bad arguments never leave the process.
    let before = stub.requests().len();
    for (tool, args) in [
        (
            "collab_create_template",
            with(json!({"title_pattern": "x", "goal": "g"})),
        ), // no name
        (
            "collab_create_template",
            with(json!({"template_id": tpl, "title_pattern": "x", "goal": "g"})),
        ), // no expected_version
        ("collab_get_template", with(json!({"template_id": "../x"}))),
        (
            "collab_task_from_template",
            with(json!({"template_id": "a/b"})),
        ),
    ] {
        let (err, out) = mcp.tool_json(tool, args);
        assert!(err, "{tool} should be rejected: {out}");
    }
    assert_eq!(stub.requests().len(), before);
    let stderr = mcp.stop();
    assert!(!stderr.contains(SECRET));
}

// ── operability tools (O07 declarations) ─────────────────────────────

#[test]
fn o07_declaration_tools_map_to_the_rest_api() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    // No session yet: the self-bound tools say so without a request.
    let (err, out) = mcp.tool_json(
        "collab_declare_capabilities",
        json!({"owner": "o", "repo": "r", "tools": ["git"]}),
    );
    assert!(err, "{out}");
    assert_eq!(out["error"]["code"], "NO_ACTIVE_SESSION");
    let (err, out) = mcp.tool_json(
        "collab_get_declaration",
        json!({"owner": "o", "repo": "r", "session_id": "self"}),
    );
    assert!(err, "{out}");
    assert!(stub.requests().is_empty());

    let (err, _) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err);
    let base = json!({"owner": "o", "repo": "r"});
    let with = |extra: Value| {
        let mut args = base.clone();
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    for (tool, args) in [
        (
            "collab_declare_capabilities",
            with(json!({"tools": ["cargo"], "can_run_tests": "yes", "network": "offline"})),
        ),
        (
            "collab_declare_capabilities",
            with(json!({"expected_version": 3, "notes": "n"})),
        ),
        (
            "collab_get_declaration",
            with(json!({"session_id": "self", "stale_after_seconds": 600})),
        ),
        ("collab_get_declaration", with(json!({"limit": 5}))),
    ] {
        let (err, out) = mcp.tool(tool, args);
        assert!(!err, "{tool}: {out}");
        assert!(!out.contains(SECRET));
    }
    let reqs = stub.requests();
    let puts: Vec<&Req> = reqs.iter().filter(|r| r.method == "PUT").collect();
    assert_eq!(puts.len(), 2);
    assert!(
        puts[0]
            .path
            .ends_with(&format!("/sessions/{SESSION_ID}/declaration")),
        "{}",
        puts[0].path
    );
    assert_eq!(
        puts[0].body["expected_version"], 0,
        "first declaration defaults to version 0"
    );
    assert_eq!(puts[0].body["can_run_tests"], "yes");
    assert_eq!(
        puts[0]
            .headers
            .get("x-ironforge-session")
            .map(String::as_str),
        Some(SESSION_ID)
    );
    assert_eq!(puts[1].body["expected_version"], 3);
    assert!(reqs.iter().any(|r| r.method == "GET"
        && r.path.contains(&format!(
            "/sessions/{SESSION_ID}/declaration?stale_after_seconds=600"
        ))));
    assert!(reqs
        .iter()
        .any(|r| r.method == "GET" && r.path.contains("/collaboration/declarations?limit=5")));
    let stderr = mcp.stop();
    assert!(!stderr.contains(SECRET));
}

// ── operability tools (O08 budgets) ──────────────────────────────────

#[test]
fn o08_budget_tools_map_to_the_rest_api() {
    let stub = Stub::spawn(happy_handler());
    let mut mcp = Mcp::start(&stub.url, None);
    let (err, _) = mcp.tool_json("collab_start_session", start_args());
    assert!(!err);
    let base = json!({"owner": "o", "repo": "r"});
    let with = |extra: Value| {
        let mut args = base.clone();
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let tid = "22222222-2222-4222-8222-222222222222";
    for (tool, args) in [
        (
            "collab_set_budget",
            with(
                json!({"task_id": tid, "unit": "USD", "source": "invoice", "amount": "10", "alert_at": 5, "sampling_period": "task_total"}),
            ),
        ),
        (
            "collab_report_usage",
            with(
                json!({"task_id": tid, "unit": "USD", "source": "invoice", "amount": 0.5, "period_start": "2026-11-04T00:00:00Z", "period_end": "2026-11-04T01:00:00Z"}),
            ),
        ),
        ("collab_get_budget", with(json!({"task_id": tid}))),
        (
            "collab_get_budget",
            with(json!({"task_id": tid, "list_usage": true, "unit": "USD", "limit": 5})),
        ),
    ] {
        let (err, out) = mcp.tool(tool, args);
        assert!(!err, "{tool}: {out}");
        assert!(!out.contains(SECRET));
    }
    let reqs = stub.requests();
    let set = reqs
        .iter()
        .find(|r| r.method == "PUT" && r.path.ends_with(&format!("/tasks/{tid}/budgets")))
        .unwrap();
    assert_eq!(set.body["expected_version"], 0);
    assert_eq!(set.body["unit"], "USD");
    assert_eq!(set.body["alert_at"], 5);
    assert_eq!(
        set.headers.get("x-ironforge-session").map(String::as_str),
        Some(SESSION_ID)
    );
    let usage = reqs
        .iter()
        .find(|r| r.method == "POST" && r.path.ends_with(&format!("/tasks/{tid}/usage")))
        .unwrap();
    assert_eq!(usage.body["amount"], 0.5);
    assert!(uuid_like(usage.body["client_usage_id"].as_str().unwrap()));
    assert!(reqs
        .iter()
        .any(|r| r.method == "GET" && r.path.ends_with(&format!("/tasks/{tid}/budget"))));
    assert!(reqs.iter().any(|r| r.method == "GET"
        && r.path
            .contains(&format!("/tasks/{tid}/usage?unit=USD&limit=5"))));

    // unit, source, amount and the periods are required: nothing is guessed.
    let before = stub.requests().len();
    for (tool, args) in [
        (
            "collab_set_budget",
            with(json!({"task_id": tid, "source": "s", "amount": "1", "sampling_period": "p"})),
        ),
        (
            "collab_set_budget",
            with(json!({"task_id": tid, "unit": "u", "amount": "1", "sampling_period": "p"})),
        ),
        (
            "collab_set_budget",
            with(json!({"task_id": tid, "unit": "u", "source": "s", "sampling_period": "p"})),
        ),
        (
            "collab_set_budget",
            with(
                json!({"task_id": tid, "unit": "u", "source": "s", "amount": true, "sampling_period": "p"}),
            ),
        ),
        (
            "collab_report_usage",
            with(
                json!({"task_id": tid, "unit": "u", "source": "s", "amount": "1", "period_start": "2026-11-04T00:00:00Z"}),
            ),
        ),
        (
            "collab_report_usage",
            with(
                json!({"task_id": tid, "source": "s", "amount": "1", "period_start": "a", "period_end": "b"}),
            ),
        ),
        ("collab_get_budget", with(json!({"task_id": "../x"}))),
    ] {
        let (err, out) = mcp.tool_json(tool, args);
        assert!(err, "{tool} should be rejected: {out}");
    }
    assert_eq!(stub.requests().len(), before, "no request left the process");
    let stderr = mcp.stop();
    assert!(!stderr.contains(SECRET));
}

#[test]
fn notice_and_receipt_tools_use_the_acting_session() {
    let stub = Stub::spawn(Box::new(|req| {
        if req.path.ends_with("/collaboration/sessions") {
            (
                201,
                json!({"session": {"id": SESSION_ID}, "session_secret": SECRET}).to_string(),
            )
        } else if req.path.ends_with("/delivery") {
            (
                403,
                json!({"error": {"code": "FORBIDDEN", "message": "only the author"}}).to_string(),
            )
        } else if req.path.ends_with("/read-receipt") {
            (
                201,
                json!({"newly_confirmed": true, "read_at": "2026-11-04T00:00:00Z"}).to_string(),
            )
        } else {
            (
                200,
                json!({"items": [], "next_cursor": "next", "newly_acked": false}).to_string(),
            )
        }
    }));
    let mut mcp = Mcp::start(&stub.url, None);
    let tid = "22222222-2222-4222-8222-222222222222";
    let mid = "33333333-3333-4333-8333-333333333333";
    let nid = "44444444-4444-4444-8444-444444444444";
    let cases = [
        (
            "collab_list_notices",
            json!({"owner":"o", "repo":"r", "state":"all", "limit":5, "cursor":"a+b"}),
        ),
        (
            "collab_ack_notice",
            json!({"owner":"o", "repo":"r", "notice_id":nid}),
        ),
        (
            "collab_confirm_receipt",
            json!({"owner":"o", "repo":"r", "task_id":tid, "message_id":mid}),
        ),
        (
            "collab_get_delivery",
            json!({"owner":"o", "repo":"r", "task_id":tid, "message_id":mid}),
        ),
    ];
    for (tool, args) in &cases {
        let (err, out) = mcp.tool_json(tool, args.clone());
        assert!(err, "{tool}: {out}");
        assert_eq!(out["error"]["code"], "NO_ACTIVE_SESSION");
    }
    assert!(stub.requests().is_empty());
    assert!(!mcp.tool_json("collab_start_session", start_args()).0);
    for (tool, args) in &cases {
        let (err, out) = mcp.tool_json(tool, args.clone());
        assert_eq!(err, *tool == "collab_get_delivery", "{tool}: {out}");
        if err {
            assert_eq!(out["error"]["code"], "FORBIDDEN");
        }
        assert!(!out.to_string().contains(SECRET));
    }
    let reqs = stub.requests();
    assert_eq!(reqs.len(), 5);
    assert!(
        reqs[1]
            .path
            .ends_with("/notices?limit=5&cursor=a%2Bb&state=all"),
        "{}",
        reqs[1].path
    );
    assert_eq!(
        reqs[2].path,
        format!("/api/v1/repos/o/r/collaboration/notices/{nid}/ack")
    );
    assert_eq!(
        reqs[3].path,
        format!("/api/v1/repos/o/r/collaboration/tasks/{tid}/messages/{mid}/read-receipt")
    );
    assert_eq!(
        reqs[4].path,
        format!("/api/v1/repos/o/r/collaboration/tasks/{tid}/messages/{mid}/delivery")
    );
    for req in &reqs[1..] {
        assert_eq!(
            req.headers.get("x-ironforge-session").map(String::as_str),
            Some(SESSION_ID)
        );
        assert_eq!(
            req.headers
                .get("x-ironforge-session-secret")
                .map(String::as_str),
            Some(SECRET)
        );
        assert!(req.body.is_null());
    }
    let before = reqs.len();
    let (err, _) = mcp.tool_json(
        "collab_confirm_receipt",
        json!({"owner":"o", "repo":"r", "task_id":tid, "message_id":"../bad"}),
    );
    assert!(err);
    assert_eq!(stub.requests().len(), before);
    assert!(!mcp.stop().contains(SECRET));
}
