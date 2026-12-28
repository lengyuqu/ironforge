//! Board service — business logic for project boards (Kanban).
//!
//! Boards belong to a repository or organization. Each board has
//! columns, and each column has cards. Cards can be linked to
//! issues or be free-text notes.
//!
//! Column and card positions are 0-based. Every column keeps a contiguous
//! `0..n` ordering: moving or reordering a card rewrites the whole affected
//! column inside one transaction, so concurrent readers never observe a
//! duplicate, gap or partially applied batch.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::error::{CoreContext, CoreError, CoreResult};
use chrono::Utc;
use rg_db::entities::board::{ActiveModel as BoardAM, Model as Board};
use rg_db::entities::board_card::{ActiveModel as CardAM, Model as Card};
use rg_db::entities::board_column::{ActiveModel as ColumnAM, Model as Column};
use rg_db::entities::issue::Model as Issue;
use sea_orm::{
    ActiveValue::Set, ConnectionTrait, DatabaseBackend, DatabaseConnection, TransactionTrait,
};

// ── Scope checks ─────────────────────────────────────────────────────────
//
// Board, column and card ids arrive in URL paths next to the repository the
// caller was authorised against. Every lookup below is therefore anchored to
// that repository (and board), so an id that exists in some other repository
// is reported as not found instead of being read or modified.

async fn require_board_on<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    board_id: i64,
) -> CoreResult<Board> {
    match rg_db::ops::board_ops::find_board_by_id(db, board_id).await? {
        Some(board) if board.repo_id == Some(repo_id) => Ok(board),
        _ => Err(CoreError::not_found("board not found")),
    }
}

async fn require_board(db: &DatabaseConnection, repo_id: i64, board_id: i64) -> CoreResult<Board> {
    require_board_on(db, repo_id, board_id).await
}

async fn require_column_on<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    board_id: i64,
    column_id: i64,
) -> CoreResult<Column> {
    require_board_on(db, repo_id, board_id).await?;
    match rg_db::ops::board_ops::find_column_by_id(db, column_id).await? {
        Some(column) if column.board_id == board_id => Ok(column),
        _ => Err(CoreError::not_found("column not found")),
    }
}

async fn require_column(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    column_id: i64,
) -> CoreResult<Column> {
    require_column_on(db, repo_id, board_id, column_id).await
}

async fn require_card_on<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    board_id: i64,
    card_id: i64,
) -> CoreResult<Card> {
    require_board_on(db, repo_id, board_id).await?;
    let card = rg_db::ops::board_ops::find_card_by_id(db, card_id)
        .await?
        .ok_or_else(|| CoreError::not_found("card not found"))?;
    match rg_db::ops::board_ops::find_column_by_id(db, card.column_id).await? {
        Some(column) if column.board_id == board_id => {
            if let Some(id) = card.issue_id {
                if !crate::repo::features::get(db, repo_id)
                    .await?
                    .issues_enabled
                {
                    return Err(CoreError::not_found("card not found"));
                }
                if !rg_db::ops::issue_ops::find_by_id(db, id)
                    .await?
                    .is_some_and(|issue| issue.repo_id == repo_id)
                {
                    return Err(CoreError::not_found("card not found"));
                }
            }
            Ok(card)
        }
        _ => Err(CoreError::not_found("card not found")),
    }
}

async fn require_card(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    card_id: i64,
) -> CoreResult<Card> {
    require_card_on(db, repo_id, board_id, card_id).await
}

/// A card may only link to an issue of the board's own repository; otherwise
/// the board view would expose another repository's issue.
async fn ensure_issue_in_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    issue_id: i64,
) -> CoreResult<()> {
    crate::repo::features::require(db, repo_id, crate::repo::features::Feature::Issues).await?;
    match rg_db::ops::issue_ops::find_by_id(db, issue_id).await? {
        Some(issue) if issue.repo_id == repo_id => Ok(()),
        _ => Err(CoreError::invalid_input(format!(
            "issue {issue_id} not found in this repository"
        ))),
    }
}

fn require_name(value: &str, what: &str) -> CoreResult<()> {
    if value.trim().is_empty() {
        return Err(CoreError::invalid_input(format!("{what} cannot be empty")));
    }
    Ok(())
}

