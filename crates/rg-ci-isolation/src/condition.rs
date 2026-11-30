//! Parser and evaluator for the supported CI `if` expressions.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Bool(bool),
    String(String),
}
impl Value {
    fn truthy(&self) -> bool {
        match self {
            Self::Bool(value) => *value,
            Self::String(value) => !value.is_empty(),
        }
    }
    fn text(&self) -> String {
        match self {
            Self::Bool(value) => value.to_string(),
            Self::String(value) => value.clone(),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    String(String),
    Bool(bool),
    Eq,
    Ne,
    And,
    Or,
    Not,
    LParen,
    RParen,
    Comma,
    End,
}

/// Does the condition call `<name>(`?
///
/// Token-based rather than a substring scan: `contains(env.NOTE, 'failure')`
/// mentions the word inside a string literal, and treating that as a call would
/// change how the job is scheduled.
pub fn mentions_function(input: &str, name: &str) -> bool {
    let Ok(expression) = unwrap_expression(input) else {
        return false;
    };
    let Ok(tokens) = tokenize(expression) else {
        return false;
    };
    tokens.windows(2).any(|pair| {
        matches!(&pair[0], Token::Ident(identifier) if identifier.eq_ignore_ascii_case(name))
            && pair[1] == Token::LParen
    })
}

pub fn validate_condition(input: &str) -> Result<()> {
    parse(input).map(|_| ())
}

/// Parse an output reference. The shape is validated before generating any
/// shell words or environment variable names from it.
pub fn output_reference(name: &str) -> Option<(&str, &str, &str)> {
    let (kind, rest) = name.split_once('.')?;
    let (handle, output) = rest.split_once(".outputs.")?;
    (matches!(kind, "steps" | "needs")
        && !handle.is_empty()
        && handle
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        && valid_context_key(output))
    .then_some((kind, handle, output))
}

pub fn output_env(name: &str) -> String {
    use std::fmt::Write;
    let mut variable = String::from(OUTPUT_ENV_PREFIX);
    for byte in name.bytes() {
        write!(variable, "{byte:02X}").expect("writing to String cannot fail");
    }
    variable
}

pub const OUTPUT_ENV_PREFIX: &str = "IRONFORGE_CI_OUTPUT_";

/// The default success gate applies unless the author supplied a status test.
pub fn has_status_check(input: &str) -> bool {
    ["always", "success", "failure"]
        .iter()
        .any(|name| mentions_function(input, name))
}

pub fn needs_runtime(input: &str) -> bool {
    has_status_check(input)
        || unwrap_expression(input)
            .and_then(tokenize)
            .is_ok_and(|tokens| {
                tokens.iter().any(
                    |token| matches!(token, Token::Ident(name) if output_reference(name).is_some()),
                )
            })
}

pub fn evaluate_condition(input: &str, context: &HashMap<String, String>) -> Result<bool> {
    evaluate_with_status(input, context, true, false)
}

pub fn evaluate_with_status(
    input: &str,
    context: &HashMap<String, String>,
    success: bool,
    failure: bool,
) -> Result<bool> {
    Ok(parse(input)?.evaluate(context, success, failure).truthy())
}

fn valid_context_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn parse(input: &str) -> Result<Expression> {
    let expression = unwrap_expression(input)?;
    let tokens = tokenize(expression)?;
    let mut parser = Parser {
        tokens,
        position: 0,
    };
    let result = parser.parse_or()?;
    if parser.peek() != &Token::End {
        bail!("unexpected token after condition expression");
    }
    Ok(result)
}

fn unwrap_expression(input: &str) -> Result<&str> {
    let value = input.trim();
    if let Some(inner) = value.strip_prefix("${{") {
        return inner
            .strip_suffix("}}")
            .map(str::trim)
            .context("condition is missing closing '}}'");
    }
    Ok(value)
}

fn tokenize(input: &str) -> Result<Vec<Token>> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            ch if ch.is_whitespace() => i += 1,
            '(' => {
                out.push(Token::LParen);
                i += 1;
            }
            ')' => {
                out.push(Token::RParen);
                i += 1;
            }
            ',' => {
                out.push(Token::Comma);
                i += 1;
            }
            '!' if chars.get(i + 1) == Some(&'=') => {
                out.push(Token::Ne);
                i += 2;
            }
            '!' => {
                out.push(Token::Not);
                i += 1;
            }
            '=' if chars.get(i + 1) == Some(&'=') => {
                out.push(Token::Eq);
                i += 2;
            }
            '&' if chars.get(i + 1) == Some(&'&') => {
                out.push(Token::And);
                i += 2;
            }
            '|' if chars.get(i + 1) == Some(&'|') => {
                out.push(Token::Or);
                i += 2;
            }
            quote @ ('\'' | '"') => {
                i += 1;
                let mut value = String::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if chars[i] == '\\' {
                        i += 1;
                        if i >= chars.len() {
                            bail!("unterminated escape in condition string");
                        }
                    }
                    value.push(chars[i]);
                    i += 1;
                }
                if !closed {
                    bail!("unterminated condition string");
                }
                out.push(Token::String(value));
            }
            ch if ch.is_ascii_alphanumeric() || ch == '_' => {
                let start = i;
                i += 1;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '.' | '-'))
                {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                match ident.as_str() {
                    "true" => out.push(Token::Bool(true)),
                    "false" => out.push(Token::Bool(false)),
                    _ => out.push(Token::Ident(ident)),
                }
            }
            ch => bail!("unsupported character '{ch}' in condition"),
        }
    }
    out.push(Token::End);
    Ok(out)
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
}
impl Parser {
    fn peek(&self) -> &Token {
        self.tokens.get(self.position).unwrap_or(&Token::End)
    }
    fn take(&mut self) -> Token {
        let token = self.peek().clone();
        self.position += 1;
        token
    }
    fn parse_or(&mut self) -> Result<Expression> {
        let mut left = self.parse_and()?;
        while self.peek() == &Token::Or {
            self.take();
            let right = self.parse_and()?;
            left = Expression::binary(Operation::Or, left, right);
        }
        Ok(left)
    }
    fn parse_and(&mut self) -> Result<Expression> {
        let mut left = self.parse_equality()?;
        while self.peek() == &Token::And {
            self.take();
            let right = self.parse_equality()?;
            left = Expression::binary(Operation::And, left, right);
        }
        Ok(left)
    }
    fn parse_equality(&mut self) -> Result<Expression> {
        let left = self.parse_unary()?;
        match self.peek() {
            Token::Eq => {
                self.take();
                let right = self.parse_unary()?;
                Ok(Expression::binary(Operation::Eq, left, right))
            }
            Token::Ne => {
                self.take();
                let right = self.parse_unary()?;
                Ok(Expression::binary(Operation::Ne, left, right))
            }
            _ => Ok(left),
        }
    }
    fn parse_unary(&mut self) -> Result<Expression> {
        if self.peek() == &Token::Not {
            self.take();
            return Ok(Expression::Not(Box::new(self.parse_unary()?)));
        }
        self.parse_primary()
    }
    fn parse_primary(&mut self) -> Result<Expression> {
        match self.take() {
            Token::Bool(value) => Ok(Expression::Literal(Value::Bool(value))),
            Token::String(value) => Ok(Expression::Literal(Value::String(value))),
            Token::LParen => {
                let value = self.parse_or()?;
                if self.take() != Token::RParen {
                    bail!("condition is missing ')'");
                }
                Ok(value)
            }
            Token::Ident(name) if self.peek() == &Token::LParen => self.parse_function(&name),
            Token::Ident(name)
                if matches!(
                    name.as_str(),
                    "github.ref" | "github.ref_name" | "github.event_name" | "github.sha"
                ) || name.strip_prefix("env.").is_some_and(valid_context_key)
                    || name.strip_prefix("matrix.").is_some_and(valid_context_key)
                    || output_reference(&name).is_some() =>
            {
                Ok(Expression::Context(name))
            }
            Token::Ident(name) => bail!("unsupported condition context '{name}'"),
            token => bail!("unexpected token in condition: {token:?}"),
        }
    }
    fn parse_function(&mut self, name: &str) -> Result<Expression> {
        self.take();
        let lower = name.to_ascii_lowercase();
        if matches!(lower.as_str(), "always" | "success" | "failure") {
            if self.take() != Token::RParen {
                bail!("{name}() does not accept arguments");
            }
            return Ok(match lower.as_str() {
                "always" => Expression::Literal(Value::Bool(true)),
                "success" => Expression::Success,
                _ => Expression::Failure,
            });
        }
        let operation = match lower.as_str() {
            "startswith" => Operation::StartsWith,
            "endswith" => Operation::EndsWith,
            "contains" => Operation::Contains,
            _ => bail!("unsupported condition function '{name}'"),
        };
        let left = self.parse_or()?;
        if self.take() != Token::Comma {
            bail!("{name}() requires two arguments");
        }
        let right = self.parse_or()?;
        if self.take() != Token::RParen {
            bail!("{name}() requires two arguments");
        }
        Ok(Expression::binary(operation, left, right))
    }
}

