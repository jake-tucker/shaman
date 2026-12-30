//! What a Server lets this phone do (ADR-0106, ADR-0107), over real Serving
//! Servers in process: heard as the two pair and live after, and kept for the
//! next run; its Sessions withheld and given back with nothing asked for
//! meanwhile; a Session running past how far the phone's work may lowered in
//! one step; a beginning refused for good; and a remote brokered Subagent held
//! to less than its spawner.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::support::{self, Phone, SCRIPTED, ServingServer, WORKING};
use shaman::{
    protocol::{
        AcpPermissions, ApprovalPosture, PeerCapability, PeerGrant, PeerGrantPreset,
        PostureCeiling, ProviderId, SessionId,
    },
    provider::{ProviderActivityId, ProviderEvent},
};
use shaman_thin_client::{
    ActError, ConversationItem, ItemKind, LandingOrigin, PairingOutcome, SessionFrame,
};

const READ_ONLY: &str =
    "Read-only access on the server — ask its owner to allow operating sessions";

async fn pair_by(phone: &Phone, invite: String, name: &str) {
    let paired = phone
        .window
        .confirm_pairing(invite, name.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: name.to_owned()
        }
    );
}

async fn pair(phone: &Phone, server: &ServingServer, name: &str) {
    let ways = vec![shaman::protocol::Way::Direct(server.serving_address())];
    pair_by(phone, server.invite(ways).await, name).await;
}

fn workspace(holder: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    let workspace = holder.path().join(name);
    std::fs::create_dir_all(&workspace).expect("make the Workspace");
    workspace
}

/// Waits until the sheet of Servers says `access` of the one Server held.
async fn says(phone: &Phone, access: &str) {
    phone
        .servers_until(|servers| servers.remotes[0].access.as_deref() == Some(access))
        .await;
}

fn acp(permissions: AcpPermissions) -> ApprovalPosture {
    ApprovalPosture::Acp {
        provider_id: ProviderId::new("none"),
        permissions,
    }
}

fn read_into(items: &[ConversationItem], text: &str) -> bool {
    items.iter().any(
        |item| matches!(&item.kind, ItemKind::UserMessage { text: said, sending: false, .. } if said == text),
    )
}

