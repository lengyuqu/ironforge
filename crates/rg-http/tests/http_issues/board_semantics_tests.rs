//! Board move/reorder/link semantics: contiguous 0-based ordering, tri-state
//! issue linking, whole-batch rollback, concurrent moves and issue transfer
//! protection.

use crate::common;

use common::{create_issue, create_repo, register_user, spawn_test_app_with_db};
use reqwest::{Method, StatusCode};
use sea_orm::ConnectionTrait;
use serde_json::{json, Value};

const PW: &str = "Qz7$wRtm";

struct Fixture {
    base: String,
    db: rg_db::DatabaseConnection,
    token: String,
    owner: String,
    repo: String,
}

impl Fixture {
    fn url(&self, path: &str) -> String {
        format!(
            "{}/api/v1/repos/{}/{}{}",
            self.base, self.owner, self.repo, path
        )
    }
}

async fn fixture(suffix: &str) -> Fixture {
    let (base, db) = spawn_test_app_with_db().await;
    let owner = format!("bo{suffix}");
    let token = register_user(&base, &owner, &format!("{owner}@example.com"), PW).await;
    let repo = "proj".to_string();
    create_repo(&base, &token, &repo).await;
    Fixture {
        base,
        db,
        token,
        owner,
        repo,
    }
}

async fn call(
    method: Method,
    url: String,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let client = reqwest::Client::new();
    let mut req = client.request(method, url);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    if let Some(body) = body {
        req = req.json(&body);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    let value = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, value)
}

async fn get(f: &Fixture, path: &str) -> (StatusCode, Value) {
    let url = f.url(path);
    call(Method::GET, url, Some(&f.token), None).await
}

async fn post(f: &Fixture, path: &str, body: Value) -> (StatusCode, Value) {
    let url = f.url(path);
    call(Method::POST, url, Some(&f.token), Some(body)).await
}

async fn patch(f: &Fixture, path: &str, body: Value) -> (StatusCode, Value) {
    let url = f.url(path);
    call(Method::PATCH, url, Some(&f.token), Some(body)).await
}

async fn delete(f: &Fixture, path: &str) -> (StatusCode, Value) {
    let url = f.url(path);
    call(Method::DELETE, url, Some(&f.token), None).await
}

