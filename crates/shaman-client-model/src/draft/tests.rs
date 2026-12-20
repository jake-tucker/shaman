use shaman_protocol::{AttachmentId, Outlook, SessionId};

use super::*;

fn session() -> DraftKey {
    DraftKey::Session(SessionReference::new(Outlook::Local, SessionId::new()))
}

fn written(drafts: &mut Drafts, key: DraftKey, text: &str) {
    let draft = drafts.draft_mut(key);
    let end = draft.text().len();
    draft.replace(end..end, text).expect("the end is a span");
}

#[test]
fn a_submitted_draft_becomes_its_prompt_and_is_emptied_under_a_new_generation() {
    let mut drafts = Drafts::default();
    written(&mut drafts, DraftKey::Landing, "Fix the bug");
    let before = drafts.generation(&DraftKey::Landing);

    let prompt = drafts.begin_submission(DraftKey::Landing);

    assert_eq!(prompt.text, "Fix the bug");
    assert!(drafts.is_empty(&DraftKey::Landing));
    assert_ne!(drafts.generation(&DraftKey::Landing), before);
}

#[test]
fn a_refused_prompt_comes_back_and_is_sent_again_under_its_identity_until_edited() {
    let mut drafts = Drafts::default();
    written(&mut drafts, DraftKey::Landing, "Fix the bug");
    let prompt = drafts.begin_submission(DraftKey::Landing);

    drafts.admission_failed(DraftKey::Landing, &prompt);
    assert_eq!(drafts.text(&DraftKey::Landing), "Fix the bug");
    assert_eq!(drafts.begin_submission(DraftKey::Landing).id, prompt.id);

    drafts.admission_failed(DraftKey::Landing, &prompt);
    written(&mut drafts, DraftKey::Landing, " now");
    assert_ne!(drafts.begin_submission(DraftKey::Landing).id, prompt.id);
}

#[test]
fn a_prompt_given_back_to_a_draft_being_written_waits_in_its_history() {
    let mut drafts = Drafts::default();
    let key = session();
    written(&mut drafts, key.clone(), "First");
    let first = drafts.begin_submission(key.clone());
    written(&mut drafts, key.clone(), "Second, half written");

    drafts.return_withdrawn_prompt(key.clone(), &first);

    let draft = drafts.draft_mut(key);
    assert_eq!(draft.text(), "Second, half written");
    draft
        .recall_previous()
        .expect("the history holds the Prompt");
    assert_eq!(draft.text(), "First");
}

#[test]
fn a_withdrawn_prompt_comes_back_into_an_empty_draft_as_a_new_prompt() {
    let mut drafts = Drafts::default();
    let key = session();
    written(&mut drafts, key.clone(), "Steer this way");
    let steer = drafts.begin_submission(key.clone());

    drafts.return_withdrawn_prompt(key.clone(), &steer);

    assert_eq!(drafts.text(&key), "Steer this way");
    assert_ne!(drafts.begin_submission(key).id, steer.id);
}

#[test]
fn recalling_walks_history_and_comes_back_to_the_draft_set_aside() {
    let mut drafts = Drafts::default();
    let key = DraftKey::Landing;
    for text in ["one", "two"] {
        written(&mut drafts, key.clone(), text);
        let prompt = drafts.begin_submission(key.clone());
        drafts.admission_reconciled(key.clone(), key.clone(), &prompt);
    }
    written(&mut drafts, key.clone(), "draft");
    let draft = drafts.draft_mut(key);

    draft.recall_previous().expect("two Prompts were sent");
    assert_eq!(draft.text(), "two");
    draft.recall_previous().expect("one more");
    assert_eq!(draft.text(), "one");
    assert!(draft.is_recalling());
    draft.recall_next().expect("the walk is under way");
    draft.recall_next().expect("the walk is under way");
    assert_eq!(draft.text(), "draft");
    assert!(!draft.is_recalling());
    assert!(draft.recall_next().is_none());
}

#[test]
fn an_admitted_landing_draft_goes_on_under_its_session_keeping_its_generation() {
    let mut drafts = Drafts::default();
    written(&mut drafts, DraftKey::Landing, "Begin");
    let prompt = drafts.begin_submission(DraftKey::Landing);
    written(&mut drafts, DraftKey::Landing, "typed while waiting");
    let generation = drafts.generation(&DraftKey::Landing);
    let key = session();

    drafts.admission_reconciled(DraftKey::Landing, key.clone(), &prompt);

    assert!(!drafts.holds(&DraftKey::Landing));
    assert_eq!(drafts.text(&key), "typed while waiting");
    assert_eq!(drafts.generation(&key), generation);
}

