//! Type-checking of `workflow_dispatch` inputs before a workflow runs.
//!
//! A dispatch input is caller-supplied data that a workflow turns into an
//! environment variable. Two properties matter:
//!
//! 1. **Declared only.** An input the workflow did not declare is refused, so a
//!    caller cannot inject `INPUT_*` variables the workflow never mentioned.
//! 2. **Type-correct.** A `boolean` input must be a boolean, a `choice` input
//!    must be one of its `options`, and a `string` input may not contain a NUL.
//!    Refusing here means the job never sees a value the workflow cannot handle.
//!
//! Values are never interpolated into a shell command. They reach the job as
//! environment variables (`INPUT_<NAME>`), so quoting, `$()` and newlines are
//! data, not syntax. The checks below are about honesty of the contract, not
//! about escaping.

use std::collections::{BTreeMap, HashMap};

use crate::ci::workflow::{WorkflowInput, WorkflowInputKind};

/// The environment variable name a dispatch input is exposed under.
///
/// GitHub exposes `inputs.foo-bar` as `INPUT_FOO-BAR`; a hyphen is not a valid
/// shell identifier, so IronForge upper-cases and replaces every
/// non-alphanumeric character with `_`. `inputs.foo-bar` and `inputs.foo_bar`
/// therefore collide, which is reported at dispatch time rather than silently
/// resolved.
pub fn input_env_name(input: &str) -> String {
    let mut name = String::with_capacity(input.len() + 6);
    name.push_str("INPUT_");
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(ch.to_ascii_uppercase());
        } else {
            name.push('_');
        }
    }
    name
}

/// Why a set of inputs was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    /// The workflow does not declare this input.
    Undeclared { name: String, declared: Vec<String> },
    /// A declared, required input was not supplied and has no default.
    Missing { name: String },
    /// The value does not match the declared type.
    WrongType {
        name: String,
        expected: &'static str,
        value: String,
    },
    /// A `choice` value outside its declared `options`.
    NotAChoice {
        name: String,
        value: String,
        options: Vec<String>,
    },
    /// Two inputs map to the same environment variable (`foo-bar` / `foo_bar`).
    EnvNameCollision { first: String, second: String },
}

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Undeclared { name, declared } => {
                if declared.is_empty() {
                    write!(f, "workflow declares no inputs, so '{name}' cannot be set")
                } else {
                    write!(
                        f,
                        "workflow does not declare input '{name}'; declared: {}",
                        declared.join(", ")
                    )
                }
            }
            Self::Missing { name } => write!(f, "input '{name}' is required and has no default"),
            Self::WrongType {
                name,
                expected,
                value,
            } => write!(f, "input '{name}' expects {expected}, got '{value}'"),
            Self::NotAChoice {
                name,
                value,
                options,
            } => write!(
                f,
                "input '{name}' must be one of [{}], got '{value}'",
                options.join(", ")
            ),
            Self::EnvNameCollision { first, second } => write!(
                f,
                "inputs '{first}' and '{second}' map to the same environment variable"
            ),
        }
    }
}

impl std::error::Error for InputError {}

/// Validate caller-supplied values against a workflow's declared inputs.
///
/// Returns the resolved values, with declared defaults filled in, keyed by the
/// input name. An input that was neither supplied nor defaulted and is not
/// required is omitted: an absent variable and an empty one are different, and
/// the workflow declared it optional.
pub fn resolve(
    declared: &[WorkflowInput],
    supplied: &HashMap<String, String>,
) -> Result<BTreeMap<String, String>, InputError> {
    let names: Vec<String> = declared.iter().map(|input| input.name.clone()).collect();
    for name in supplied.keys() {
        if !declared.iter().any(|input| &input.name == name) {
            return Err(InputError::Undeclared {
                name: name.clone(),
                declared: names,
            });
        }
    }

    // Two names that differ only in punctuation become one variable. Refusing
    // is the only honest answer: picking a winner would silently drop a value.
    let mut seen: HashMap<String, &str> = HashMap::new();
    for input in declared {
        let env = crate::ci::workflow_inputs::input_env_name(&input.name);
        if let Some(first) = seen.insert(env, &input.name) {
            return Err(InputError::EnvNameCollision {
                first: first.to_string(),
                second: input.name.clone(),
            });
        }
    }

    let mut resolved = BTreeMap::new();
    for input in declared {
        let value = match supplied.get(&input.name) {
            Some(value) => value.clone(),
            None => match &input.default {
                Some(default) => default.clone(),
                None => {
                    if input.required.unwrap_or(false) {
                        return Err(InputError::Missing {
                            name: input.name.clone(),
                        });
                    }
                    continue;
                }
            },
        };
        check_value(input, &value)?;
        resolved.insert(input.name.clone(), value);
    }
    Ok(resolved)
}