#[derive(Clone, Copy)]
enum Operation {
    And,
    Or,
    Eq,
    Ne,
    StartsWith,
    EndsWith,
    Contains,
}

enum Expression {
    Literal(Value),
    Context(String),
    Success,
    Failure,
    Not(Box<Expression>),
    Binary(Operation, Box<Expression>, Box<Expression>),
}

impl Expression {
    fn binary(op: Operation, left: Self, right: Self) -> Self {
        Self::Binary(op, Box::new(left), Box::new(right))
    }

    fn evaluate(&self, context: &HashMap<String, String>, success: bool, failure: bool) -> Value {
        match self {
            Self::Literal(value) => value.clone(),
            Self::Context(name) => Value::String(context.get(name).cloned().unwrap_or_default()),
            Self::Success => Value::Bool(success),
            Self::Failure => Value::Bool(failure),
            Self::Not(inner) => Value::Bool(!inner.evaluate(context, success, failure).truthy()),
            Self::Binary(op, left, right) => {
                let left = left.evaluate(context, success, failure);
                let right = right.evaluate(context, success, failure);
                Value::Bool(match op {
                    Operation::And => left.truthy() && right.truthy(),
                    Operation::Or => left.truthy() || right.truthy(),
                    Operation::Eq => left.text() == right.text(),
                    Operation::Ne => left.text() != right.text(),
                    Operation::StartsWith => left.text().starts_with(&right.text()),
                    Operation::EndsWith => left.text().ends_with(&right.text()),
                    Operation::Contains => left.text().contains(&right.text()),
                })
            }
        }
    }

