//! The templates a GitHub repository offers new issues, read in one query:
//! its Markdown templates as GitHub lists them, its YAML issue forms from
//! `.github/ISSUE_TEMPLATE` at `HEAD`, each flattened to the Markdown draft a
//! person fills in, and that directory's `config.yml` — whether an issue may
//! be filed from no template, and where else people are sent instead.

use serde_json::{Value, json};
use yaml_rust2::{Yaml, YamlLoader};

use super::{GitHubIssues, parse};
use crate::{
    forge::Priority,
    issues::IssueError,
    protocol::{
        IssueErrorKind, IssueExternalTemplate, IssueScopeRef, IssueTemplate, IssueTemplates,
    },
};

const TEMPLATES_QUERY: &str = "query IssueTemplates($owner: String!, $name: String!) { \
     repository(owner: $owner, name: $name) { hasIssuesEnabled \
     issueTemplates { name about title body labels(first: 20) { nodes { name } } assignees(first: 20) { nodes { login } } } \
     object(expression: \"HEAD:.github/ISSUE_TEMPLATE\") { ... on Tree { entries { name object { ... on Blob { text } } } } } } }";

/// A YAML value as text, where it is a scalar.
fn scalar(yaml: &Yaml) -> Option<String> {
    match yaml {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(number) => Some(number.to_string()),
        Yaml::Boolean(value) => Some(value.to_string()),
        _ => None,
    }
}

