use crate::common;

use common::{create_repo, register_user, spawn_test_app};
use serde_json::{json, Value};

const PASSWORD: &str = "Qz7$wRtm";

async fn put_file(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    path: &str,
    content: &str,
) {
    let response = client
        .post(format!(
            "{base}/api/v1/repos/{owner}/{repo}/contents/{path}"
        ))
        .bearer_auth(token)
        .json(&json!({
            "content": content,
            "message": format!("add {path}")
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        reqwest::StatusCode::OK,
        "failed to create {path}: {}",
        response.text().await.unwrap()
    );
}

#[tokio::test]
async fn markdown_issue_and_pull_request_templates_are_discovered_from_default_branch() {
    let base = spawn_test_app().await;
    let client = reqwest::Client::new();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let owner = format!("tplowner{}", &suffix[..8]);
    let repo = format!("templates{}", &suffix[..8]);
    let token = register_user(&base, &owner, &format!("{owner}@example.com"), PASSWORD).await;
    create_repo(&base, &token, &repo).await;

    put_file(
        &client,
        &base,
        &token,
        &owner,
        &repo,
        ".gitea/ISSUE_TEMPLATE/bug.md",
        "---\nname: Bug report\nabout: Report a reproducible problem\ntitle: '[Bug] '\nlabels: [bug, triage]\nassignees: maintainer\nref: main\n---\n\n## Steps to reproduce\n",
    )
    .await;
    put_file(
        &client,
        &base,
        &token,
        &owner,
        &repo,
        ".github/ISSUE_TEMPLATE/question.md",
        "# Question\n\nWhat do you need help with?\n",
    )
    .await;
    put_file(
        &client,
        &base,
        &token,
        &owner,
        &repo,
        ".gitea/ISSUE_TEMPLATE/config.yml",
        "blank_issues_enabled: false\ncontact_links:\n  - name: Support\n    url: https://example.com/support\n    about: Ask usage questions here\n",
    )
    .await;
    put_file(
        &client,
        &base,
        &token,
        &owner,
        &repo,
        ".github/PULL_REQUEST_TEMPLATE.md",
        "## Summary\n\nDescribe the change.\n\n## Checklist\n- [ ] Tests added\n",
    )
    .await;

    let templates_response = client
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo}/issue_templates"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(templates_response.status(), reqwest::StatusCode::OK);
    let templates: Vec<Value> = templates_response.json().await.unwrap();
    assert_eq!(templates.len(), 2);

    let bug = templates
        .iter()
        .find(|template| template["name"] == "Bug report")
        .expect("bug template should be discovered");
    assert_eq!(bug["title"], "[Bug] ");
    assert_eq!(bug["labels"], json!(["bug", "triage"]));
    assert_eq!(bug["assignees"], json!(["maintainer"]));
    assert_eq!(bug["ref"], "main");
    assert!(bug["content"]
        .as_str()
        .unwrap()
        .contains("## Steps to reproduce"));

    let fallback = templates
        .iter()
        .find(|template| template["file_name"] == ".github/ISSUE_TEMPLATE/question.md")
        .expect("metadata-free Markdown should use filename fallback");
    assert_eq!(fallback["name"], "question.md");

    let config_response = client
        .get(format!("{base}/api/v1/repos/{owner}/{repo}/issue_config"))
        .send()
        .await
        .unwrap();
    assert_eq!(config_response.status(), reqwest::StatusCode::OK);
    let config: Value = config_response.json().await.unwrap();
    assert_eq!(config["blank_issues_enabled"], false);
    assert_eq!(config["contact_links"][0]["name"], "Support");
    assert_eq!(
        config["contact_links"][0]["url"],
        "https://example.com/support"
    );

    let validation: Value = client
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo}/issue_config/validate"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(validation["valid"], true);

    let pull_template_response = client
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo}/pull_request_template"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(pull_template_response.status(), reqwest::StatusCode::OK);
    let pull_template: Value = pull_template_response.json().await.unwrap();
    assert_eq!(
        pull_template["file_name"],
        ".github/PULL_REQUEST_TEMPLATE.md"
    );
    assert!(pull_template["content"]
        .as_str()
        .unwrap()
        .contains("## Checklist"));
}

