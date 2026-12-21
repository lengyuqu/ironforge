//! Shared validation for CI setting names (secrets and variables).
//!
//! Both are injected as process environment variables, so a name must be a
//! portable environment identifier and must not shadow a variable the runner
//! sets itself.

/// Reserved environment variables owned by the runner / CI job context.
pub(crate) const RESERVED: &[&str] = &[
    "CI",
    "IRONFORGE",
    "CI_PIPELINE_ID",
    "CI_COMMIT_SHA",
    "CI_SHA",
    "CI_REF",
    "CI_EVENT",
    "CI_JOB_TOKEN",
    "CI_OIDC_TOKEN_URL",
    "HOME",
    "PATH",
];

/// Per-step output binding prefix owned by the runner.
pub(crate) const OUTPUT_ENV_PREFIX: &str = "IRONFORGE_CI_OUTPUT_";

/// A valid secret or variable name: 1-100 bytes, `[A-Z_][A-Z0-9_]*`, not a
/// reserved runner variable or an internal output binding.
pub(crate) fn valid_ci_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('_' | 'A'..='Z'))
        && chars.all(|ch| matches!(ch, '_' | 'A'..='Z' | '0'..='9'))
        && name.len() <= 100
        && !name.starts_with(OUTPUT_ENV_PREFIX)
        && !RESERVED.contains(&name)
}

/// Whether a name may be injected into a job environment; the same rule the
/// runner applies before inserting variables and secrets.
pub(crate) fn injectable_ci_name(name: &str) -> bool {
    valid_ci_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names_and_reserved_prefix() {
        assert!(valid_ci_name("DEPLOY_TOKEN_2"));
        assert!(valid_ci_name("_PRIVATE"));
        assert!(!valid_ci_name("deploy_token"));
        assert!(!valid_ci_name("2TOKEN"));
        assert!(!valid_ci_name("BAD-NAME"));
        assert!(!valid_ci_name("CI_JOB_TOKEN"));
        assert!(!valid_ci_name("PATH"));
        assert!(!valid_ci_name("IRONFORGE_CI_OUTPUT_STEP"));
        assert!(!valid_ci_name(&"A".repeat(101)));
    }
}