async fn create_board(f: &Fixture, name: &str) -> (i64, Vec<i64>) {
    let (status, board) = post(f, "/boards", json!({"name": name})).await;
    assert_eq!(status, StatusCode::CREATED, "{board}");
    let id = board["id"].as_i64().unwrap();
    let (status, full) = get(f, &format!("/boards/{id}")).await;
    assert_eq!(status, StatusCode::OK, "{full}");
    let cols = full["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["column"]["id"].as_i64().unwrap())
        .collect();
    (id, cols)
}

async fn create_card(f: &Fixture, board: i64, column: i64, body: Value) -> i64 {
    let (status, card) = post(f, &format!("/boards/{board}/columns/{column}/cards"), body).await;
    assert_eq!(status, StatusCode::CREATED, "{card}");
    card["id"].as_i64().unwrap()
}

/// Ordered `(id, position, issue_id)` tuples of one column in a board.
async fn column_cards(f: &Fixture, board: i64, column: i64) -> Vec<(i64, i64, Option<i64>)> {
    let (status, full) = get(f, &format!("/boards/{board}")).await;
    assert_eq!(status, StatusCode::OK, "{full}");
    full["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["column"]["id"] == column)
        .map(|c| {
            c["cards"]
                .as_array()
                .unwrap()
                .iter()
                .map(|card| {
                    (
                        card["id"].as_i64().unwrap(),
                        card["position"].as_i64().unwrap(),
                        card["issue_id"].as_i64(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn assert_contiguous(cards: &[(i64, i64, Option<i64>)]) {
    for (index, (_, position, _)) in cards.iter().enumerate() {
        assert_eq!(
            *position, index as i64,
            "positions must be contiguous from 0: {cards:?}"
        );
    }
}

#[tokio::test]
async fn card_issue_link_is_tri_state_and_rejects_foreign_issues() {
    let f = fixture("link").await;
    create_repo(&f.base, &f.token, "second").await;
    let (own_issue, _) = create_issue(&f.base, &f.token, &f.owner, &f.repo, "here").await;
    let (foreign_issue, _) = create_issue(&f.base, &f.token, &f.owner, "second", "elsewhere").await;
    let (board, cols) = create_board(&f, "Links").await;

    // A note-only card has no issue link.
    let note_card = create_card(&f, board, cols[0], json!({"note": "note"})).await;
    let (_, full) = get(&f, &format!("/boards/{board}")).await;
    let card = &full["columns"][0]["cards"][0];
    assert_eq!(card["id"], note_card);
    assert_eq!(card["issue_id"], Value::Null);

    // Link an issue from this repository.
    let (status, linked) = patch(
        &f,
        &format!("/boards/{board}/cards/{note_card}"),
        json!({"issue_id": own_issue}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["issue_id"], own_issue);

    // Omitting issue_id leaves the link intact (even while changing the note).
    let (status, untouched) = patch(
        &f,
        &format!("/boards/{board}/cards/{note_card}"),
        json!({"note": "renamed"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{untouched}");
    assert_eq!(untouched["issue_id"], own_issue);
    assert_eq!(untouched["note"], "renamed");

    // Explicit JSON null unlinks the card.
    let (status, unlinked) = patch(
        &f,
        &format!("/boards/{board}/cards/{note_card}"),
        json!({"issue_id": null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unlinked}");
    assert_eq!(unlinked["issue_id"], Value::Null);
    assert_eq!(unlinked["note"], "renamed");

    // An empty update is a no-op and keeps the cleared link.
    let (status, same) = patch(&f, &format!("/boards/{board}/cards/{note_card}"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{same}");
    assert_eq!(same["issue_id"], Value::Null);

    // Relink, then refuse an issue of another repository without changing it.
    let (status, relinked) = patch(
        &f,
        &format!("/boards/{board}/cards/{note_card}"),
        json!({"issue_id": own_issue}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{relinked}");
    assert_eq!(relinked["issue_id"], own_issue);

    let (status, refused) = patch(
        &f,
        &format!("/boards/{board}/cards/{note_card}"),
        json!({"issue_id": foreign_issue}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, created_refused) = post(
        &f,
        &format!("/boards/{board}/columns/{}/cards", cols[0]),
        json!({"issue_id": foreign_issue}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{created_refused}");

    let (_, full) = get(&f, &format!("/boards/{board}")).await;
    let cards = full["columns"][0]["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["issue_id"], own_issue);
    assert_eq!(cards[0]["note"], "renamed");
}

#[tokio::test]
async fn move_card_renumbers_columns_and_rejects_bad_positions() {
    let f = fixture("move").await;
    let (board, cols) = create_board(&f, "Flow").await;
    let other_board = create_board(&f, "Other").await;

    let a = create_card(&f, board, cols[0], json!({"note": "a"})).await;
    let b = create_card(&f, board, cols[0], json!({"note": "b"})).await;
    let c = create_card(&f, board, cols[0], json!({"note": "c"})).await;
    let d = create_card(&f, board, cols[1], json!({"note": "d"})).await;

    let ids = |cards: &[(i64, i64, Option<i64>)]| -> Vec<i64> {
        cards.iter().map(|(id, _, _)| *id).collect()
    };

    // Cross-column move in the middle: col1 becomes [d, a], col0 [b, c].
    let (status, moved) = post(
        &f,
        &format!("/boards/{board}/cards/{a}/move"),
        json!({"column_id": cols[1], "position": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["column_id"], cols[1]);
    assert_eq!(moved["position"], 1);
    let col0 = column_cards(&f, board, cols[0]).await;
    let col1 = column_cards(&f, board, cols[1]).await;
    assert_eq!(ids(&col0), vec![b, c]);
    assert_eq!(ids(&col1), vec![d, a]);
    assert_contiguous(&col0);
    assert_contiguous(&col1);

    // Same-column move to the front: col0 becomes [c, b].
    let (status, moved) = post(
        &f,
        &format!("/boards/{board}/cards/{c}/move"),
        json!({"column_id": cols[0], "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    let col0 = column_cards(&f, board, cols[0]).await;
    assert_eq!(ids(&col0), vec![c, b]);
    assert_contiguous(&col0);

    // Same-column move to the end (position == other cards) is allowed.
    let (status, moved) = post(
        &f,
        &format!("/boards/{board}/cards/{c}/move"),
        json!({"column_id": cols[0], "position": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    let col0 = column_cards(&f, board, cols[0]).await;
    assert_eq!(ids(&col0), vec![b, c]);
    assert_contiguous(&col0);

    // Append to another column with position == number of other cards.
    let (status, moved) = post(
        &f,
        &format!("/boards/{board}/cards/{c}/move"),
        json!({"column_id": cols[1], "position": 2}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    let col0 = column_cards(&f, board, cols[0]).await;
    let col1 = column_cards(&f, board, cols[1]).await;
    assert_eq!(ids(&col0), vec![b]);
    assert_eq!(ids(&col1), vec![d, a, c]);
    assert_contiguous(&col0);
    assert_contiguous(&col1);

    let snapshot = (
        column_cards(&f, board, cols[0]).await,
        column_cards(&f, board, cols[1]).await,
    );

    // Negative and out-of-range positions are rejected without changes.
    for position in [-1, 4] {
        let (status, body) = post(
            &f,
            &format!("/boards/{board}/cards/{b}/move"),
            json!({"column_id": cols[1], "position": position}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "position {position}: {body}"
        );
    }
    // Target column of another board is a bad reference, as is another board's card.
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/{b}/move"),
        json!({"column_id": other_board.1[0], "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let foreign_card = create_card(&f, other_board.0, other_board.1[0], json!({"note": "x"})).await;
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/{foreign_card}/move"),
        json!({"column_id": cols[0], "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/999999/move"),
        json!({"column_id": cols[0], "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    assert_eq!(
        snapshot,
        (
            column_cards(&f, board, cols[0]).await,
            column_cards(&f, board, cols[1]).await
        )
    );
}

#[tokio::test]
async fn reorder_cards_validates_batches_and_rolls_back_midway_failures() {
    let f = fixture("reorder").await;
    let (board, cols) = create_board(&f, "Order").await;
    let (other_board, other_cols) = create_board(&f, "Other").await;
    let a = create_card(&f, board, cols[0], json!({"note": "a"})).await;
    let b = create_card(&f, board, cols[0], json!({"note": "b"})).await;
    let c = create_card(&f, board, cols[0], json!({"note": "c"})).await;
    let d = create_card(&f, board, cols[0], json!({"note": "d"})).await;
    let foreign = create_card(&f, other_board, other_cols[0], json!({"note": "foreign"})).await;

    let ids = |cards: &[(i64, i64, Option<i64>)]| -> Vec<i64> {
        cards.iter().map(|(id, _, _)| *id).collect()
    };

    // Full reorder: [a,b,c,d] -> [b,d,c,a].
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/reorder"),
        json!({"positions": [[a, 3], [b, 0], [c, 2], [d, 1]]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"status": "ok"}));
    let order = column_cards(&f, board, cols[0]).await;
    assert_eq!(ids(&order), vec![b, d, c, a]);
    assert_contiguous(&order);

    // Partial reorder: move `a` to the front, others keep relative order.
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/reorder"),
        json!({"positions": [[a, 0]]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let order = column_cards(&f, board, cols[0]).await;
    assert_eq!(ids(&order), vec![a, b, d, c]);
    assert_contiguous(&order);

    let snapshot = column_cards(&f, board, cols[0]).await;
    for (positions, label) in [
        (json!([[a, 0], [a, 1]]), "duplicate card"),
        (json!([[a, 0], [b, 0]]), "duplicate position"),
        (json!([[a, 4]]), "out of range"),
        (json!([[a, -1]]), "negative"),
        (json!([[999999, 0]]), "missing card"),
    ] {
        let (status, body) = post(
            &f,
            &format!("/boards/{board}/cards/reorder"),
            json!({"positions": positions}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
    }
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/reorder"),
        json!({"positions": [[foreign, 0]]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(snapshot, column_cards(&f, board, cols[0]).await);

    // Inject a failure on the last row of the batch: earlier updates in the
    // same transaction must be rolled back too.
    assert_eq!(
        column_cards(&f, board, cols[0]).await,
        vec![(a, 0, None), (b, 1, None), (d, 2, None), (c, 3, None),]
    );
    f.db.execute_unprepared(&format!(
        "CREATE TRIGGER fail_card_position BEFORE UPDATE OF position ON board_cards \
         WHEN NEW.id = {c} BEGIN SELECT RAISE(ABORT, 'injected failure'); END"
    ))
    .await
    .unwrap();
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/reorder"),
        json!({"positions": [[a, 3], [b, 0], [c, 1], [d, 2]]}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"]["message"], "Internal server error");
    assert_eq!(snapshot, column_cards(&f, board, cols[0]).await);

    f.db.execute_unprepared("DROP TRIGGER fail_card_position")
        .await
        .unwrap();

    // The same failure injection during a move must leave both columns intact.
    f.db.execute_unprepared(&format!(
        "CREATE TRIGGER fail_card_move BEFORE UPDATE OF position ON board_cards \
         WHEN NEW.id = {c} BEGIN SELECT RAISE(ABORT, 'injected failure'); END"
    ))
    .await
    .unwrap();
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/{a}/move"),
        json!({"column_id": cols[1], "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(snapshot, column_cards(&f, board, cols[0]).await);
    assert!(column_cards(&f, board, cols[1]).await.is_empty());
    f.db.execute_unprepared("DROP TRIGGER fail_card_move")
        .await
        .unwrap();

    // After dropping the trigger the same request succeeds.
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/cards/{a}/move"),
        json!({"column_id": cols[1], "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let col0 = column_cards(&f, board, cols[0]).await;
    let col1 = column_cards(&f, board, cols[1]).await;
    assert_eq!(ids(&col0), vec![b, d, c]);
    assert_eq!(ids(&col1), vec![a]);
    assert_contiguous(&col0);
    assert_contiguous(&col1);
}

#[tokio::test]
async fn concurrent_moves_keep_every_column_a_valid_permutation() {
    let f = fixture("race").await;
    let (board, cols) = create_board(&f, "Race").await;
    let mut cards = Vec::new();
    for index in 0..3 {
        cards.push(create_card(&f, board, cols[0], json!({"note": format!("a{index}")})).await);
        cards.push(create_card(&f, board, cols[1], json!({"note": format!("b{index}")})).await);
    }

    // Six concurrent moves, alternating target columns and using position 0.
    let client = reqwest::Client::new();
    let mut handles = Vec::new();
    for (index, card_id) in cards.iter().enumerate() {
        let url = f.url(&format!("/boards/{board}/cards/{card_id}/move"));
        let target = if index % 2 == 0 { cols[1] } else { cols[0] };
        let token = f.token.clone();
        let client = client.clone();
        handles.push(tokio::spawn(async move {
            let resp = client
                .post(url)
                .bearer_auth(token)
                .json(&json!({"column_id": target, "position": 0}))
                .send()
                .await
                .unwrap();
            resp.status()
        }));
    }
    for handle in handles {
        let status = handle.await.unwrap();
        assert!(
            status == StatusCode::OK,
            "concurrent move failed with {status}"
        );
    }

    let (status, full) = get(&f, &format!("/boards/{board}")).await;
    assert_eq!(status, StatusCode::OK, "{full}");
    let mut seen = Vec::new();
    for column in full["columns"].as_array().unwrap() {
        let column_id = column["column"]["id"].as_i64().unwrap();
        let cards = column_cards(&f, board, column_id).await;
        assert_contiguous(&cards);
        seen.extend(cards.iter().map(|(id, _, _)| *id));
    }
    seen.sort_unstable();
    let mut expected = cards.clone();
    expected.sort_unstable();
    assert_eq!(seen, expected, "every card appears exactly once");
}

#[tokio::test]
async fn deleting_a_column_or_board_cascades_to_cards() {
    let f = fixture("cascade").await;
    let (board, cols) = create_board(&f, "Cascade").await;
    let card_id = create_card(&f, board, cols[0], json!({"note": "bye"})).await;

    let (status, body) = delete(&f, &format!("/boards/{board}/columns/{}", cols[0])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, full) = get(&f, &format!("/boards/{board}")).await;
    assert_eq!(full["columns"].as_array().unwrap().len(), 2);
    assert!(
        f.db.query_one_raw(sea_orm::Statement::from_string(
            f.db.get_database_backend(),
            format!("SELECT COUNT(*) AS n FROM board_cards WHERE id = {card_id}"),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<i64>(0)
        .unwrap()
            == 0
    );

    let card_id = create_card(&f, board, cols[1], json!({"note": "bye too"})).await;
    let (status, body) = delete(&f, &format!("/boards/{board}")).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let remaining =
        f.db.query_one_raw(sea_orm::Statement::from_string(
            f.db.get_database_backend(),
            format!(
                "SELECT (SELECT COUNT(*) FROM board_columns WHERE board_id = {board}) + \
                        (SELECT COUNT(*) FROM board_cards WHERE id = {card_id}) AS n"
            ),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<i64>(0)
        .unwrap();
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn archived_repository_keeps_boards_readable_and_refuses_writes_until_restored() {
    let f = fixture("arch").await;
    let (board, cols) = create_board(&f, "ReadOnly").await;
    let base_repo = format!("{}/api/v1/repos/{}/{}", f.base, f.owner, f.repo);
    let client = reqwest::Client::new();
    let archived = client
        .post(format!("{base_repo}/archive"))
        .bearer_auth(&f.token)
        .send()
        .await
        .unwrap();
    assert_eq!(archived.status(), StatusCode::OK);

    // Reads stay available (including cards and columns).
    let (status, full) = get(&f, &format!("/boards/{board}")).await;
    assert_eq!(status, StatusCode::OK, "{full}");
    assert_eq!(full["board"]["name"], "ReadOnly");

    // Every write is refused with 403 while archived.
    let (status, body) = post(&f, "/boards", json!({"name": "blocked"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = patch(&f, &format!("/boards/{board}"), json!({"name": "blocked"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = post(
        &f,
        &format!("/boards/{board}/columns/{}/cards", cols[0]),
        json!({"note": "blocked"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = delete(&f, &format!("/boards/{board}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let restored = client
        .post(format!("{base_repo}/unarchive"))
        .bearer_auth(&f.token)
        .send()
        .await
        .unwrap();
    assert_eq!(restored.status(), StatusCode::OK);
    let card = create_card(&f, board, cols[0], json!({"note": "allowed"})).await;
    assert!(card > 0);
}

#[tokio::test]
async fn issue_transfer_refuses_board_cards_and_succeeds_after_unlink() {
    let f = fixture("transfer").await;
    create_repo(&f.base, &f.token, "target").await;
    let (issue_id, number) = create_issue(&f.base, &f.token, &f.owner, &f.repo, "carded").await;
    let (board, cols) = create_board(&f, "Board").await;
    let card_id = create_card(
        &f,
        board,
        cols[0],
        json!({"issue_id": issue_id, "note": "tracks issue"}),
    )
    .await;

    let transfer_url = f.url(&format!("/issues/{number}/transfer"));
    let (status, body) = call(
        Method::POST,
        transfer_url.clone(),
        Some(&f.token),
        Some(json!({"new_owner": f.owner, "repo_name": "target"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "ISSUE_TRANSFER_BLOCKED");

    // The issue is still in the source repository and the card still links it.
    let (status, _) = get(&f, &format!("/issues/{number}")).await;
    assert_eq!(status, StatusCode::OK);
    let (_, full) = get(&f, &format!("/boards/{board}")).await;
    assert_eq!(full["columns"][0]["cards"][0]["issue_id"], issue_id);

    // Unlink the card, then the transfer succeeds; the note card stays behind.
    let (status, unlinked) = patch(
        &f,
        &format!("/boards/{board}/cards/{card_id}"),
        json!({"issue_id": null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unlinked}");
    assert_eq!(unlinked["issue_id"], Value::Null);

    let (status, moved) = call(
        Method::POST,
        transfer_url,
        Some(&f.token),
        Some(json!({"new_owner": f.owner, "repo_name": "target"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["title"], "carded");
    assert_eq!(moved["original_number"], number);

    let (_, full) = get(&f, &format!("/boards/{board}")).await;
    let card = &full["columns"][0]["cards"][0];
    assert_eq!(card["id"], card_id);
    assert_eq!(card["issue_id"], Value::Null);
    assert_eq!(card["note"], "tracks issue");
    assert_eq!(card["issue"], Value::Null);
}
