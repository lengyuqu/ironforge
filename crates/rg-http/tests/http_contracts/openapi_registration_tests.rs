//! Guard: every REST handler carrying `#[utoipa::path]` must be registered in
//! `openapi.rs::paths(...)`.
//!
//! `#[utoipa::path]` alone does nothing — the handler still has to be listed in
//! the `#[openapi(paths(...))]` attribute or it is silently absent from
//! `/api-docs/openapi.json`. That is exactly how the two team-repository routes
//! shipped undocumented. This test scans the API sources for annotated handlers
//! and asserts each one is referenced by `openapi.rs`, so the omission fails here
//! instead of being discovered in the docs.

use std::collections::BTreeSet;
use std::path::Path;

/// Collect the handler function names that carry a `#[utoipa::path]` attribute.
fn annotated_handlers(source: &str) -> BTreeSet<String> {
    let mut handlers = BTreeSet::new();
    let lines: Vec<&str> = source.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        if !line.trim_start().starts_with("#[utoipa::path") {
            continue;
        }
        // The attribute spans multiple lines; find the `pub async fn <name>`
        // that follows it.
        for candidate in lines.iter().skip(index) {
            let trimmed = candidate.trim_start();
            if let Some(rest) = trimmed.strip_prefix("pub async fn ") {
                if let Some(name) = rest.split(['(', '<']).next() {
                    handlers.insert(name.trim().to_string());
                }
                break;
            }
            // Stop if we hit the next attribute (a new item started).
            if trimmed.starts_with("#[") && trimmed != line.trim_start() {
                break;
            }
        }
    }
    handlers
}

/// Every `crate::api::<module>::<handler>` referenced in openapi.rs.
fn registered_handlers(source: &str) -> BTreeSet<String> {
    let mut registered = BTreeSet::new();
    for line in source.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("crate::api::") else {
            continue;
        };
        let Some((_module, handler)) = rest.split_once("::") else {
            continue;
        };
        let handler = handler.trim_end_matches(',').trim();
        if !handler.is_empty() && handler.chars().all(|c| c.is_alphanumeric() || c == '_') {
            registered.insert(handler.to_string());
        }
    }
    registered
}

#[test]
fn every_annotated_handler_is_registered_in_openapi() {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let api_dir = Path::new(manifest).join("src/api");
    let openapi_src = std::fs::read_to_string(Path::new(manifest).join("src/openapi.rs"))
        .expect("read openapi.rs");
    let registered = registered_handlers(&openapi_src);

    let mut missing = Vec::new();
    let mut seen = 0usize;
    for entry in std::fs::read_dir(&api_dir).expect("read src/api") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("read api source");
        for handler in annotated_handlers(&source) {
            seen += 1;
            if !registered.contains(&handler) {
                missing.push(format!(
                    "{}::{}",
                    path.file_name().unwrap().to_string_lossy(),
                    handler
                ));
            }
        }
    }

    // The scan must find exactly as many handlers as there are annotations,
    // otherwise it could silently skip one and let an omission through.
    let mut annotations = 0usize;
    for entry in std::fs::read_dir(&api_dir).expect("read src/api (2nd pass)") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("read api source");
        annotations += source.matches("#[utoipa::path").count();
    }
    assert_eq!(
        seen, annotations,
        "the scanner found {seen} handlers for {annotations} annotations; \
         a mismatch means it is skipping handlers and would hide omissions"
    );
    assert!(seen > 100, "scan found only {seen} annotated handlers");
    assert!(
        missing.is_empty(),
        "these handlers have #[utoipa::path] but are missing from openapi.rs::paths(...), \
         so they do not appear in /api-docs/openapi.json: {missing:?}"
    );
}

/// The two team-repository routes must be present in the generated spec.
#[test]
fn team_repository_routes_are_in_the_spec() {
    let spec = rg_http::openapi::openapi_spec();
    assert!(
        spec.contains("/orgs/{name}/teams/{team_id}/repositories"),
        "the team-repository route must be documented in the OpenAPI spec"
    );
}

/// Strip `//` line comments so a handler that is only mentioned in a
/// commented-out route does not count as "mounted".
///
/// A bare `find("//")` is not enough: `//` also appears inside URLs
/// (`https://…`). A `//` preceded by `:` is a scheme separator, not a comment,
/// so it is skipped. Missing that would truncate the line and could drop a
/// genuinely mounted handler, turning the check into a false positive.
fn strip_line_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| {
            let bytes = line.as_bytes();
            let mut index = 0;
            while index + 1 < bytes.len() {
                if bytes[index] == b'/' && bytes[index + 1] == b'/' {
                    // `://` is a URL scheme separator, not a comment start.
                    if index > 0 && bytes[index - 1] == b':' {
                        index += 2;
                        continue;
                    }
                    return line[..index].to_string();
                }
                index += 1;
            }
            line.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Extract the `crate::api::<module>::<handler>` references inside the
/// `#[openapi(paths(...))]` block only.
///
/// `schemas(...)` also lists `crate::api::…` paths; those are types, not routes,
/// and must not be treated as mounted handlers.
fn path_handlers(openapi_source: &str) -> BTreeSet<String> {
    let Some(paths_start) = openapi_source.find("paths(") else {
        return BTreeSet::new();
    };
    // The `paths(...)` list ends where `schemas(` begins.
    let rest = &openapi_source[paths_start..];
    let block = match rest.find("schemas(") {
        Some(end) => &rest[..end],
        None => rest,
    };

    let mut handlers = BTreeSet::new();
    for line in block.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("crate::api::") else {
            continue;
        };
        let Some((_module, handler)) = rest.split_once("::") else {
            continue;
        };
        let handler = handler.trim_end_matches(',').trim();
        if !handler.is_empty() && handler.chars().all(|c| c.is_alphanumeric() || c == '_') {
            handlers.insert(handler.to_string());
        }
    }
    handlers
}

