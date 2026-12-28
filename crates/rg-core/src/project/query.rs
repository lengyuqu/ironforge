//! Boolean predicates over already-visible project items.

use std::{collections::HashMap, str::FromStr};

use rg_db::ops::user_ops;
use sea_orm::DatabaseConnection;

use super::{
    filters::SourceFacets,
    planning::{self, ItemPlanning, PlanningNumber},
    ProjectError, ProjectResult, VisibleItem,
};

#[derive(Debug, Clone)]
pub struct ItemQuery(pub Vec<QueryClause>);

/// One AND clause. Archive selection defines the candidate set for this clause.
#[derive(Debug, Clone, Default)]
pub struct QueryClause {
    pub archived: Option<bool>,
    pub predicates: Vec<(bool, ItemPredicate)>,
}

#[derive(Debug, Clone)]
pub enum ItemPredicate {
    Search(String),
    Status(String),
    ObjectType(String),
    Repo(String, String),
    Assignee(String),
    Label(String),
    ObjectState(String),
    Number {
        key: String,
        condition: NumberCondition,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NumberCondition {
    Empty,
    Equal(PlanningNumber),
    Less(PlanningNumber),
    AtMost(PlanningNumber),
    Greater(PlanningNumber),
    AtLeast(PlanningNumber),
    Between(PlanningNumber, PlanningNumber),
}

impl FromStr for NumberCondition {
    type Err = &'static str;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        for (operator, make_condition) in [
            (">=", Self::AtLeast as fn(_) -> _),
            ("<=", Self::AtMost),
            (">", Self::Greater),
            ("<", Self::Less),
            ("=", Self::Equal),
        ] {
            if let Some(value) = raw.strip_prefix(operator) {
                return Ok(make_condition(value.parse()?));
            }
        }
        if let Some((lower, upper)) = raw.split_once("..") {
            let lower = lower.parse()?;
            let upper = upper.parse()?;
            if lower > upper {
                return Err("numeric range bounds must be in ascending order");
            }
            return Ok(Self::Between(lower, upper));
        }
        if raw == "empty" {
            Ok(Self::Empty)
        } else {
            Ok(Self::Equal(raw.parse()?))
        }
    }
}

impl NumberCondition {
    fn matches(&self, raw: Option<&str>) -> bool {
        if *self == Self::Empty {
            return raw.is_none();
        }
        raw.and_then(|value| value.parse::<PlanningNumber>().ok())
            .is_some_and(|number| match *self {
                Self::Equal(value) => number == value,
                Self::Less(value) => number < value,
                Self::AtMost(value) => number <= value,
                Self::Greater(value) => number > value,
                Self::AtLeast(value) => number >= value,
                Self::Between(lower, upper) => (lower..=upper).contains(&number),
                Self::Empty => false,
            })
    }
}

impl ItemQuery {
    fn predicates(&self) -> impl Iterator<Item = &ItemPredicate> {
        self.0
            .iter()
            .flat_map(|clause| clause.predicates.iter().map(|(_, predicate)| predicate))
    }

    pub(super) fn includes_archive(&self, archived: bool) -> bool {
        self.0
            .iter()
            .any(|clause| clause.archived.is_none_or(|value| value == archived))
    }

    pub(super) fn needs_planning(&self) -> bool {
        self.predicates().any(|predicate| {
            matches!(
                predicate,
                ItemPredicate::Search(_) | ItemPredicate::Number { .. }
            )
        })
    }

    pub(super) fn needs_assignees(&self) -> bool {
        self.predicates()
            .any(|predicate| matches!(predicate, ItemPredicate::Assignee(_)))
    }

    pub(super) fn needs_labels(&self) -> bool {
        self.predicates()
            .any(|predicate| matches!(predicate, ItemPredicate::Label(_)))
    }

