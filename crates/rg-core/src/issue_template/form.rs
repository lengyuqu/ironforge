use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write as _,
    path::Path,
};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

use super::{
    decode_template_content, verified_branch_ref, yaml_string_list, FrontMatter, IssueTemplate,
    ISSUE_TEMPLATE_DIRS,
};

const MAX_FIELDS: usize = 64;
const MAX_OPTIONS: usize = 128;
const MAX_REGEX_LEN: usize = 1024;
pub(super) const SINGLE_FORMS: &[&str] = &[
    "ISSUE_TEMPLATE.yaml",
    "ISSUE_TEMPLATE.yml",
    "issue_template.yaml",
    "issue_template.yml",
    ".gitea/ISSUE_TEMPLATE.yaml",
    ".gitea/ISSUE_TEMPLATE.yml",
    ".gitea/issue_template.yaml",
    ".gitea/issue_template.yml",
    ".github/ISSUE_TEMPLATE.yaml",
    ".github/ISSUE_TEMPLATE.yml",
    ".github/issue_template.yaml",
    ".github/issue_template.yml",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct IssueForm {
    pub version: String,
    pub fields: Vec<FormField>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FormField {
    id: String,
    #[serde(rename = "type")]
    kind: FieldType,
    label: String,
    description: String,
    placeholder: String,
    value: String,
    required: bool,
    is_number: bool,
    #[serde(skip_serializing)]
    regex: Option<String>,
    render: String,
    hide_label: bool,
    show_on_form: bool,
    show_in_content: bool,
    multiple: bool,
    list: bool,
    options: Vec<FormOption>,
    default: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct FormOption {
    label: String,
    required: bool,
    show_on_form: bool,
    show_in_content: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FieldType {
    Markdown,
    Input,
    Textarea,
    Dropdown,
    Checkboxes,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Visibility {
    Form,
    Content,
}

#[derive(Deserialize)]
struct RawForm {
    #[serde(flatten)]
    metadata: FrontMatter,
    body: Vec<RawField>,
}

#[derive(Deserialize)]
struct RawField {
    id: Option<String>,
    #[serde(rename = "type")]
    kind: FieldType,
    visible: Option<Vec<Visibility>>,
    attributes: Attributes,
    validations: Option<Validations>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Attributes {
    label: String,
    description: String,
    placeholder: String,
    value: String,
    render: String,
    hide_label: bool,
    multiple: bool,
    list: bool,
    options: crate::yaml::Value,
    default: Option<usize>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Validations {
    required: bool,
    is_number: bool,
    regex: Option<String>,
}

#[derive(Deserialize)]
struct Checkbox {
    label: String,
    #[serde(default)]
    required: bool,
    visible: Option<Vec<Visibility>>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(untagged)]
pub enum FormAnswer {
    Text(String),
    Choices(Vec<usize>),
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct FormAnswerError {
    pub field: String,
    message: String,
}

pub(super) fn is_form_filename(lower: &str) -> bool {
    (lower.ends_with(".yaml") || lower.ends_with(".yml"))
        && !matches!(lower, "config.yaml" | "config.yml")
}

/// Look up a form by its exact file in the current default branch. The caller
/// must check repository access before using this method.
pub fn read_issue_form(
    repository: &Path,
    default_branch: &str,
    path: &str,
) -> Result<Option<IssueForm>> {
    let valid_path = SINGLE_FORMS.contains(&path)
        || path.rsplit_once('/').is_some_and(|(directory, file)| {
            ISSUE_TEMPLATE_DIRS.contains(&directory) && is_form_filename(&file.to_ascii_lowercase())
        });
    if !valid_path {
        return Ok(None);
    }
    let Some(commit) = verified_branch_ref(repository, default_branch)? else {
        return Ok(None);
    };
    let Some((version, contents)) = rg_git::ops::blob_at(repository, &commit, path)? else {
        return Ok(None);
    };
    // An invalid or replaced file is also a stale choice.
    Ok(decode_template_content(path, contents)
        .and_then(|source| parse(path, &source, version))
        .ok()
        .and_then(|template| template.form))
}

pub(super) fn read_form_at(
    repository: &Path,
    commit: &str,
    path: &str,
) -> Result<Option<IssueTemplate>> {
    rg_git::ops::blob_at(repository, commit, path)?
        .map(|(version, contents)| parse(path, &decode_template_content(path, contents)?, version))
        .transpose()
}

fn parse(path: &str, source: &str, version: String) -> Result<IssueTemplate> {
    let RawForm { metadata, body } = crate::yaml::from_str(source)?;
    let name = metadata.name.trim();
    let about = if metadata.about.trim().is_empty() {
        metadata.description.trim()
    } else {
        metadata.about.trim()
    };
    ensure!(
        !name.is_empty() && !about.is_empty(),
        "name and about are required"
    );
    ensure!(
        !body.is_empty() && body.len() <= MAX_FIELDS,
        "body must have 1 to {MAX_FIELDS} fields"
    );

    let mut fields = Vec::with_capacity(body.len());
    let mut ids = HashSet::new();
    for (index, raw) in body.into_iter().enumerate() {
        let field = normalize_field(raw, index).with_context(|| format!("field {}", index + 1))?;
        ensure!(
            ids.insert(field.id.clone()),
            "duplicate field ID '{}'",
            field.id
        );
        fields.push(field);
    }
    Ok(IssueTemplate {
        name: name.into(),
        title: metadata.title,
        about: about.into(),
        labels: yaml_string_list(&metadata.labels)?,
        assignees: yaml_string_list(&metadata.assignees)?,
        git_ref: metadata.git_ref,
        content: String::new(),
        file_name: path.into(),
        form: Some(IssueForm { version, fields }),
    })
}

fn visible(configured: Option<&[Visibility]>, target: Visibility, default: bool) -> bool {
    configured.map_or(default, |items| items.contains(&target))
}

fn normalize_field(raw: RawField, index: usize) -> Result<FormField> {
    let RawField {
        id,
        kind,
        visible: visibility,
        attributes,
        validations,
    } = raw;
    let validations = validations.unwrap_or_default();
    let id = id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| index.to_string());
    ensure!(
        id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid field ID"
    );
    let markdown = kind == FieldType::Markdown;
    let show_on_form = visible(visibility.as_deref(), Visibility::Form, true);
    let show_in_content = visible(visibility.as_deref(), Visibility::Content, !markdown);
    ensure!(
        markdown || !attributes.label.trim().is_empty(),
        "label is required"
    );
    ensure!(
        !markdown || !attributes.value.trim().is_empty(),
        "Markdown requires a value"
    );
    ensure!(
        !validations.required || (show_on_form && !markdown),
        "only visible inputs can be required"
    );

    let render = attributes.render;
    ensure!(
        render.len() <= 64
            && render
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.+#-".contains(&b)),
        "invalid code fence language"
    );
    if let Some(pattern) = &validations.regex {
        ensure!(
            kind == FieldType::Input,
            "regex validation requires an input field"
        );
        regex(pattern)?;
    }
    ensure!(
        !validations.is_number || kind == FieldType::Input,
        "numeric validation requires an input field"
    );

    let options = normalize_options(kind, attributes.options, show_on_form)?;
    if validations.required && kind == FieldType::Checkboxes {
        ensure!(
            options.iter().any(|option| option.show_on_form),
            "a required group needs visible choices"
        );
    }
    ensure!(
        attributes
            .default
            .is_none_or(|index| kind == FieldType::Dropdown && index < options.len()),
        "dropdown default is out of range"
    );
    Ok(FormField {
        id,
        kind,
        label: attributes.label,
        description: attributes.description,
        placeholder: attributes.placeholder,
        value: attributes.value,
        required: validations.required,
        is_number: validations.is_number,
        regex: validations.regex,
        hide_label: markdown || attributes.hide_label,
        show_on_form,
        show_in_content,
        render,
        multiple: attributes.multiple,
        list: attributes.list,
        options,
        default: attributes.default,
    })
}

fn normalize_options(
    kind: FieldType,
    value: crate::yaml::Value,
    field_visible: bool,
) -> Result<Vec<FormOption>> {
    if !matches!(kind, FieldType::Dropdown | FieldType::Checkboxes) {
        return Ok(Vec::new());
    }
    let options = value.as_array().context("options must be a list")?;
    ensure!(
        !options.is_empty() && options.len() <= MAX_OPTIONS,
        "options must have 1 to {MAX_OPTIONS} entries"
    );
    let options: Vec<FormOption> = match kind {
        FieldType::Dropdown => serde_json::from_value::<Vec<String>>(value)?
            .into_iter()
            .map(|label| FormOption {
                label,
                required: false,
                show_on_form: true,
                show_in_content: true,
            })
            .collect(),
        _ => serde_json::from_value::<Vec<Checkbox>>(value)?
            .into_iter()
            .map(|choice| FormOption {
                label: choice.label,
                required: choice.required,
                show_on_form: visible(choice.visible.as_deref(), Visibility::Form, true),
                show_in_content: visible(choice.visible.as_deref(), Visibility::Content, true),
            })
            .collect(),
    };
    let mut labels = HashSet::new();
    for option in &options {
        ensure!(
            !option.label.trim().is_empty(),
            "option labels cannot be empty"
        );
        if kind == FieldType::Dropdown {
            ensure!(
                labels.insert(&option.label),
                "dropdown options must be distinct"
            );
        }
        ensure!(
            !option.required || (field_visible && option.show_on_form),
            "a hidden checkbox cannot be required"
        );
    }
    Ok(options)
}

fn regex(pattern: &str) -> Result<regex::Regex> {
    ensure!(
        pattern.len() <= MAX_REGEX_LEN,
        "validation regex is too long"
    );
    regex::RegexBuilder::new(pattern)
        .size_limit(256 * 1024)
        .build()
        .context("invalid validation regex")
}

impl IssueForm {
    pub fn render(
        &self,
        mut answers: BTreeMap<String, FormAnswer>,
    ) -> Result<String, FormAnswerError> {
        let mut output = String::new();
        for field in &self.fields {
            let answer = answers.remove(&field.id);
            field.render(answer, &mut output)?;
        }
        if let Some((field, _)) = answers.into_iter().next() {
            return Err(FormAnswerError {
                field,
                message: "the issue form contains an unknown answer".into(),
            });
        }
        Ok(output.trim_end().to_owned())
    }
}

impl FormField {
    fn error(&self, message: &str) -> FormAnswerError {
        FormAnswerError {
            field: self.id.clone(),
            message: format!("{}: {message}", self.label),
        }
    }

    fn render(
        &self,
        answer: Option<FormAnswer>,
        output: &mut String,
    ) -> Result<(), FormAnswerError> {
        if answer.is_some() && (!self.show_on_form || self.kind == FieldType::Markdown) {
            return Err(self.error("this field does not accept answers"));
        }
        let body = match self.kind {
            FieldType::Markdown => self.value.clone(),
            FieldType::Input | FieldType::Textarea => self.render_text(answer)?,
            FieldType::Dropdown | FieldType::Checkboxes => self.render_options(answer)?,
        };
        if self.show_in_content {
            if !self.hide_label {
                let label = self.label.split_whitespace().collect::<Vec<_>>().join(" ");
                let _ = writeln!(output, "### {label}\n");
            }
            let _ = writeln!(output, "{body}\n");
        }
        Ok(())
    }

    fn render_text(&self, answer: Option<FormAnswer>) -> Result<String, FormAnswerError> {
        let value = match &answer {
            Some(FormAnswer::Text(value)) => value.as_str(),
            Some(FormAnswer::Choices(_)) => return Err(self.error("expected text")),
            None if !self.show_on_form => &self.value,
            None => "",
        };
        if value.trim().is_empty() {
            if self.required {
                return Err(self.error("a response is required"));
            }
            return Ok("_No response_".into());
        }
        if self.kind == FieldType::Input && value.contains(['\n', '\r']) {
            return Err(self.error("expected a single line"));
        }
        if self.is_number && !value.trim().parse::<f64>().is_ok_and(f64::is_finite) {
            return Err(self.error("expected a finite number"));
        }
        if let Some(pattern) = &self.regex {
            let compiled = regex(pattern).map_err(|_| self.error("invalid validation regex"))?;
            if !compiled.is_match(value) {
                return Err(self.error("the value does not match the expected format"));
            }
        }
        if self.kind != FieldType::Textarea || self.render.is_empty() {
            return Ok(value.into());
        }

        // Use a fence longer than any line of backticks in the submitted text.
        let ticks = value
            .lines()
            .map(|line| line.trim_start().bytes().take_while(|&b| b == b'`').count())
            .max()
            .unwrap_or(0);
        let fence = "`".repeat((ticks + 1).max(3));
        Ok(format!("{fence}{}\n{value}\n{fence}", self.render))
    }

    fn render_options(&self, answer: Option<FormAnswer>) -> Result<String, FormAnswerError> {
        let choices = match answer {
            Some(FormAnswer::Choices(choices)) => choices,
            Some(FormAnswer::Text(_)) => return Err(self.error("expected option indices")),
            None if !self.show_on_form => self.default.into_iter().collect(),
            None => Vec::new(),
        };
        let unique: HashSet<_> = choices.iter().copied().collect();
        let dropdown = self.kind == FieldType::Dropdown;
        if (dropdown && !self.multiple && choices.len() > 1)
            || unique.len() != choices.len()
            || choices.iter().any(|&index| {
                self.options
                    .get(index)
                    .is_none_or(|option| self.show_on_form && !option.show_on_form)
            })
        {
            return Err(self.error("the selection contains an unavailable option"));
        }
        if self.required && choices.is_empty() {
            return Err(self.error("select at least one option"));
        }
        let mut rendered = Vec::new();
        for (index, option) in self.options.iter().enumerate() {
            let selected = unique.contains(&index);
            if option.required && !selected {
                return Err(self.error(&format!("select '{}'", option.label)));
            }
            if option.show_in_content {
                if !dropdown {
                    let marker = if selected { 'x' } else { ' ' };
                    rendered.push(format!("- [{marker}] {}", option.label));
                } else if selected {
                    rendered.push(if self.list {
                        format!("- {}", option.label)
                    } else {
                        option.label.clone()
                    });
                }
            }
        }
        if rendered.is_empty() {
            return Ok("_No response_".into());
        }
        Ok(rendered.join(if dropdown && !self.list { ", " } else { "\n" }))
    }
}