/// Whether a failed database operation hit SQLite's busy/locked retryable
/// contention. Only SQLite reports busy this way; Postgres/MySQL deadlocks and
/// serialization failures stay errors.
fn is_busy(error: &CoreError) -> bool {
    match error {
        CoreError::Internal(inner) => inner.chain().any(|cause| {
            cause
                .downcast_ref::<sea_orm::DbErr>()
                .is_some_and(rg_db::is_sqlite_busy)
        }),
        _ => false,
    }
}

/// Retry a whole transaction on short SQLite busy contention. The closure
/// must roll back before returning an error so a retry starts clean.
async fn retry_busy_sqlite<T, F, Fut>(db: &DatabaseConnection, mut operation: F) -> CoreResult<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = CoreResult<T>>,
{
    let sqlite = db.get_database_backend() == DatabaseBackend::Sqlite;
    let mut attempts = 0u32;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) if sqlite && attempts < 50 && is_busy(&error) => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

// ── Board CRUD ───────────────────────────────────────────────────────────

/// Create a new project board.
///
/// The board row and its default columns are written in one transaction —
/// a board left without its columns is unusable.
pub async fn create_board(
    db: &DatabaseConnection,
    name: String,
    description: Option<String>,
    repo_id: Option<i64>,
    org_id: Option<i64>,
    created_by: i64,
) -> CoreResult<Board> {
    require_name(&name, "board name")?;
    let now = Utc::now();
    let model = BoardAM {
        name: Set(name),
        description: Set(description),
        repo_id: Set(repo_id),
        org_id: Set(org_id),
        created_by: Set(created_by),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };

    let txn = db
        .begin()
        .await
        .context("db: begin create-board transaction")?;
    let board = rg_db::ops::board_ops::create_board(&txn, model).await?;

    // Auto-create default columns
    for (i, (name, color)) in ["To Do", "In Progress", "Done"]
        .iter()
        .zip(["#6366f1", "#f59e0b", "#22c55e"])
        .enumerate()
    {
        let col = ColumnAM {
            board_id: Set(board.id),
            name: Set(name.to_string()),
            color: Set(Some(color.to_string())),
            position: Set(i as i32),
            created_at: Set(now),
            ..Default::default()
        };
        rg_db::ops::board_ops::create_column(&txn, col).await?;
    }
    txn.commit()
        .await
        .context("db: commit create-board transaction")?;

    Ok(board)
}

/// Get a board of the given repository with all columns and cards.
pub async fn get_board(db: &DatabaseConnection, repo_id: i64, id: i64) -> CoreResult<BoardFull> {
    let issues_enabled = crate::repo::features::get(db, repo_id)
        .await?
        .issues_enabled;
    let board = require_board(db, repo_id, id).await?;

    let columns = rg_db::ops::board_ops::list_columns_by_board(db, board.id).await?;
    let mut columns_full = Vec::new();

    for col in columns {
        let cards = rg_db::ops::board_ops::list_cards_by_column(db, col.id).await?;
        let mut cards_full = Vec::with_capacity(cards.len());
        for card in cards {
            let issue = match card.issue_id {
                Some(issue_id) if issues_enabled => {
                    rg_db::ops::issue_ops::find_by_id(db, issue_id).await?
                }
                _ => None,
            };
            if card.issue_id.is_none()
                || issue.as_ref().is_some_and(|issue| issue.repo_id == repo_id)
            {
                cards_full.push(CardFull { card, issue });
            }
        }
        columns_full.push(ColumnFull {
            column: col,
            cards: cards_full,
        });
    }

    Ok(BoardFull {
        board,
        columns: columns_full,
    })
}

/// List boards for a repository.
pub async fn list_boards_by_repo(db: &DatabaseConnection, repo_id: i64) -> CoreResult<Vec<Board>> {
    Ok(rg_db::ops::board_ops::list_boards_by_repo(db, repo_id).await?)
}

/// List boards for an organization.
pub async fn list_boards_by_org(db: &DatabaseConnection, org_id: i64) -> CoreResult<Vec<Board>> {
    Ok(rg_db::ops::board_ops::list_boards_by_org(db, org_id).await?)
}

