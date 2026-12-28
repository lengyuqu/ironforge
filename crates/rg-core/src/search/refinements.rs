//! Additional structured search predicates shared by query parameters and CLI qualifiers.

use chrono::NaiveDate;

use super::filters::{invalid, parse_bool, set_once, Kind, SearchError, StarRange};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectFilter {
    Id(i64),
    NoneVisible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchField {
    Title,
    Body,
    Comments,
}

/// An inclusive range of UTC calendar days.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Days {
    pub from: Option<NaiveDate>,
    pub through: Option<NaiveDate>,
}

impl Days {
    pub fn parse(raw: &str) -> Result<Self, SearchError> {
        let day = |s: &str| {
            let s = s.trim();
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .filter(|date| (1..=9999).contains(&chrono::Datelike::year(date)))
                .filter(|date| date.format("%Y-%m-%d").to_string() == s)
                .ok_or_else(|| invalid("dates must use YYYY-MM-DD"))
        };
        let raw = raw.trim();
        let (from, through) = if let Some((a, b)) = raw.split_once("..") {
            (
                (!a.is_empty()).then(|| day(a)).transpose()?,
                (!b.is_empty()).then(|| day(b)).transpose()?,
            )
        } else if let Some(s) = raw.strip_prefix(">=") {
            (Some(day(s)?), None)
        } else if let Some(s) = raw.strip_prefix("<=") {
            (None, Some(day(s)?))
        } else if let Some(s) = raw.strip_prefix('>') {
            (day(s)?.succ_opt(), None)
        } else if let Some(s) = raw.strip_prefix('<') {
            (None, day(s)?.pred_opt())
        } else {
            let date = day(raw)?;
            (Some(date), Some(date))
        };
        if (from.is_none() && through.is_none())
            || matches!((from, through), (Some(a), Some(b)) if a > b)
            || from
                .into_iter()
                .chain(through)
                .any(|d| !(1..=9999).contains(&chrono::Datelike::year(&d)))
        {
            return Err(invalid("empty date range"));
        }
        Ok(Self { from, through })
    }