    fn shell_test(&self, context_word: &mut impl FnMut(&str) -> String) -> String {
        match self {
            Self::Literal(Value::Bool(value)) => value.to_string(),
            Self::Literal(_) | Self::Context(_) => {
                format!("[ -n {} ]", self.shell_word(context_word))
            }
            Self::Success => "[ \"$ironforge_job_status\" -eq 0 ]".into(),
            Self::Failure => "[ \"$ironforge_job_status\" -ne 0 ]".into(),
            Self::Not(inner) => format!("! {{ {}; }}", inner.shell_test(context_word)),
            Self::Binary(op @ (Operation::And | Operation::Or), left, right) => {
                let join = if matches!(op, Operation::And) {
                    "&&"
                } else {
                    "||"
                };
                format!(
                    "{{ {}; }} {join} {{ {}; }}",
                    left.shell_test(context_word),
                    right.shell_test(context_word),
                )
            }
            Self::Binary(op, left, right) => {
                let left = left.shell_word(context_word);
                let right = right.shell_word(context_word);
                match op {
                    Operation::Eq => format!("[ {left} = {right} ]"),
                    Operation::Ne => format!("[ {left} != {right} ]"),
                    Operation::StartsWith => {
                        format!("case {left} in {right}*) true;; *) false;; esac")
                    }
                    Operation::EndsWith => {
                        format!("case {left} in *{right}) true;; *) false;; esac")
                    }
                    Operation::Contains => {
                        format!("case {left} in *{right}*) true;; *) false;; esac")
                    }
                    Operation::And | Operation::Or => unreachable!(),
                }
            }
        }
    }