    pub(super) async fn prepare(
        &self,
        db: &DatabaseConnection,
        project_id: i64,
        actor_id: i64,
    ) -> ProjectResult<PreparedQuery<'_>> {
        let mut assignees = HashMap::new();
        let fields = if self
            .predicates()
            .any(|predicate| matches!(predicate, ItemPredicate::Number { .. }))
        {
            planning::fields_in(db, project_id).await?
        } else {
            Vec::new()
        };
        for predicate in self.predicates() {
            match predicate {
                ItemPredicate::Assignee(name) => {
                    if let std::collections::hash_map::Entry::Vacant(slot) =
                        assignees.entry(name.as_str())
                    {
                        slot.insert(resolve_assignee(db, actor_id, name).await?);
                    }
                }
                ItemPredicate::Number { key, .. } => {
                    planning::field_key(key)?;
                    if !fields
                        .iter()
                        .any(|field| field.key == *key && field.kind == "number")
                    {
                        return Err(ProjectError::InvalidInput(format!(
                            "project field '{key}' must be an existing number field"
                        )));
                    }
                }
                _ => {}
            }
        }
        Ok(PreparedQuery {
            query: self,
            assignees,
        })
    }
}

pub(super) async fn resolve_assignee(
    db: &DatabaseConnection,
    actor_id: i64,
    name: &str,
) -> ProjectResult<Option<i64>> {
    if name == "@me" {
        return Ok(Some(actor_id));
    }
    Ok(user_ops::find_by_username(db, name)
        .await
        .map_err(ProjectError::Internal)?
        .map(|user| user.id))
}

pub(super) struct PreparedQuery<'a> {
    query: &'a ItemQuery,
    assignees: HashMap<&'a str, Option<i64>>,
}

impl PreparedQuery<'_> {
    pub(super) fn matches(
        &self,
        entry: &VisibleItem,
        planning: Option<&ItemPlanning>,
        source: Option<&SourceFacets>,
    ) -> bool {
        self.query.0.iter().any(|clause| {
            clause
                .archived
                .is_none_or(|value| value == entry.item.archived)
                && clause.predicates.iter().all(|(negated, predicate)| {
                    let matched = match predicate {
                        ItemPredicate::Search(needle) => search_matches(entry, planning, needle),
                        ItemPredicate::Status(status) => entry.item.status == *status,
                        ItemPredicate::ObjectType(kind) => entry.item.object_type == *kind,
                        ItemPredicate::Repo(owner, name) => {
                            entry.repo.owner == *owner && entry.repo.name == *name
                        }
                        ItemPredicate::Assignee(name) => self.assignees[name.as_str()]
                            .is_some_and(|id| source.is_some_and(|facets| facets.assigned_to(id))),
                        ItemPredicate::Label(label) => {
                            source.is_some_and(|facets| facets.has_label(label))
                        }
                        ItemPredicate::ObjectState(state) => entry.object_state == *state,
                        ItemPredicate::Number { key, condition } => {
                            let raw = planning
                                .and_then(|data| data.field_values.get(key))
                                .map(String::as_str);
                            condition.matches(raw)
                        }
                    };
                    matched != *negated
                })
        })
    }
}

pub(super) fn search_matches(
    entry: &VisibleItem,
    planning: Option<&ItemPlanning>,
    needle: &str,
) -> bool {
    let contains = |text: &str| text.to_lowercase().contains(needle);
    contains(&entry.object_title)
        || entry.item.note.as_deref().is_some_and(contains)
        || planning.is_some_and(|data| data.field_values.values().any(|value| contains(value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_numbers_and_distinguishes_empty_from_zero() {
        for (condition, value, expected) in [
            ("empty", None, true),
            ("empty", Some("0"), false),
            ("<=0", None, false),
            ("-0.00", Some("0"), true),
            ("=2", Some("2.0"), true),
            ("<2", Some("2"), false),
            ("<=2", Some("2"), true),
            (">2", Some("10"), true),
            (">=2", Some("2"), true),
            ("-2.5..0", Some("-2.5"), true),
            ("-2.5..0", Some("0"), true),
            ("-2.5..0", Some("0.000000001"), false),
            (
                ">999999999999999999.999999998",
                Some("999999999999999999.999999999"),
                true,
            ),
        ] {
            assert_eq!(
                condition.parse::<NumberCondition>().unwrap().matches(value),
                expected
            );
        }
        for invalid in ["..", "1..", "..2", "2..1", "1..2..3", ">=empty", "<", "1e1"] {
            assert!(invalid.parse::<NumberCondition>().is_err(), "{invalid}");
        }
    }
}