#[test]
fn a_late_admission_empties_the_draft_still_reading_as_the_refused_prompt() {
    let mut drafts = Drafts::default();
    let key = session();
    written(&mut drafts, key.clone(), "Again");
    let prompt = drafts.begin_submission(key.clone());
    drafts.admission_failed(key.clone(), &prompt);

    assert!(drafts.late_admission_reconciled(key.clone(), key.clone(), &prompt));
    assert!(drafts.is_empty(&key));
}

#[test]
fn an_attachment_takes_the_next_label_and_its_upload_describes_it() {
    let mut drafts = Drafts::default();
    let id = AttachmentId::new("image");
    let draft = drafts.draft_mut(DraftKey::Landing);

    let end = draft
        .insert_attachment(0..0, id.clone())
        .expect("an empty span");

    assert_eq!(draft.text(), "[Image 1] ");
    assert_eq!(end, draft.text().len());
    assert_eq!(
        drafts.bound_attachments(&DraftKey::Landing),
        vec![id.clone()]
    );
    let binding = drafts.begin_submission(DraftKey::Landing).attachments;
    assert_eq!(binding[0].attachment_id, id);
    assert!(
        drafts.uploaded(&binding).is_empty(),
        "nothing was uploaded by this client"
    );
}

#[test]
fn an_edit_outside_the_text_leaves_the_draft_as_it_was() {
    let mut drafts = Drafts::default();
    let draft = drafts.draft_mut(DraftKey::Landing);
    assert_eq!(draft.replace(3..4, "x"), None);
    assert_eq!(draft.text(), "");
}

#[test]
fn two_fresh_drafts_never_share_a_generation() {
    let mut drafts = Drafts::default();
    drafts.keep(DraftKey::Landing);
    let session = session();
    drafts.keep(session.clone());

    assert_ne!(
        drafts.generation(&DraftKey::Landing),
        drafts.generation(&session)
    );
}

#[test]
fn explicit_attachment_and_paste_bindings_sync_and_retain_cleanly() {
    let mut drafts = Drafts::default();
    let draft = drafts.draft_mut(DraftKey::Landing);
    assert_eq!(draft.allocate_image_number(), 1);
    assert_eq!(draft.allocate_image_number(), 2);
    assert_eq!(draft.allocate_paste_number(), 1);

    let id = AttachmentId::new("img-1");
    draft.replace(0..0, "[Image 1] [Paste 1: 3 lines]");
    assert!(draft.bind_attachment(0..9, id.clone(), "[Image 1]".to_owned()));
    assert!(!draft.bind_attachment(0..9, id.clone(), "[Image 1]".to_owned()));
    assert!(draft.bind_paste(
        10..28,
        "[Paste 1: 3 lines]".to_owned(),
        "a\nb\nc".to_owned()
    ));
    assert!(!draft.bind_paste(
        10..28,
        "[Paste 1: 3 lines]".to_owned(),
        "a\nb\nc".to_owned()
    ));

    assert_eq!(draft.expanded_text(), "[Image 1] a\nb\nc");
    draft.retain_attachments(|span, _| span == &(0..9));
    draft.retain_pastes(|_| false);
    assert_eq!(draft.expanded_text(), "[Image 1] [Paste 1: 3 lines]");
    assert_eq!(draft.bindings().attachments().count(), 1);
}

/// What is typed as a command where a composer takes no Prompt leaves the draft
/// kept there alone, and goes wherever that does.
#[test]
fn a_line_of_commands_is_kept_apart_from_the_draft_it_stands_over() {
    use shaman_protocol::{Outlook, SessionId, SessionReference};

    let studio = Outlook::Remote("studio".to_owned());
    let session = DraftKey::Session(SessionReference::new(studio.clone(), SessionId::new()));
    for draft in [DraftKey::Landing, session.clone()] {
        let commands = draft.clone().commands();
        assert_ne!(commands, draft);
        assert_eq!(commands.clone().commands(), commands);
        assert_eq!(commands.session(), draft.session());
        assert_eq!(
            commands.origin(&Outlook::Local),
            draft.origin(&Outlook::Local)
        );
    }
    assert_eq!(session.commands().origin(&Outlook::Local), &studio);
}

#[test]
fn a_paste_ignores_unrecognised_hosts() {
    assert!(
        crate::text_binding::pasted_references(
            "https://example.org/acme/app/issues/7 https://gitlab.com/a/b/pull/2"
        )
        .is_empty()
    );
}

