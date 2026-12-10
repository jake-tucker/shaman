//! The templates a repository offers new issues, read in one query: its
//! YAML forms flattened to Markdown drafts, its Markdown templates, and
//! `config.yml`'s blank-issue switch and contact links.

use serde_json::json;
use shaman::{forge::Priority, issues::IssueTrackerService, protocol::IssueExternalTemplate};

use super::fixture::{Fixture, is, scope};
use crate::support::fake_github::FakeResponse;

const BUG_FORM: &str = r#"name: Bug report
description: File a bug report
title: "[Bug]: "
labels: [bug]
body:
  - type: textarea
    attributes:
      label: What happened?
      placeholder: A clear description
  - type: checkboxes
    attributes:
      label: Code of conduct
      options:
        - label: I agree
"#;

const CONFIG: &str = r#"blank_issues_enabled: false
contact_links:
  - name: Security
    url: https://github.com/acme/widgets/security/policy
    about: Report a vulnerability privately
"#;

#[tokio::test]
async fn forms_are_flattened_and_config_read_in_one_query() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_request(|request| {
        is(request, "IssueTemplates").then(|| {
            FakeResponse::graphql_data(json!({
                "repository": {
                    "hasIssuesEnabled": true,
                    "issueTemplates": [
                        { "name": "Feature request", "about": "Suggest an idea", "title": "",
                          "body": "## Idea\n", "labels": { "nodes": [{ "name": "enhancement" }] },
                          "assignees": { "nodes": [] } },
                        // The form GitHub also lists, without its fields.
                        { "name": "Bug report", "about": "File a bug report", "title": "",
                          "body": "", "labels": { "nodes": [] }, "assignees": { "nodes": [] } },
                    ],
                    "object": { "entries": [
                        { "name": "bug.yml", "object": { "text": BUG_FORM } },
                        { "name": "config.yml", "object": { "text": CONFIG } },
                        { "name": "feature.md", "object": { "text": "---\nname: Feature request\n---\n" } },
                        { "name": "broken.yaml", "object": { "text": "name: [unclosed" } },
                    ] },
                },
            }))
        })
    });
    let templates = fixture
        .issues
        .templates(&scope("acme/widgets"), Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(fixture.fake.graphql_requests().len(), 1);
    assert!(templates.issues_enabled);
    assert!(!templates.blank_issues_enabled);
    assert_eq!(
        templates.external_templates,
        [IssueExternalTemplate {
            name: "Security".into(),
            url: "https://github.com/acme/widgets/security/policy".into(),
            about: "Report a vulnerability privately".into(),
        }]
    );
    let names = templates
        .templates
        .iter()
        .map(|template| template.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Bug report", "Feature request"]);
    let bug = &templates.templates[0];
    assert_eq!(bug.title, "[Bug]: ");
    assert_eq!(bug.labels, ["bug"]);
    assert_eq!(
        bug.body,
        "### What happened?\n\nA clear description\n\n### Code of conduct\n\n- [ ] I agree"
    );
    assert_eq!(templates.templates[1].labels, ["enhancement"]);
}
