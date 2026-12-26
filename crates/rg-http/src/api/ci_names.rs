//! Shared validation for CI setting names (secrets and variables).
//!
//! Both are injected as process environment variables, so a name must be a
//! portable environment identifier and must not shadow a variable the runner
//! sets itself.

pub(crate) use rg_core::ci::scopes::{valid_ci_name, OUTPUT_ENV_PREFIX, RESERVED};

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