#[tokio::test]
async fn private_repository_templates_require_read_access() {
    let base = spawn_test_app().await;
    let client = reqwest::Client::new();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let owner = format!("privateowner{}", &suffix[..8]);
    let outsider = format!("outsider{}", &suffix[..8]);
    let repo = format!("private{}", &suffix[..8]);
    let owner_token = register_user(&base, &owner, &format!("{owner}@example.com"), PASSWORD).await;
    let outsider_token = register_user(
        &base,
        &outsider,
        &format!("{outsider}@example.com"),
        PASSWORD,
    )
    .await;

    let create_response = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner_token)
        .json(&json!({"name": repo, "is_private": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(create_response.status(), reqwest::StatusCode::CREATED);

    put_file(
        &client,
        &base,
        &owner_token,
        &owner,
        &repo,
        ".gitea/ISSUE_TEMPLATE/private.md",
        "---\nname: Private issue\nabout: Owners only\n---\nPrivate details\n",
    )
    .await;

    let anonymous = client
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo}/issue_templates"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED);

    let forbidden = client
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo}/issue_templates"
        ))
        .bearer_auth(outsider_token)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);

    let owner_response = client
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo}/issue_templates"
        ))
        .bearer_auth(owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_response.status(), reqwest::StatusCode::OK);
}