/// A list a form gives as a YAML sequence or as one comma-separated string.
fn list(yaml: &Yaml) -> Vec<String> {
    match yaml {
        Yaml::Array(items) => items.iter().filter_map(scalar).collect(),
        Yaml::String(text) => text
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// The YAML issue form `text` as a template, its fields flattened to the
/// Markdown draft they ask for: a heading per field, beneath it the value
/// it starts with or its placeholder, a dropdown's options and a
/// checkbox's boxes listed; a form that cannot be read is none.
pub fn flatten_form(text: &str) -> Option<IssueTemplate> {
    let form = YamlLoader::load_from_str(text).ok()?.into_iter().next()?;
    let name = scalar(&form["name"])?;
    let mut sections = Vec::new();
    for item in form["body"].as_vec().into_iter().flatten() {
        let attributes = &item["attributes"];
        let kind = item["type"].as_str().unwrap_or_default();
        if kind == "markdown" {
            if let Some(value) = scalar(&attributes["value"]) {
                sections.push(value.trim_end().to_owned());
            }
            continue;
        }
        let label = scalar(&attributes["label"]).unwrap_or_else(|| kind.to_owned());
        let mut section = format!("### {label}");
        match kind {
            "dropdown" => {
                for option in attributes["options"].as_vec().into_iter().flatten() {
                    if let Some(option) = scalar(option) {
                        section.push_str(&format!("\n\n- {option}"));
                    }
                }
            }
            "checkboxes" => {
                section.push('\n');
                for option in attributes["options"].as_vec().into_iter().flatten() {
                    if let Some(option) = scalar(&option["label"]).or_else(|| scalar(option)) {
                        section.push_str(&format!("\n- [ ] {option}"));
                    }
                }
            }
            _ => {
                let starts = scalar(&attributes["value"])
                    .or_else(|| scalar(&attributes["placeholder"]))
                    .unwrap_or_default();
                section.push_str("\n\n");
                section.push_str(starts.trim_end());
            }
        }
        sections.push(section.trim_end().to_owned());
    }
    Some(IssueTemplate {
        name,
        about: scalar(&form["description"]).unwrap_or_default(),
        title: scalar(&form["title"]).unwrap_or_default(),
        body: sections.join("\n\n"),
        labels: list(&form["labels"]),
        assignees: list(&form["assignees"]),
    })
}

/// What `config.yml` says: whether an issue may be filed from no template,
/// and the contact links offered in its place.
fn config(text: &str) -> (bool, Vec<IssueExternalTemplate>) {
    let Some(config) = YamlLoader::load_from_str(text)
        .ok()
        .and_then(|documents| documents.into_iter().next())
    else {
        return (true, Vec::new());
    };
    let blank = config["blank_issues_enabled"].as_bool().unwrap_or(true);
    let links = config["contact_links"]
        .as_vec()
        .into_iter()
        .flatten()
        .filter_map(|link| {
            Some(IssueExternalTemplate {
                name: scalar(&link["name"])?,
                url: scalar(&link["url"])?,
                about: scalar(&link["about"]).unwrap_or_default(),
            })
        })
        .collect();
    (blank, links)
}

/// The templates `repository` — as the query answers it — offers.
fn templates(repository: &Value) -> IssueTemplates {
    let mut templates = Vec::new();
    let mut blank_issues_enabled = true;
    let mut external_templates = Vec::new();
    for entry in repository["object"]["entries"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = entry["name"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let Some(text) = entry["object"]["text"].as_str() else {
            continue;
        };
        if name == "config.yml" || name == "config.yaml" {
            (blank_issues_enabled, external_templates) = config(text);
        } else if (name.ends_with(".yml") || name.ends_with(".yaml"))
            && let Some(form) = flatten_form(text)
        {
            templates.push(form);
        }
    }
    for template in repository["issueTemplates"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(name) = template["name"].as_str() else {
            continue;
        };
        // A form GitHub also lists is the form already read whole.
        if templates.iter().any(|known| known.name == name) {
            continue;
        }
        templates.push(IssueTemplate {
            name: name.to_owned(),
            about: parse::text(&template["about"]),
            title: parse::text(&template["title"]),
            body: parse::text(&template["body"]),
            labels: parse::nodes(&template["labels"])
                .iter()
                .filter_map(|label| label["name"].as_str().map(str::to_owned))
                .collect(),
            assignees: parse::nodes(&template["assignees"])
                .iter()
                .filter_map(|user| user["login"].as_str().map(str::to_owned))
                .collect(),
        });
    }
    IssueTemplates {
        templates,
        blank_issues_enabled,
        external_templates,
        issues_enabled: repository["hasIssuesEnabled"].as_bool().unwrap_or(true),
    }
}

impl GitHubIssues {
    pub(super) async fn read_templates(
        &self,
        scope: &IssueScopeRef,
        priority: Priority,
    ) -> Result<IssueTemplates, IssueError> {
        let (host, owner, name) = super::repository_of(scope)?;
        let data = self
            .graphql(
                &host,
                TEMPLATES_QUERY,
                json!({ "owner": owner, "name": name }),
                priority,
                None,
            )
            .await?;
        let repository = &data["repository"];
        if repository.is_null() {
            return Err(IssueError::new(
                IssueErrorKind::NotFound,
                "no such repository",
            ));
        }
        Ok(templates(repository))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_flattens_to_the_draft_it_asks_for() {
        let form = flatten_form(
            r#"
name: Bug report
description: Something is broken
title: "[Bug]: "
labels: ["bug", "triage"]
assignees: octocat
body:
  - type: markdown
    attributes:
      value: Thanks for reporting!
  - type: textarea
    id: what
    attributes:
      label: What happened?
      placeholder: Tell us what you saw
  - type: input
    attributes:
      label: Version
      value: "1.2"
  - type: dropdown
    attributes:
      label: Platform
      options: [macOS, Windows]
  - type: checkboxes
    attributes:
      label: Checks
      options:
        - label: I searched first
"#,
        )
        .unwrap();
        assert_eq!(form.name, "Bug report");
        assert_eq!(form.about, "Something is broken");
        assert_eq!(form.title, "[Bug]: ");
        assert_eq!(form.labels, ["bug", "triage"]);
        assert_eq!(form.assignees, ["octocat"]);
        assert_eq!(
            form.body,
            "Thanks for reporting!\n\n### What happened?\n\nTell us what you saw\n\n\
             ### Version\n\n1.2\n\n### Platform\n\n- macOS\n\n- Windows\n\n\
             ### Checks\n\n- [ ] I searched first"
        );
        assert_eq!(flatten_form("not: [a form"), None);
    }

    #[test]
    fn config_says_whether_blank_issues_are_taken_and_where_else_to_go() {
        let (blank, links) = config(
            "blank_issues_enabled: false\ncontact_links:\n  - name: Forum\n    url: https://forum.example\n    about: Ask here\n",
        );
        assert!(!blank);
        assert_eq!(
            links,
            [IssueExternalTemplate {
                name: "Forum".into(),
                url: "https://forum.example".into(),
                about: "Ask here".into(),
            }]
        );
        assert_eq!(config(""), (true, Vec::new()));
    }
}