#[test]
fn a_folded_paste_counts_references_and_preserves_each_destination_on_retry() {
    let mut drafts = Drafts::default();
    let key = session();
    let draft = drafts.draft_mut(key.clone());
    let pasted = "α https://github.com/acme/app/issues/4,\n[diff](https://github.com/acme/app/pull/5/files#L3)\n`https://github.com/acme/app/issues/6`";
    draft.insert_paste(0..0, pasted).unwrap();
    assert_eq!(draft.text(), "[Paste 1: 3 lines, 2 references] ");
    assert_eq!(draft.expanded_text().trim(), pasted);
    let prompt = drafts.begin_submission(key.clone());
    assert_eq!(
        prompt.text.trim(),
        "α acme/app#4,\n[diff](acme/app#5)\n`https://github.com/acme/app/issues/6`"
    );
    drafts.admission_failed(key.clone(), &prompt);
    assert_eq!(drafts.begin_submission(key), prompt);
}

#[test]
fn editing_a_queued_paste_restores_individual_references() {
    let mut drafts = Drafts::default();
    let key = session();
    let draft = drafts.draft_mut(key.clone());
    let original = "See\nhttps://github.com/acme/tools/pull/4/files\nnow";
    draft.insert_paste(0..0, original).unwrap();
    let prompt = drafts.begin_submission(key.clone());
    let draft = drafts.draft_mut(key);
    draft.edit_queued_prompt(&prompt);
    assert_eq!(draft.text(), "See\nacme/tools#4\nnow ");
    assert_eq!(draft.bindings().unit_after(4), Some(4..16));
    assert_eq!(draft.expanded_text().trim(), original);
}

#[test]
fn folded_and_expanded_pastes_use_the_same_server_scope() {
    let scope = crate::text_binding::ReferenceScope {
        primary: Some(shaman_protocol::IssueScopeRef {
            tracker: shaman_protocol::IssueTrackerKind::GitHub,
            host: "git.example.org".into(),
            scope: "acme/app".into(),
            site: String::new(),
            connection_id: None,
        }),
        hosts: Some(vec!["git.example.org".into()]),
    };
    let original = "https://git.example.org/acme/app/issues/1\nhttps://git.example.org/me/lib/pull/2\nhttps://github.com/no/access/issues/3";
    for expand in [false, true] {
        let mut drafts = Drafts::default();
        let key = session();
        let draft = drafts.draft_mut(key.clone());
        draft
            .insert_paste_in(0..0, original, scope.clone())
            .unwrap();
        assert_eq!(draft.text(), "[Paste 1: 3 lines, 2 references] ");
        if expand {
            draft.expand_paste(0..draft.text().len() - 1).unwrap();
        }
        let prompt = drafts.begin_submission(key);
        assert_eq!(
            prompt.text.trim(),
            "#1\nme/lib#2\nhttps://github.com/no/access/issues/3"
        );
        assert_eq!(prompt.references.len(), 2);
    }
}

#[test]
fn removal_recovers_each_clients_background_draft_without_changing_its_landing() {
    let origin = Outlook::Remote("Studio".into());
    let session = SessionReference::new(origin.clone(), SessionId::new());
    for writer in ["desktop", "terminal"] {
        let mut drafts = Drafts::default();
        written(&mut drafts, DraftKey::Landing, "local");
        let key = DraftKey::Session(session.clone());
        written(&mut drafts, key.clone(), writer);
        let draft = drafts.draft_mut(key.clone());
        draft.insert_paste(0..0, "one\ntwo\nthree").unwrap();
        draft
            .insert_attachment(0..0, AttachmentId::new("remote"))
            .unwrap();
        let expected = draft.text().to_owned();
        drafts.forget_origin(&origin);
        assert!(drafts.get(&key).is_none());
        let landing = drafts.draft_mut(DraftKey::Landing);
        assert_eq!(landing.text(), "local");
        landing.recall_previous().unwrap();
        assert_eq!(landing.text(), expected);
        assert!(landing.bindings.has_pastes());
        assert!(landing.expanded_text().contains("one\ntwo\nthree"));
        assert_eq!(landing.bindings.attachments().count(), 0);
        assert!(landing.recovery_label().unwrap().contains("Reattach"));
        assert!(landing.recovery_label().unwrap().contains("Studio"));
        landing.recall_next().unwrap();
        assert_eq!(landing.text(), "local");
        assert!(landing.recovery_label().is_none());
    }
}