#[tokio::test]
async fn yaml_issue_forms_use_the_current_schema_and_render_validated_answers() {
    use reqwest::StatusCode;

    let base = spawn_test_app().await;
    let client = reqwest::Client::new();
    let owner = "formwriter";
    let repo = "structured";
    let token = register_user(&base, owner, "formwriter@example.test", PASSWORD).await;
    create_repo(&base, &token, repo).await;
    let path = ".gitea/ISSUE_TEMPLATE/bug.yml";
    let source = r#"
name: Structured bug
description: Describe a reproducible bug
title: "[Bug] "
labels: [bug]
body:
  - type: markdown
    attributes: { value: "Form-only tip" }
  - type: markdown
    visible: [content]
    attributes: { value: "Created with a structured form." }
  - type: input
    id: reference
    attributes: { label: Reference }
    validations: { required: true, regex: "^BUG-[0-9]+$" }
  - type: input
    id: estimate
    attributes: { label: Estimate }
    validations: { is_number: true }
  - type: textarea
    id: details
    attributes: { label: Details, render: text }
  - type: dropdown
    id: systems
    attributes:
      label: Systems
      options: [Linux, macOS, Windows]
      default: 1
      multiple: true
      list: true
    validations: { required: true }
  - type: checkboxes
    id: checks
    attributes:
      label: Checks
      options:
        - { label: Confirmed, required: true }
        - { label: UI-only, visible: [form] }
        - { label: Publication task, visible: [content] }
"#;
    put_file(&client, &base, &token, owner, repo, path, source).await;
    for (filename, content) in [
        ("config.yml", "blank_issues_enabled: false"),
        ("bad.yaml", "name: broken\nabout: Invalid body\nbody: []"),
    ] {
        put_file(
            &client,
            &base,
            &token,
            owner,
            repo,
            &format!(".gitea/ISSUE_TEMPLATE/{filename}"),
            content,
        )
        .await;
    }

    let api = format!("{base}/api/v1/repos/{owner}/{repo}");
    let list = || client.get(format!("{api}/issue_templates"));
    let create = |body: Value| {
        client
            .post(format!("{api}/issues"))
            .bearer_auth(&token)
            .json(&body)
    };
    let response = list().send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let templates: Vec<Value> = response.json().await.unwrap();
    assert_eq!(templates.len(), 1);
    let template = &templates[0];
    assert_eq!(template["about"], "Describe a reproducible bug");
    assert_eq!(template["title"], "[Bug] ");
    assert_eq!(template["file_name"], path);
    let form = &template["form"];
    let version = form["version"].as_str().unwrap();
    assert_eq!(form["fields"][5]["default"], 1);
    assert_eq!(form["fields"][1]["show_on_form"], false);
    let request = |version: &str, answers: Value| {
        json!({
            "title": "[Bug] Form submission",
            "labels": template["labels"],
            "issue_form": { "file_name": path, "version": version, "answers": answers }
        })
    };
    let answers = json!({
        "reference": "BUG-28",
        "estimate": "2.5",
        "details": "log line\n```\nend",
        "systems": [2, 0],
        "checks": [0, 1],
    });

    for (field, value) in [
        ("reference", json!(" ")),
        ("reference", json!("bad format")),
        ("estimate", json!("NaN")),
        ("systems", json!([0, 99])),
        ("checks", json!([1])),
        ("checks", json!([0, 2])),
        ("made-up", json!("unknown answer")),
    ] {
        let mut invalid = answers.clone();
        invalid[field] = value;
        let response = create(request(version, invalid)).send().await.unwrap();
        let status = response.status();
        let body: Value = response.json().await.unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "INVALID_ISSUE_FORM");
        assert_eq!(body["error"]["details"]["field"], field);
    }

    // An unrelated commit does not stale a form; editing the form file does.
    put_file(
        &client,
        &base,
        &token,
        owner,
        repo,
        "notes.md",
        "Unrelated file",
    )
    .await;
    let unchanged: Vec<Value> = list().send().await.unwrap().json().await.unwrap();
    assert_eq!(unchanged[0]["form"]["version"], version);
    let response = client.post(format!("{api}/contents/{path}"))
        .bearer_auth(&token)
        .json(&json!({ "sha": version, "content": source.replace("Confirmed", "Reviewed"), "message": "Revise form wording" }))
        .send().await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        response.text().await.unwrap()
    );
    let response = create(request(version, answers.clone()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let stale: Value = response.json().await.unwrap();
    assert_eq!(stale["error"]["reason"], "ISSUE_FORM_CHANGED");
    let templates: Vec<Value> = list().send().await.unwrap().json().await.unwrap();
    let current = templates[0]["form"]["version"].as_str().unwrap();
    assert_ne!(current, version);

    let response = create(request(current, answers)).send().await.unwrap();
    let status = response.status();
    let issue: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{issue}");
    assert_eq!(issue["number"], 1);
    let body = issue["body"].as_str().unwrap();
    assert!(!body.contains("Form-only tip"));
    assert!(!body.contains("UI-only"));
    for expected in [
        "Created with a structured form.",
        "### Reference\n\nBUG-28",
        "### Estimate\n\n2.5",
        "````text\nlog line\n```\nend\n````",
        "### Systems\n\n- Linux\n- Windows",
        "### Checks\n\n- [x] Reviewed\n- [ ] Publication task",
    ] {
        assert!(body.contains(expected), "missing {expected:?} in {body}");
    }

    let standalone = ".github/ISSUE_TEMPLATE.yaml";
    put_file(
        &client,
        &base,
        &token,
        owner,
        repo,
        standalone,
        "name: Standalone\nabout: A second form\nbody:\n  - type: input\n    attributes: { label: Answer }\n",
    )
    .await;
    let templates: Vec<Value> = list().send().await.unwrap().json().await.unwrap();
    let form = templates
        .iter()
        .find(|entry| entry["file_name"] == standalone)
        .unwrap();
    let response = create(json!({
        "title": "Standalone answer",
        "issue_form": {
            "file_name": standalone,
            "version": form["form"]["version"],
            "answers": { "0": "Automatically assigned field ID" },
        }
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let issue: Value = response.json().await.unwrap();
    assert_eq!(
        issue["body"],
        "### Answer\n\nAutomatically assigned field ID"
    );
}