    pub fn contains(&self, date: NaiveDate) -> bool {
        self.from.is_none_or(|bound| date >= bound)
            && self.through.is_none_or(|bound| date <= bound)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Refinements {
    pub project: Option<ProjectFilter>,
    pub locked: Option<bool>,
    pub commenter: Option<String>,
    pub comments: Option<StarRange>,
    pub interactions: Option<StarRange>,
    pub reactions: Option<StarRange>,
    pub team_mentions: Option<super::filters::RepoSelector>,
    pub closed: Option<Days>,
    pub match_fields: Option<Vec<MatchField>>,
    pub license: Option<String>,
    pub forks: Option<StarRange>,
    pub topics: Option<StarRange>,
    pub size: Option<StarRange>,
    pub hash: Option<String>,
    pub tree: Option<String>,
    pub author_name: Option<String>,
    pub committer_name: Option<String>,
    pub committer_email: Option<String>,
    pub author_email: Option<String>,
    pub committer: Option<String>,
    pub author_date: Option<Days>,
    pub committer_date: Option<Days>,
    pub parent: Option<String>,
    pub merge: Option<bool>,
}

impl Refinements {
    /// Apply an explicitly named value without re-tokenizing embedded whitespace.
    pub fn apply(&mut self, kind: Kind, key: &str, value: &str) -> Result<bool, SearchError> {
        let key = key.replace('_', "-");
        let value = value.trim();
        let item = kind.has_state();
        let repo = kind == Kind::Repos;
        let commit = kind == Kind::Commits;
        let string = || {
            if value.is_empty() || value.len() > 255 || value.chars().any(char::is_control) {
                return Err(invalid(format!("{key} requires a value of 1-255 bytes")));
            }
            Ok(value.to_owned())
        };
        match key.as_str() {
            "project" if item => {
                let id = value
                    .strip_prefix("id:")
                    .unwrap_or(value)
                    .parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .ok_or_else(|| invalid("project must be a positive stable ID"))?;
                set_once(&mut self.project, ProjectFilter::Id(id), &key)?;
            }
            "no-project" if item => {
                if !parse_bool(value, &key)? {
                    return Err(invalid("no-project requires true"));
                }
                set_once(&mut self.project, ProjectFilter::NoneVisible, &key)?;
            }
            "locked" if item => set_once(&mut self.locked, parse_bool(value, &key)?, &key)?,
            "commenter" if item => set_once(&mut self.commenter, string()?, &key)?,
            "comments" if item => set_once(
                &mut self.comments,
                StarRange::parse_named(value, &key)?,
                &key,
            )?,
            "team-mentions" | "team-mention" if item => {
                let name = value.strip_prefix('@').unwrap_or(value);
                let mut team = super::filters::RepoSelector::parse(name)?;
                team.owner.make_ascii_lowercase();
                team.name.make_ascii_lowercase();
                set_once(&mut self.team_mentions, team, "team-mentions")?;
            }
            "interactions" | "reactions" if kind == Kind::Issues => {
                let range = StarRange::parse_named(value, &key)?;
                if key == "interactions" {
                    set_once(&mut self.interactions, range, &key)?;
                } else {
                    set_once(&mut self.reactions, range, &key)?;
                }
            }
            "interactions" | "reactions" if kind == Kind::Pulls => {
                return Err(invalid(format!(
                    "{key} requires issue reaction data; pull request reactions are unavailable"
                )));
            }
            "closed" if item => set_once(&mut self.closed, Days::parse(value)?, &key)?,
            "match" if item => {
                let mut fields = value
                    .split(',')
                    .map(|field| match field.trim() {
                        "title" => Ok(MatchField::Title),
                        "body" => Ok(MatchField::Body),
                        "comments" => Ok(MatchField::Comments),
                        _ => Err(invalid("match accepts title, body and comments")),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                fields.sort_unstable();
                fields.dedup();
                set_once(&mut self.match_fields, fields, &key)?;
            }
            "license" if repo => {
                let license = string()?.to_ascii_lowercase();
                set_once(&mut self.license, license, &key)?;
            }
            "forks" if repo => {
                set_once(&mut self.forks, StarRange::parse_named(value, &key)?, &key)?
            }
            "topics" if repo => {
                set_once(&mut self.topics, StarRange::parse_named(value, &key)?, &key)?
            }
            "size" if repo => set_once(&mut self.size, StarRange::parse_named(value, &key)?, &key)?,
            "author-name" if commit => set_once(&mut self.author_name, string()?, &key)?,
            "committer-name" if commit => set_once(&mut self.committer_name, string()?, &key)?,
            "committer-email" if commit => set_once(&mut self.committer_email, string()?, &key)?,
            "author-email" if commit => set_once(&mut self.author_email, string()?, &key)?,
            "committer" if commit => set_once(&mut self.committer, string()?, &key)?,
            "author-date" if commit => set_once(&mut self.author_date, Days::parse(value)?, &key)?,
            "committer-date" if commit => {
                set_once(&mut self.committer_date, Days::parse(value)?, &key)?
            }
            "hash" | "tree" | "parent" if commit => {
                let sha = value.to_ascii_lowercase();
                if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return Err(invalid(format!("{key} requires a full SHA")));
                }
                let target = match key.as_str() {
                    "hash" => &mut self.hash,
                    "tree" => &mut self.tree,
                    _ => &mut self.parent,
                };
                set_once(target, sha, &key)?;
            }
            "merge" if commit => set_once(&mut self.merge, parse_bool(value, &key)?, &key)?,
            "project" | "no-project" | "locked" | "commenter" | "comments" | "closed" | "match"
            | "team-mentions" | "team-mention" | "interactions" | "reactions" | "license"
            | "forks" | "topics" | "size" | "author-email" | "committer" | "author-date"
            | "hash" | "tree" | "author-name" | "committer-name" | "committer-email"
            | "committer-date" | "parent" | "merge" => {
                return Err(invalid(format!(
                    "{key} does not filter {} search",
                    kind.result_type()
                )));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn applied(&self) -> Vec<&'static str> {
        [
            (
                "project",
                matches!(self.project, Some(ProjectFilter::Id(_))),
            ),
            (
                "no_project",
                self.project == Some(ProjectFilter::NoneVisible),
            ),
            ("locked", self.locked.is_some()),
            ("commenter", self.commenter.is_some()),
            ("comments", self.comments.is_some()),
            ("interactions", self.interactions.is_some()),
            ("reactions", self.reactions.is_some()),
            ("team_mentions", self.team_mentions.is_some()),
            ("closed", self.closed.is_some()),
            ("match", self.match_fields.is_some()),
            ("license", self.license.is_some()),
            ("forks", self.forks.is_some()),
            ("topics", self.topics.is_some()),
            ("size", self.size.is_some()),
            ("hash", self.hash.is_some()),
            ("tree", self.tree.is_some()),
            ("author_name", self.author_name.is_some()),
            ("committer_name", self.committer_name.is_some()),
            ("committer_email", self.committer_email.is_some()),
            ("author_email", self.author_email.is_some()),
            ("committer", self.committer.is_some()),
            ("author_date", self.author_date.is_some()),
            ("committer_date", self.committer_date.is_some()),
            ("parent", self.parent.is_some()),
            ("merge", self.merge.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, applied)| applied.then_some(key))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_days_include_entire_boundary_and_reject_inverted_ranges() {
        let date = |s| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert!(Days::parse("2026-12-24..2026-12-25")
            .unwrap()
            .contains(date("2026-12-25")));
        assert!(!Days::parse(">2026-12-25")
            .unwrap()
            .contains(date("2026-12-25")));
        assert!(Days::parse(">2026-12-25")
            .unwrap()
            .contains(date("2026-12-26")));
        assert!(!Days::parse("<2026-12-25")
            .unwrap()
            .contains(date("2026-12-25")));
        assert!(Days::parse("2026-12-25..2026-12-24").is_err());
    }
}