/// The inverse of the check above: a handler registered in `paths(...)` must
/// actually be mounted in the router.
///
/// This is the bug class the previous round introduced: `ai_index_repository`
/// was added to the spec while its route was commented out, so the docs
/// advertised an endpoint that does not exist. A naive "is the name present in
/// lib.rs" search misses that, because the name appears inside the comment —
/// hence [`strip_line_comments`].
#[test]
fn every_registered_handler_is_mounted_in_the_router() {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let openapi_src = std::fs::read_to_string(Path::new(manifest).join("src/openapi.rs"))
        .expect("read openapi.rs");
    let router_src =
        std::fs::read_to_string(Path::new(manifest).join("src/lib.rs")).expect("read lib.rs");
    let router_src = strip_line_comments(&router_src);

    let handlers = path_handlers(&openapi_src);
    assert!(
        handlers.len() > 100,
        "only {} handlers parsed from openapi.rs::paths(...)",
        handlers.len()
    );

    let missing: Vec<&String> = handlers
        .iter()
        .filter(|handler| !router_src.contains(handler.as_str()))
        .collect();

    assert!(
        missing.is_empty(),
        "these handlers are documented in openapi.rs::paths(...) but have no mounted route \
         (the docs advertise endpoints that do not exist): {missing:?}"
    );
}

#[test]
fn client_request_schemas_expose_fields_and_required_properties() {
    let spec: serde_json::Value = serde_json::from_str(&rg_http::openapi::openapi_spec()).unwrap();
    for (path, method, schema, fields, required) in [
        (
            "/repos/{owner}/{name}",
            "patch",
            "UpdateRepoSettingsRequest",
            &[
                "expected_version",
                "description",
                "is_private",
                "default_branch",
            ][..],
            &["expected_version"][..],
        ),
        (
            "/repos/{owner}/{name}/wiki",
            "post",
            "CreateWikiPageRequest",
            &["title", "content", "message"][..],
            &["title", "content"][..],
        ),
        (
            "/repos/{owner}/{name}/wiki/{title}",
            "patch",
            "UpdateWikiPageRequest",
            &["content", "message", "expected_version"][..],
            &["content", "expected_version"][..],
        ),
        (
            "/repos/{owner}/{name}/pulls/{number}",
            "patch",
            "UpdatePrRequest",
            &["title", "body", "state", "draft", "milestone_id"][..],
            &[][..],
        ),
        (
            "/repos/{owner}/{name}/pipelines",
            "post",
            "TriggerPipelineRequest",
            &["ref_name"][..],
            &[][..],
        ),
    ] {
        let request =
            &spec["paths"][path][method]["requestBody"]["content"]["application/json"]["schema"];
        assert_eq!(request["$ref"], format!("#/components/schemas/{schema}"));
        let definition = &spec["components"]["schemas"][schema];
        for field in fields {
            assert!(
                definition["properties"].get(*field).is_some(),
                "{schema} missing {field}"
            );
        }
        let actual = definition["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for field in required {
            assert!(
                actual.contains(&serde_json::json!(field)),
                "{schema} must require {field}"
            );
        }
    }
}

#[test]
fn client_responses_expose_typed_success_and_error_contracts() {
    let spec: serde_json::Value = serde_json::from_str(&rg_http::openapi::openapi_spec()).unwrap();
    for (path, method, status, schema, fields) in [
        (
            "/repos/{owner}/{name}/wiki/{title}",
            "get",
            "200",
            "WikiPageResponse",
            &["id", "title", "content", "version"][..],
        ),
        (
            "/repos/{owner}/{name}/wiki/{title}",
            "patch",
            "409",
            "ErrorResponse",
            &["error"][..],
        ),
        (
            "/repos/{owner}/{name}/pulls/{number}",
            "patch",
            "200",
            "UpdatedPrResponse",
            &["id", "repo_id", "number", "title", "state", "is_draft"][..],
        ),
        (
            "/repos/{owner}/{name}/pipelines",
            "post",
            "201",
            "TriggerPipelineResponse",
            &["id", "status", "commit_sha", "ref_name"][..],
        ),
        (
            "/repos/{owner}/{name}",
            "patch",
            "409",
            "ErrorResponse",
            &["error"][..],
        ),
    ] {
        let response = &spec["paths"][path][method]["responses"][status]["content"]
            ["application/json"]["schema"];
        assert_eq!(response["$ref"], format!("#/components/schemas/{schema}"));
        for field in fields {
            assert!(
                spec["components"]["schemas"][schema]["properties"]
                    .get(*field)
                    .is_some(),
                "{schema} missing {field}"
            );
        }
    }
    let error = &spec["components"]["schemas"]["ErrorBody"]["properties"];
    assert!(error.get("code").is_some());
    assert!(error.get("message").is_some());
}

#[test]
fn web_logout_and_package_yank_are_documented() {
    let spec: serde_json::Value = serde_json::from_str(&rg_http::openapi::openapi_spec()).unwrap();
    assert!(spec["paths"]["/users/logout"]["post"]["responses"]["200"].is_object());
    let yank = &spec["paths"]
        ["/repos/{owner}/{name}/packages/{pkg_type}/{pkg_name}/{version}/yank"]["patch"];
    assert_eq!(
        yank["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/YankRequest"
    );
    assert_eq!(
        spec["components"]["schemas"]["YankRequest"]["properties"]["yank"]["type"],
        "boolean"
    );
}