/// Update a board's metadata.
pub async fn update_board(
    db: &DatabaseConnection,
    repo_id: i64,
    id: i64,
    name: Option<String>,
    description: Option<String>,
) -> CoreResult<Board> {
    let existing = require_board(db, repo_id, id).await?;

    let mut model: BoardAM = existing.into();
    if let Some(v) = name {
        require_name(&v, "board name")?;
        model.name = Set(v);
    }
    if let Some(v) = description {
        model.description = Set(Some(v));
    }
    model.updated_at = Set(Utc::now());

    Ok(rg_db::ops::board_ops::update_board(db, model).await?)
}

/// Delete a board of the given repository. Its columns and cards are removed
/// by the foreign-key cascade.
pub async fn delete_board(db: &DatabaseConnection, repo_id: i64, id: i64) -> CoreResult<()> {
    require_board(db, repo_id, id).await?;
    Ok(rg_db::ops::board_ops::delete_board_by_id(db, id).await?)
}

// ── Column CRUD ──────────────────────────────────────────────────────────

/// Create a new column.
pub async fn create_column(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    name: String,
    color: Option<String>,
) -> CoreResult<Column> {
    require_board(db, repo_id, board_id).await?;
    require_name(&name, "column name")?;

    // Get the next position
    let columns = rg_db::ops::board_ops::list_columns_by_board(db, board_id).await?;
    let pos = columns.len() as i32;

    let now = Utc::now();
    let model = ColumnAM {
        board_id: Set(board_id),
        name: Set(name),
        color: Set(color),
        position: Set(pos),
        created_at: Set(now),
        ..Default::default()
    };

    Ok(rg_db::ops::board_ops::create_column(db, model).await?)
}

/// Update a column.
pub async fn update_column(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    id: i64,
    name: Option<String>,
    color: Option<String>,
) -> CoreResult<Column> {
    let existing = require_column(db, repo_id, board_id, id).await?;

    let mut model: ColumnAM = existing.into();
    if let Some(v) = name {
        require_name(&v, "column name")?;
        model.name = Set(v);
    }
    if let Some(v) = color {
        model.color = Set(Some(v));
    }
    Ok(rg_db::ops::board_ops::update_column(db, model).await?)
}

/// Delete a column. Cards in the column are removed by the foreign-key
/// cascade.
pub async fn delete_column(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    id: i64,
) -> CoreResult<()> {
    require_column(db, repo_id, board_id, id).await?;
    Ok(rg_db::ops::board_ops::delete_column_by_id(db, id).await?)
}

// ── Card CRUD ────────────────────────────────────────────────────────────

/// Create a new card at the end of a column.
pub async fn create_card(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    column_id: i64,
    issue_id: Option<i64>,
    note: Option<String>,
) -> CoreResult<Card> {
    require_column(db, repo_id, board_id, column_id).await?;
    if let Some(issue_id) = issue_id {
        ensure_issue_in_repo(db, repo_id, issue_id).await?;
    }

    let cards = rg_db::ops::board_ops::list_cards_by_column(db, column_id).await?;
    let pos = cards.len() as i32;
    let now = Utc::now();

    let model = CardAM {
        column_id: Set(column_id),
        issue_id: Set(issue_id),
        note: Set(note),
        position: Set(pos),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };

    Ok(rg_db::ops::board_ops::create_card(db, model).await?)
}

/// Update a card's note or issue link.
///
/// `issue_id` is tri-state: `None` leaves the link untouched, `Some(None)`
/// clears it, and `Some(Some(id))` links the issue of the same repository.
pub async fn update_card(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    id: i64,
    note: Option<String>,
    issue_id: Option<Option<i64>>,
) -> CoreResult<Card> {
    let existing = require_card(db, repo_id, board_id, id).await?;
    if let Some(Some(issue_id)) = issue_id {
        ensure_issue_in_repo(db, repo_id, issue_id).await?;
    }

    let mut model: CardAM = existing.into();
    if let Some(v) = note {
        model.note = Set(Some(v));
    }
    if let Some(v) = issue_id {
        model.issue_id = Set(v);
    }
    model.updated_at = Set(Utc::now());

    Ok(rg_db::ops::board_ops::update_card(db, model).await?)
}