    fn shell_word(&self, context_word: &mut impl FnMut(&str) -> String) -> String {
        match self {
            Self::Literal(value) => shell_quote(&value.text()),
            Self::Context(name) => context_word(name),
            _ => format!(
                "\"$(if {}; then printf '%s' true; else printf '%s' false; fi)\"",
                self.shell_test(context_word)
            ),
        }
    }
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Generate a shell test from the parsed grammar. The caller supplies
/// already-quoted shell words for context values.
pub fn compile_shell_test(
    input: &str,
    mut context_word: impl FnMut(&str) -> String,
) -> Result<String> {
    Ok(parse(input)?.shell_test(&mut context_word))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn evaluates_boolean_context_and_string_functions() {
        let context = HashMap::from([
            ("github.ref".into(), "refs/heads/main".into()),
            ("env.DEPLOY".into(), "yes".into()),
        ]);
        assert!(evaluate_condition(
            "github.ref == 'refs/heads/main' && env.DEPLOY == 'yes'",
            &context
        )
        .unwrap());
        assert!(evaluate_condition(
            "${{ startsWith(github.ref, 'refs/heads/') && !false }}",
            &context
        )
        .unwrap());
        assert!(!evaluate_condition("contains(github.ref, 'tags') || false", &context).unwrap());
    }
    /// A workflow that branches on an output is valid, and an output that does
    /// not exist reads as empty — GitHub's semantics, and the reason this had
    /// to stop being an error: rejecting the syntax made every such workflow
    /// fail to parse at all.
    #[test]
    fn step_and_job_outputs_are_accepted_and_default_to_empty() {
        assert!(validate_condition("needs.build.outputs.digest != ''").is_ok());
        assert!(validate_condition("steps.pack.outputs.sha == 'abc'").is_ok());

        let empty = HashMap::new();
        assert!(!evaluate_condition("needs.build.outputs.digest != ''", &empty).unwrap());
        assert!(evaluate_condition("needs.build.outputs.digest == ''", &empty).unwrap());

        let mut context = HashMap::new();
        context.insert(
            "needs.build.outputs.digest".to_string(),
            "sha256:abc".to_string(),
        );
        assert!(evaluate_condition("needs.build.outputs.digest != ''", &context).unwrap());
        assert!(evaluate_condition(
            "steps.pack.outputs.sha == 'abc'",
            &HashMap::from([("steps.pack.outputs.sha".to_string(), "abc".to_string())])
        )
        .unwrap());
    }

    /// `always()` is accepted and evaluates to "run": at creation time nothing
    /// has failed, and the difference from `success()` lives in the scheduling
    /// rules, not here.
    #[test]
    fn always_is_accepted_and_means_run() {
        assert!(validate_condition("always()").is_ok());
        assert!(evaluate_condition("always()", &HashMap::new()).unwrap());
        // Combined with a real context entry, as the pipeline provides it.
        let context = HashMap::from([("github.ref".to_string(), "refs/heads/main".to_string())]);
        assert!(evaluate_condition("always() && github.ref != ''", &context).unwrap());
        // Still not a general escape hatch: the other runtime functions are
        // refused until their scheduling semantics exist.
        assert!(validate_condition("cancelled()").is_err());
        assert!(validate_condition("always").is_err());
    }

    /// `failure()` is valid and evaluates to false at creation time — nothing
    /// has failed yet. The job is kept pending by the scheduler, not skipped.
    #[test]
    fn failure_is_accepted_and_false_at_creation() {
        assert!(validate_condition("failure()").is_ok());
        assert!(!evaluate_condition("failure()", &HashMap::new()).unwrap());
        let context = HashMap::from([("github.ref".to_string(), "refs/heads/main".to_string())]);
        assert!(!evaluate_condition("failure() && github.ref != ''", &context).unwrap());
        // `cancelled()` still has no meaning in this engine: cancelling stops
        // everything, so there is no moment in which such a job could start.
        assert!(validate_condition("cancelled()").is_err());
    }

    /// The scan behind the scheduling decision must not be fooled by a string
    /// literal or a longer identifier.
    #[test]
    fn mentions_function_looks_at_calls_not_words() {
        assert!(mentions_function("failure()", "failure"));
        assert!(mentions_function("${{ failure() }}", "failure"));
        assert!(mentions_function("success() || failure()", "failure"));
        assert!(
            mentions_function("Failure()", "failure"),
            "case-insensitive"
        );

        assert!(!mentions_function(
            "contains(env.NOTE, 'failure')",
            "failure"
        ));
        assert!(!mentions_function("env.failure == 'x'", "failure"));
        assert!(!mentions_function("failure_status()", "failure"));
        assert!(!mentions_function("success()", "failure"));
    }

    /// Shape-checked, not prefix-checked: `steps.pack` is not a context this
    /// engine provides, and treating a typo as "empty" would hide the mistake.
    #[test]
    fn a_bare_step_or_need_reference_is_still_rejected() {
        assert!(validate_condition("steps.pack == 'x'").is_err());
        assert!(validate_condition("needs.build.outputs == 'x'").is_err());
        assert!(validate_condition("needs.build.inputs.x == 'x'").is_err());
    }

    #[test]
    fn rejects_unknown_context_functions_and_syntax() {
        assert!(validate_condition("secrets.TOKEN == 'x'").is_err());
        assert!(validate_condition("hashFiles('**')").is_err());
        assert!(validate_condition("github.ref ==").is_err());
    }
}