fn can_send(frame: &SessionFrame) -> bool {
    frame
        .composer
        .as_ref()
        .is_some_and(|composer| composer.can_send)
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_server_lets_the_phone_do_is_heard_as_they_pair_and_live_and_kept_for_the_next_run()
{
    let server = ServingServer::start("thin-access-kept").await;
    let phone = Phone::new();
    pair_by(&phone, server.invite_as_issued().await, "desk").await;
    // As the Server answered the pairing itself (unreviewed Operate still reads as Operate).
    assert_eq!(
        phone.servers().await.remotes[0].access.as_deref(),
        Some("Operate · routine")
    );

    // Told live, over the stream it tells its Relays by.
    let key = phone.fingerprint();
    server.grant(&key, PeerGrantPreset::Observe.grant()).await;
    says(&phone, "Observe · ask").await;
    let origin = phone
        .landing_origin_until(
            |origin| matches!(origin, LandingOrigin::Remote { begins_in, .. } if !begins_in.can_begin),
        )
        .await;
    let LandingOrigin::Remote { begins_in, .. } = origin else {
        unreachable!("matched above");
    };
    assert_eq!(begins_in.said, "No new sessions on desk · read-only");

    // Stored a moment after it is told.
    let records = phone.directory().join("remotes.json");
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while std::fs::read_to_string(&records).is_ok_and(|kept| kept.contains("sessions:operate"))
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("what it was told is stored");

    // Kept, and shown before the Server says anything of it again; then
    // overwritten by what it answers now.
    let gone = server.serving_address();
    let phone = phone.relaunched_after(|directory| {
        let records = std::fs::read_to_string(directory.join("remotes.json")).expect("kept");
        assert!(records.contains("sessions:read"), "{records}");
        std::fs::write(
            directory.join("remotes.json"),
            pointed_elsewhere(&records, gone),
        )
        .expect("point the phone elsewhere");
    });
    assert_eq!(
        phone.servers().await.remotes[0].access.as_deref(),
        Some("Observe · ask")
    );
    phone.shutdown();

    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    says(&phone, "Full").await;
    let phone = phone.relaunched_after(|directory| {
        // As a run before it was narrowed kept it.
        let records = directory.join("remotes.json");
        let kept = std::fs::read_to_string(&records).expect("kept");
        assert!(kept.contains("\"unrestricted\""), "{kept}");
        std::fs::write(&records, kept.replace("\"unrestricted\"", "\"contained\""))
            .expect("keep another limit");
    });
    says(&phone, "Full").await;

    phone.shutdown();
    server.shutdown().await;
}

/// The Remotes' records `kept`, reaching where nothing answers in place of
/// `address`, so only what was kept can be shown. The port is replaced wherever
/// it stands, as the records hold it apart from the address too.
fn pointed_elsewhere(kept: &str, address: std::net::SocketAddr) -> String {
    kept.replace(
        &format!(":{}", address.port()),
        &format!(":{}", unused_port()),
    )
}

/// A port nothing listens on.
fn unused_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .expect("a port")
        .port()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limit_only_a_newer_server_knows_is_kept_as_one_unknown_and_holds_to_asking() {
    let server = ServingServer::start("thin-access-unknown").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let address = server.serving_address();
    let phone = phone.relaunched_after(|directory| {
        let records = directory.join("remotes.json");
        let kept = std::fs::read_to_string(&records).expect("kept");
        let mut kept: serde_json::Value = serde_json::from_str(&kept).expect("JSON");
        newer(&mut kept);
        let kept = pointed_elsewhere(&kept.to_string(), address);
        std::fs::write(&records, kept).expect("keep what a newer Server said");
    });
    assert_eq!(
        phone.servers().await.remotes[0].access.as_deref(),
        Some("Operate · unknown limit")
    );
    // It stands somewhere before it is known what may be done there.
    let landing = phone.landing_until(|landing| landing.tag.is_some()).await;
    assert_eq!(landing.tag.as_deref(), Some("unknown limit"));

    phone.shutdown();
    server.shutdown().await;
}

/// Writes over the Grant wherever `kept` holds one as a Server newer than the
/// app would say it.
fn newer(kept: &mut serde_json::Value) {
    match kept {
        serde_json::Value::Object(fields) => {
            if fields.contains_key("posture_ceiling") {
                fields["posture_ceiling"] = "supervised".into();
                fields["capabilities"] = serde_json::json!([
                    "sessions:read",
                    "sessions:operate",
                    "filesystem:read",
                    "usage:read",
                    "forge:read",
                    "forge:write",
                    "network:read",
                    "terminal:open",
                ]);
            }
            fields.values_mut().for_each(newer);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(newer),
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_pausing_the_phone_clears_its_rows_keeps_what_is_open_and_heals_by_itself() {
    let server = ServingServer::start("thin-access-paused").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let home = workspace(&holder, "shaman");
    server.begin(&home, "Map the workspace").await;
    server.begin(&home, "Tidy the build").await;
    let listing = phone
        .listing_until(|listing| listing.active.len() == 2)
        .await;
    let reference = |title: &str| {
        listing
            .active
            .iter()
            .find(|row| row.title == title)
            .expect("listed")
            .session
            .clone()
    };
    let open = phone.open(&reference("Map the workspace"));
    open.conversation_until(|items| read_into(items, "Map the workspace"))
        .await;
    phone
        .window
        .set_draft(reference("Map the workspace"), "And then".to_owned(), 0);

    server.hold(&[]).await;
    let paused = phone
        .listing_until(|listing| !listing.withheld.is_empty())
        .await;
    assert!(paused.active.is_empty() && paused.unreachable.is_empty());
    assert_eq!(paused.empty, None, "nothing says it has no sessions");
    let frame = open.frame_until(|frame| frame.withheld.is_some()).await;
    assert_eq!(
        frame.withheld.as_deref(),
        Some("Access to the server is paused, so this session is no longer kept up to date here")
    );
    assert_eq!(
        (frame.tags, frame.composer),
        (vec!["paused".to_owned()], None)
    );
    assert!(
        read_into(&open.conversation_now().items, "Map the workspace"),
        "what was read stands"
    );
    assert_eq!(
        phone.window.draft(reference("Map the workspace")).text,
        "And then",
        "and what was being written"
    );
    let landing = phone
        .landing_until(|landing| landing.withheld.is_some())
        .await;
    assert_eq!(
        landing.withheld.as_deref(),
        Some("Access to the server is paused. Its owner can resume it there.")
    );
    let begun = phone.window.begin_session("Start here".to_owned(), false);
    assert!(
        matches!(
            begun,
            Err(ActError::Invalid { .. } | ActError::Forbidden { .. })
        ),
        "nothing begins"
    );

    // One opened meanwhile says why where its conversation would be.
    let unread = phone.open(&reference("Tidy the build"));
    unread
        .conversation_until(|items| {
            matches!(
                items,
                [ConversationItem { kind: ItemKind::Unread { words, withheld: true }, .. }]
                    if words == "Access to the server is paused. Its owner can resume it there."
            )
        })
        .await;

    // Given back, all of it is as it stands by now, nothing having been tried.
    server.begin(&home, "Begun meanwhile").await;
    server.hold(&PeerCapability::ALL).await;
    phone
        .listing_until(|listing| listing.active.len() == 3 && listing.withheld.is_empty())
        .await;
    unread
        .conversation_until(|items| read_into(items, "Tidy the build"))
        .await;
    open.frame_until(|frame| frame.withheld.is_none() && can_send(frame))
        .await;
    open.session
        .send("Steer by the map".to_owned())
        .await
        .expect("sent");
    open.conversation_until(|items| read_into(items, "Steer by the map"))
        .await;

    phone.shutdown();
    server.shutdown().await;
}

/// What each Serving Server in this process refused a Peer for what that may
/// not do there, as it logs each: the Peer's fingerprint, and what it asked.
#[derive(Clone, Default)]
struct Refusals(Arc<Mutex<Vec<(String, String)>>>);

impl Refusals {
    /// Hears what is refused from now on, for as long as this process runs.
    fn heard() -> Self {
        let refusals = Self::default();
        tracing::subscriber::set_global_default(refusals.clone())
            .expect("nothing else hears this process's Log");
        refusals
    }

    /// What `peer` was refused, in the order it asked.
    fn of(&self, peer: &str) -> Vec<String> {
        let heard = self.0.lock().unwrap();
        heard
            .iter()
            .filter(|(refused, _)| refused == peer)
            .map(|(_, asked)| asked.clone())
            .collect()
    }
}

impl tracing::Subscriber for Refusals {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event() && metadata.fields().field("asked").is_some()
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        #[derive(Default)]
        struct Fields(HashMap<&'static str, String>);

        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name(), format!("{value:?}"));
            }
        }

        let mut fields = Fields::default();
        event.record(&mut fields);
        if let (Some(peer), Some(asked)) = (fields.0.remove("peer"), fields.0.remove("asked")) {
            self.0.lock().unwrap().push((peer, asked));
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// A Server that pauses the phone is asked for each thing the phone was
/// following, which tells it why, and then for nothing at all: not on the
/// readers' backoff, nor as an edit that still withholds it is told.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_paused_the_phone_is_asked_why_and_then_for_nothing_more() {
    /// Many times over the longest a reader here waits before it asks again.
    const QUIET: Duration = Duration::from_millis(400);

    let refusals = Refusals::heard();
    let server = ServingServer::start("thin-access-asked-why").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    server
        .begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    let listing = phone
        .listing_until(|listing| listing.active.len() == 1)
        .await;
    let open = phone.open(&listing.active[0].session);
    open.conversation_until(|items| read_into(items, "Map the workspace"))
        .await;

    server.hold(&[]).await;
    phone
        .listing_until(|listing| !listing.withheld.is_empty())
        .await;
    open.frame_until(|frame| frame.withheld.is_some()).await;
    let peer = phone.fingerprint();
    // A request under way as the phone's connection is replaced is asked again
    // over the new one, so a thing may be asked for twice before it is known
    // to be refused.
    let asked = tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        let mut asked = refusals.of(&peer);
        loop {
            tokio::time::sleep(QUIET).await;
            let since = refusals.of(&peer);
            if since == asked {
                return asked;
            }
            asked = since;
        }
    })
    .await
    .expect("it comes to ask for nothing");
    for followed in ["GET /v1/session-events", "/events"] {
        assert!(
            asked.iter().any(|asked| asked.ends_with(followed)),
            "what it follows is asked for, and refused: {asked:?}"
        );
    }

    tokio::time::sleep(QUIET).await;
    server.hold(&[PeerCapability::UsageRead]).await;
    says(&phone, "Custom · unrestricted").await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(refusals.of(&peer), asked, "and nothing more");

    // Given back, it reads on, and was refused nothing on the way.
    server.hold(&PeerCapability::ALL).await;
    phone
        .listing_until(|listing| listing.active.len() == 1)
        .await;
    open.frame_until(can_send).await;
    assert_eq!(refusals.of(&peer), asked);

    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_the_phone_may_only_read_is_read_live_and_every_act_on_it_is_refused_in_plain_words()
 {
    let server = ServingServer::start("thin-access-read-only").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = server
        .begin(&workspace(&holder, WORKING), "Map the workspace")
        .await;
    let listing = phone
        .listing_until(|listing| listing.active.len() == 1)
        .await;
    let open = phone.open(&listing.active[0].session);
    open.frame_until(can_send).await;

    server.hold(&[PeerCapability::SessionsRead]).await;
    let frame = open.frame_until(|frame| frame.withheld.is_some()).await;
    assert_eq!(frame.withheld.as_deref(), Some(READ_ONLY));
    assert_eq!(frame.tags, ["read-only"]);
    assert_eq!(frame.composer, None);
    phone
        .listing_until(|listing| listing.active.iter().all(|row| row.settle.is_none()))
        .await;

    // Asked all the same, as where this was not heard of yet.
    let refused = open.session.send("Steer it".to_owned()).await;
    assert_eq!(
        refused,
        Err(ActError::Forbidden {
            message: READ_ONLY.to_owned()
        })
    );
    assert_eq!(
        phone.window.draft(open.session.reference()).text,
        "Steer it",
        "its text is back in the composer's draft"
    );
    let refused = open.session.stop().await;
    assert!(
        matches!(refused, Err(ActError::Forbidden { .. })),
        "{refused:?}"
    );

    // Read live all the same.
    server.interrupt(session).await;
    open.frame_until(|frame| frame.bar.is_none()).await;

    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_past_the_phones_limit_is_lowered_in_one_step_and_takes_prompts_once_its_work_is_done()
 {
    let server = ServingServer::start_hosting_an_acp_provider("thin-access-ceiling").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let key = phone.fingerprint();
    server.grant(&key, PeerGrantPreset::Operate.grant()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = server
        .begin(&workspace(&holder, SCRIPTED), "Map the workspace")
        .await;
    let script = server.script().await;
    script
        .send(Ok(ProviderEvent::CommandStarted {
            read: None,
            activity_id: ProviderActivityId::new("map"),
            command: "tree".to_owned(),
            cwd: None,
        }
        .into()))
        .expect("the Session hears its Provider");
    let listing = phone
        .listing_until(|listing| listing.active.len() == 1)
        .await;
    let open = phone.open(&listing.active[0].session);
    open.frame_until(can_send).await;

    server
        .set_posture(session, acp(AcpPermissions::AllowAll))
        .await;
    let frame = open
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.above_ceiling.is_some())
        })
        .await;
    assert_eq!(frame.tags, ["routine limit"]);
    let composer = frame.composer.expect("a composer");
    assert!(!composer.can_send);
    let banner = composer.above_ceiling.expect("why");
    let lower = banner.lower.expect("the one step");
    assert!(lower.starts_with("Lower this session to "), "{lower}");

    let refused = open.session.queue("Then tidy".to_owned()).await;
    assert_eq!(
        refused,
        Err(ActError::Forbidden {
            message: banner.words
        }),
        "refused as the banner says it"
    );

    open.session.lower_posture().await.expect("lowered");
    open.frame_until(can_send).await;
    let posture = server.read(session).await.session.approval_posture;
    assert_eq!(
        posture.map(|posture| posture.value),
        Some(acp(AcpPermissions::Ask))
    );
    // Lowered already, there is nothing more to ask.
    open.session.lower_posture().await.expect("as it stands");

    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_to_work_still_running_past_the_limit_is_refused_in_the_servers_own_words() {
    let server = ServingServer::start_hosting_an_acp_provider("thin-access-under-way").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let home = workspace(&holder, SCRIPTED);
    // Every Session here runs unrestricted until it is told otherwise.
    server.allow_all_by_default().await;
    let session = server.begin(&home, "Map the workspace").await;
    let script = server.script().await;
    script
        .send(Ok(ProviderEvent::CommandStarted {
            read: None,
            activity_id: ProviderActivityId::new("map"),
            command: "tree".to_owned(),
            cwd: None,
        }
        .into()))
        .expect("the Session hears its Provider");
    let listing = phone
        .listing_until(|listing| listing.active.len() == 1)
        .await;
    let open = phone.open(&listing.active[0].session);
    open.frame_until(|frame| can_send(frame) && frame.bar.is_some())
        .await;

    let key = phone.fingerprint();
    server.grant(&key, PeerGrantPreset::Operate.grant()).await;
    open.frame_until(|frame| !can_send(frame)).await;
    open.session.lower_posture().await.expect("lowered");
    open.frame_until(can_send).await;

    // The Turn runs out under the posture it began under.
    let refused = open.session.send("Then tidy".to_owned()).await;
    let Err(ActError::Forbidden { message }) = refused else {
        panic!("refused: {refused:?}");
    };
    assert!(message.contains("still working"), "{message}");
    assert_eq!(
        phone.window.draft(open.session.reference()).text,
        "Then tidy"
    );
    assert!(server.read(session).await.working_since().is_some());

    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_beginning_its_server_does_not_allow_stands_refused_with_nothing_to_try() {
    // It can name no posture of its Provider, so it begins no Session there
    // for a Peer held to a limit.
    let server = ServingServer::start_offering_a_model("thin-access-beginning").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    server
        .begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    phone.choose_workspace("desk", "shaman").await;
    phone
        .landing_until(|landing| landing.can_send && landing.workspace.is_some())
        .await;
    let key = phone.fingerprint();
    server.grant(&key, PeerGrantPreset::Operate.grant()).await;
    let landing = phone.landing_until(|landing| landing.tag.is_some()).await;
    assert_eq!(landing.tag.as_deref(), Some("routine limit"));

    let begun = phone.begin("Tidy the build");
    let stands = begun
        .conversation_until(|items| {
            items
                .iter()
                .any(|item| matches!(item.kind, ItemKind::Refused { .. }))
        })
        .await;
    let Some(ItemKind::Refused {
        words,
        may_have_begun,
        try_again,
    }) = stands
        .items
        .iter()
        .map(|item| item.kind.clone())
        .next_back()
    else {
        panic!("it stands refused: {:?}", stands.items);
    };
    assert!(words.starts_with("Could not create session: "), "{words}");
    assert!(!may_have_begun);
    assert_eq!(try_again, None);

    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_subagent_held_to_less_than_its_spawner_says_so_beneath_its_title() {
    let desk = ServingServer::start_hosting_an_acp_provider("thin-access-capped-desk").await;
    let lab = ServingServer::start_hosting_an_acp_provider("thin-access-capped-lab").await;
    desk.pair_with(&lab, "lab").await;
    // The desk's Agents may act on the lab, and no further than routine work.
    lab.grant(
        &desk.fingerprint(),
        PeerGrant::new(PeerCapability::ALL, PostureCeiling::Routine),
    )
    .await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let here = workspace(&holder, "desk").join(SCRIPTED);
    let there = workspace(&holder, "lab").join(SCRIPTED);
    for directory in [&here, &there] {
        std::fs::create_dir_all(directory).expect("make the Workspace");
    }
    desk.allow_all_by_default().await;
    desk.begin(&here, "Plan the week").await;
    desk.broker()
        .await
        .call(
            "spawn_subagent",
            serde_json::json!({
                "provider": "none",
                "model": "scripted",
                "name": "Parser",
                "description": "Write the parser",
                "prompt": "Write the parser.",
                "origin": "lab",
                "directory": there,
            }),
        )
        .await;

    let listing = phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.title == "Plan the week")
        })
        .await;
    let plan = listing
        .active
        .iter()
        .find(|row| row.title == "Plan the week")
        .expect("listed")
        .session
        .clone();
    let planning = phone.open(&plan);
    let sheet = planning
        .tree()
        .until(|sheet| {
            sheet
                .rows
                .iter()
                .any(|row| row.title == "Write the parser" && row.session.is_some())
        })
        .await;
    let parser = sheet
        .rows
        .into_iter()
        .find(|row| row.title == "Write the parser")
        .and_then(|row| row.session)
        .expect("it opens on the lab");
    let within = support::Window::reading(phone.window.open_session_within(parser.clone(), plan));
    let frame = within
        .frame_until(|frame| frame.tags.iter().any(|tag| tag.ends_with("(capped)")))
        .await;
    assert!(frame.place.starts_with("Parser · "), "{}", frame.place);
    assert_eq!(
        frame.tags.len(),
        1,
        "the phone itself is held to nothing there"
    );
    let id: SessionId = serde_json::from_value(serde_json::json!(
        parser.split_once('/').expect("a reference").1
    ))
    .expect("a Session");
    let posture = lab.read(id).await.session.approval_posture;
    assert!(posture.is_some_and(|posture| posture.clamped));

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}