fn check_value(input: &WorkflowInput, value: &str) -> Result<(), InputError> {
    // A NUL byte cannot survive an environment variable on any supported
    // platform, and every other control character only makes a log unreadable.
    if value.chars().any(|ch| ch == '\0') {
        return Err(InputError::WrongType {
            name: input.name.clone(),
            expected: "a value without NUL bytes",
            value: "<contains NUL>".to_string(),
        });
    }
    match input.kind {
        WorkflowInputKind::String => Ok(()),
        WorkflowInputKind::Boolean => {
            if value == "true" || value == "false" {
                Ok(())
            } else {
                Err(InputError::WrongType {
                    name: input.name.clone(),
                    expected: "true or false",
                    value: value.to_string(),
                })
            }
        }
        WorkflowInputKind::Choice => {
            if input.options.iter().any(|option| option == value) {
                Ok(())
            } else {
                Err(InputError::NotAChoice {
                    name: input.name.clone(),
                    value: value.to_string(),
                    options: input.options.clone(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, kind: WorkflowInputKind) -> WorkflowInput {
        WorkflowInput {
            name: name.to_string(),
            kind,
            description: None,
            required: None,
            default: None,
            options: Vec::new(),
        }
    }

    #[test]
    fn undeclared_inputs_are_refused_with_the_declared_names() {
        let declared = vec![input("target", WorkflowInputKind::String)];
        let mut supplied = HashMap::new();
        supplied.insert("nope".to_string(), "x".to_string());
        let error = resolve(&declared, &supplied).unwrap_err();
        assert_eq!(
            error,
            InputError::Undeclared {
                name: "nope".to_string(),
                declared: vec!["target".to_string()],
            }
        );
    }

    #[test]
    fn a_workflow_without_inputs_refuses_every_value() {
        let mut supplied = HashMap::new();
        supplied.insert("anything".to_string(), "1".to_string());
        let error = resolve(&[], &supplied).unwrap_err();
        assert!(error.to_string().contains("declares no inputs"), "{error}");
    }

    #[test]
    fn booleans_must_be_true_or_false() {
        let declared = vec![input("dry_run", WorkflowInputKind::Boolean)];
        for good in ["true", "false"] {
            let mut supplied = HashMap::new();
            supplied.insert("dry_run".to_string(), good.to_string());
            assert!(resolve(&declared, &supplied).is_ok(), "{good}");
        }
        for bad in ["1", "yes", "TRUE", ""] {
            let mut supplied = HashMap::new();
            supplied.insert("dry_run".to_string(), bad.to_string());
            assert!(resolve(&declared, &supplied).is_err(), "{bad}");
        }
    }

    #[test]
    fn choices_are_restricted_to_the_declared_options() {
        let mut declared = vec![input("region", WorkflowInputKind::Choice)];
        declared[0].options = vec!["eu".to_string(), "us".to_string()];
        let mut supplied = HashMap::new();
        supplied.insert("region".to_string(), "us".to_string());
        assert!(resolve(&declared, &supplied).is_ok());
        supplied.insert("region".to_string(), "apac".to_string());
        let error = resolve(&declared, &supplied).unwrap_err();
        assert_eq!(
            error,
            InputError::NotAChoice {
                name: "region".to_string(),
                value: "apac".to_string(),
                options: vec!["eu".to_string(), "us".to_string()],
            }
        );
    }

    #[test]
    fn required_without_default_is_refused_and_defaults_are_filled() {
        let mut required = input("target", WorkflowInputKind::String);
        required.required = Some(true);
        let error = resolve(&[required], &HashMap::new()).unwrap_err();
        assert_eq!(
            error,
            InputError::Missing {
                name: "target".to_string()
            }
        );

        let mut defaulted = input("target", WorkflowInputKind::String);
        defaulted.required = Some(true);
        defaulted.default = Some("staging".to_string());
        let resolved = resolve(&[defaulted], &HashMap::new()).unwrap();
        assert_eq!(resolved["target"], "staging");
    }

    #[test]
    fn optional_without_default_is_omitted_not_empty() {
        let resolved =
            resolve(&[input("note", WorkflowInputKind::String)], &HashMap::new()).unwrap();
        assert!(resolved.is_empty());
    }

    #[test]
    fn names_that_share_an_environment_variable_are_refused() {
        let declared = vec![
            input("foo-bar", WorkflowInputKind::String),
            input("foo_bar", WorkflowInputKind::String),
        ];
        let error = resolve(&declared, &HashMap::new()).unwrap_err();
        assert!(
            matches!(error, InputError::EnvNameCollision { .. }),
            "{error}"
        );
    }

    #[test]
    fn nul_bytes_are_refused_but_shell_metacharacters_are_data() {
        let declared = vec![input("target", WorkflowInputKind::String)];
        let mut supplied = HashMap::new();
        supplied.insert("target".to_string(), "a\0b".to_string());
        assert!(resolve(&declared, &supplied).is_err());

        // The value is passed as an environment variable, so this is a string
        // the workflow reads, not a command the server runs.
        supplied.insert("target".to_string(), "$(rm -rf /); echo hi".to_string());
        let resolved = resolve(&declared, &supplied).unwrap();
        assert_eq!(resolved["target"], "$(rm -rf /); echo hi");
    }
}
