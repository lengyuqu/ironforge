//! Shared discussion reasons and optimistic version checks.

use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LockReason {
    OffTopic,
    TooHeated,
    Resolved,
    Spam,
}

impl LockReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OffTopic => "off-topic",
            Self::TooHeated => "too-heated",
            Self::Resolved => "resolved",
            Self::Spam => "spam",
        }
    }
}

pub(crate) fn check_version(
    current: &impl Serialize,
    version: DateTime<Utc>,
    expected: &serde_json::Value,
) -> CoreResult<()> {
    let value = serde_json::to_value(current).map_err(|error| {
        CoreError::internal(format!("cannot serialize current discussion: {error}"))
    })?;
    let expected = expected
        .as_object()
        .ok_or_else(|| CoreError::invalid_input("expected_snapshot must be an object"))?;
    if value["updated_at"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .is_some_and(|timestamp| timestamp.with_timezone(&Utc) == version)
        && value.as_object().is_some_and(|current| {
            current
                .iter()
                .all(|(key, value)| expected.get(key) == Some(value))
        })
    {
        return Ok(());
    }
    Err(CoreError::coded(
        409,
        "VERSION_CONFLICT",
        "discussion changed; reload and retry",
    ))
}