async fn move_card_once(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    card_id: i64,
    new_column_id: i64,
    new_position: i32,
) -> CoreResult<Card> {
    let txn = db
        .begin()
        .await
        .context("db: begin move-card transaction")?;
    let result: CoreResult<Card> = async {
        let card = require_card_on(&txn, repo_id, board_id, card_id).await?;
        // The target column comes from the request body, so a bad reference is
        // a client error (400) rather than a missing URL resource.
        match rg_db::ops::board_ops::find_column_by_id(&txn, new_column_id).await? {
            Some(column) if column.board_id == board_id => {}
            _ => {
                return Err(CoreError::invalid_input(format!(
                    "column {new_column_id} not found on this board"
                )))
            }
        }

        if new_position < 0 {
            return Err(CoreError::invalid_input(format!(
                "position {new_position} must be 0 or greater"
            )));
        }

        let same_column = card.column_id == new_column_id;
        if !same_column {
            let source_cards =
                rg_db::ops::board_ops::list_cards_by_column(&txn, card.column_id).await?;
            let source_ids: Vec<i64> = source_cards
                .into_iter()
                .filter(|other| other.id != card_id)
                .map(|other| other.id)
                .collect();
            let updates: Vec<(i64, i32)> = source_ids
                .iter()
                .enumerate()
                .map(|(index, id)| (*id, index as i32))
                .collect();
            rg_db::ops::board_ops::apply_card_positions(&txn, &updates).await?;
        }

        let mut target_cards = rg_db::ops::board_ops::list_cards_by_column(&txn, new_column_id).await?;
        target_cards.retain(|other| other.id != card_id);
        if new_position as usize > target_cards.len() {
            return Err(CoreError::invalid_input(format!(
                "position {new_position} is out of range for column {new_column_id} with {} other cards (valid: 0..={})",
                target_cards.len(),
                target_cards.len()
            )));
        }

        if !same_column {
            let mut moved: CardAM = card.into();
            moved.column_id = Set(new_column_id);
            moved.updated_at = Set(Utc::now());
            rg_db::ops::board_ops::update_card(&txn, moved).await?;
        }

        let mut target_ids: Vec<i64> = target_cards.into_iter().map(|other| other.id).collect();
        target_ids.insert(new_position as usize, card_id);
        let updates: Vec<(i64, i32)> = target_ids
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index as i32))
            .collect();
        rg_db::ops::board_ops::apply_card_positions(&txn, &updates).await?;

        rg_db::ops::board_ops::find_card_by_id(&txn, card_id)
            .await?
            .ok_or_else(|| CoreError::internal("card disappeared during move"))
    }
    .await;

    match result {
        Ok(card) => {
            txn.commit()
                .await
                .context("db: commit move-card transaction")?;
            Ok(card)
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

/// Move a card to another column of the same board with a specific position.
///
/// `new_position` is a 0-based index in the target column after the move;
/// the number of other cards in that column appends the card. Every touched
/// column is renumbered contiguously in the same transaction, and concurrent
/// moves are serialized by the transaction (last committed move wins as a
/// whole, never a partial ordering).
pub async fn move_card(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    card_id: i64,
    new_column_id: i64,
    new_position: i32,
) -> CoreResult<Card> {
    retry_busy_sqlite(db, || {
        move_card_once(db, repo_id, board_id, card_id, new_column_id, new_position)
    })
    .await
}

async fn reorder_cards_once(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    positions: &[(i64, i32)],
) -> CoreResult<()> {
    let txn = db
        .begin()
        .await
        .context("db: begin reorder-cards transaction")?;
    let result: CoreResult<()> = async {
        require_board_on(&txn, repo_id, board_id).await?;
        if positions.is_empty() {
            return Ok(());
        }

        // Duplicate card ids would make the final order ambiguous.
        let mut seen = HashSet::new();
        for (card_id, _) in positions {
            if !seen.insert(*card_id) {
                return Err(CoreError::invalid_input(format!(
                    "card {card_id} appears more than once in positions"
                )));
            }
        }

        let columns = rg_db::ops::board_ops::list_columns_by_board(&txn, board_id).await?;
        let mut column_cards: HashMap<i64, Vec<Card>> = HashMap::new();
        let mut card_column: HashMap<i64, i64> = HashMap::new();
        for column in &columns {
            let cards = rg_db::ops::board_ops::list_cards_by_column(&txn, column.id).await?;
            for card in &cards {
                card_column.insert(card.id, column.id);
            }
            column_cards.insert(column.id, cards);
        }

        let mut moves_by_column: HashMap<i64, Vec<(i64, i32)>> = HashMap::new();
        for (card_id, position) in positions {
            if *position < 0 {
                return Err(CoreError::invalid_input(format!(
                    "position {position} for card {card_id} must be 0 or greater"
                )));
            }
            let column_id = card_column.get(card_id).copied().ok_or_else(|| {
                CoreError::invalid_input(format!("card {card_id} not found on this board"))
            })?;
            moves_by_column
                .entry(column_id)
                .or_default()
                .push((*card_id, *position));
        }

        let mut affected_columns: Vec<i64> = moves_by_column.keys().copied().collect();
        affected_columns.sort_unstable();
        let mut all_updates: Vec<(i64, i32)> = Vec::new();
        for column_id in affected_columns {
            let cards = &column_cards[&column_id];
            let moves = &moves_by_column[&column_id];
            let len = cards.len();
            let mut targets = HashSet::new();
            for (card_id, position) in moves {
                if *position as usize >= len {
                    return Err(CoreError::invalid_input(format!(
                        "position {position} for card {card_id} is out of range for column {column_id} with {len} cards (valid: 0..{})",
                        len.saturating_sub(1)
                    )));
                }
                if !targets.insert(*position) {
                    return Err(CoreError::invalid_input(format!(
                        "duplicate position {position} in column {column_id}"
                    )));
                }
            }

            let moved_ids: HashSet<i64> = moves.iter().map(|(id, _)| *id).collect();
            let mut order: Vec<i64> = cards
                .iter()
                .filter(|card| !moved_ids.contains(&card.id))
                .map(|card| card.id)
                .collect();
            let mut ordered_moves = moves.clone();
            ordered_moves.sort_by_key(|(_, position)| *position);
            for (card_id, position) in ordered_moves {
                let index = position as usize;
                if index > order.len() {
                    return Err(CoreError::invalid_input(format!(
                        "position {position} for card {card_id} is out of range in column {column_id}"
                    )));
                }
                order.insert(index, card_id);
            }
            for (index, card_id) in order.into_iter().enumerate() {
                all_updates.push((card_id, index as i32));
            }
        }

        rg_db::ops::board_ops::apply_card_positions(&txn, &all_updates).await?;
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            txn.commit()
                .await
                .context("db: commit reorder-cards transaction")?;
            Ok(())
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

/// Reorder cards of a board.
///
/// Each `(card_id, position)` sets that card's 0-based position within its
/// current column. Cards not mentioned keep their relative order around the
/// moved ones; duplicate cards, duplicate target positions in one column and
/// positions outside `0..column_len` are rejected. The whole batch runs in
/// one transaction: every position is written or none is.
pub async fn reorder_cards(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    positions: Vec<(i64, i32)>,
) -> CoreResult<()> {
    retry_busy_sqlite(db, || reorder_cards_once(db, repo_id, board_id, &positions)).await
}

/// Delete a card.
pub async fn delete_card(
    db: &DatabaseConnection,
    repo_id: i64,
    board_id: i64,
    id: i64,
) -> CoreResult<()> {
    require_card(db, repo_id, board_id, id).await?;
    Ok(rg_db::ops::board_ops::delete_card_by_id(db, id).await?)
}

// ── Full response types ──────────────────────────────────────────────────

/// A full board view with columns and cards.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct BoardFull {
    pub board: Board,
    pub columns: Vec<ColumnFull>,
}

/// A column with its cards.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct ColumnFull {
    pub column: Column,
    pub cards: Vec<CardFull>,
}

/// A card plus optional issue metadata for frontend issue-number links.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct CardFull {
    #[serde(flatten)]
    pub card: Card,
    pub issue: Option<Issue>,
}
