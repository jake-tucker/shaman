//! Headless Rune tests holding what the desktop app offers of a Session's Provider to what the Provider's catalog
//! declares it can do (ADR-0091): a Provider taking no steer queues a working Turn's Prompts and offers no "Steer now";
//! the Command Palette dims "Compact context" and "Move session" by what the Provider declares; an image is refused
//! naming a Provider taking none; and an ACP Provider on a paired Remote is drawn by the plug as one on this machine is.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::client::CANNOT_MOVE;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::ManagedEvent;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AgentSelection, ManualCompaction, ModelCatalog, ModelId, Outlook, PromptDelivery,
    ProviderCapabilities, ProviderCatalogStatus, ProviderId, ProviderKind, ProviderModelCatalog,
    SessionReference, SessionSnapshot,
};

use crate::composer::QUEUE;
use crate::composer::queue::card_steer_key;
use crate::fixtures;
use crate::palette::palette_row_reason_key;
use crate::testing::{asked, find, hand, opened, press, running, text_of, within};
use crate::window::Window;

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

const BARE: Mods = Mods {
    shift: false,
    cmd: false,
    alt: false,
    ctrl: false,
    logo: false,
};

fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0);
    }
}

/// `origin`'s Server lists Gemini as an ACP Provider declaring `capabilities`.
fn hear_gemini(rt: &mut Runtime<Window>, origin: Outlook, capabilities: ProviderCapabilities) {
    hand(
        rt,
        RuntimeEvent::Catalog {
            origin,
            event: ManagedEvent::ModelCatalog(ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("gemini"),
                    display_name: "Gemini".to_owned(),
                    models: Vec::new(),
                    status: ProviderCatalogStatus::Fresh,
                    approval_posture: None,
                    kind: Some(ProviderKind::Acp),
                    capabilities: Some(capabilities),
                }],
            }),
        },
    );
    settle(rt);
}

fn on_gemini(mut snapshot: SessionSnapshot) -> SessionSnapshot {
    snapshot.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("gemini"),
        model: ModelId::new("gemini-pro"),
        options: Vec::new(),
    });
    snapshot
}

/// A window with `snapshot`, this machine's, open in it.
fn open_session(snapshot: &SessionSnapshot) -> (Runtime<Window>, Replies) {
    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("window asks for Sessions");
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request,
            sessions: vec![fixtures::listed(&snapshot.session, &snapshot.title)],
        },
    );
    let reference = SessionReference::new(Outlook::Local, snapshot.session.id);
    press(&mut rt, &crate::sessions::key_of(&reference));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut rt);
    asked(&mut replies);
    (rt, replies)
}

fn type_text(rt: &mut Runtime<Window>, text: &str) {
    rt.update(|w, _| {
        w.composer.focused = true;
        w.composer.insert(text);
        w.composed();
    });
    settle(rt);
}

fn admitted(replies: &mut Replies) -> Vec<PromptDelivery> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { request, .. }) => Some(request.delivery),
            _ => None,
        })
        .collect()
}

#[test]
fn a_working_turn_of_a_provider_taking_no_steer_queues_what_return_sends_and_offers_no_steer_now() {
    let mut snapshot = on_gemini(fixtures::snapshot(&fixtures::session(), "Queue only"));
    fixtures::still_working(&mut snapshot);
    let queued = shaman_protocol::Prompt {
        id: shaman_protocol::PromptId::new(),
        text: "Waiting already".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        admission_order: shaman_protocol::PromptOrder(9),
        status: shaman_protocol::PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    };
    snapshot.prompts.push(queued.clone());
    let (mut rt, mut replies) = open_session(&snapshot);
    hear_gemini(
        &mut rt,
        Outlook::Local,
        ProviderCapabilities {
            supports_steer: false,
            ..ProviderCapabilities::default()
        },
    );

    type_text(&mut rt, "and also");
    assert_eq!(text_of(&rt, "composer-button"), QUEUE);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: BARE,
    });
    settle(&mut rt);
    assert_eq!(admitted(&mut replies), [PromptDelivery::Queue]);

    // The queued card offers no "Steer now", even under the pointer.
    let (x, y) = rt
        .find(&crate::composer::queue::card_key(queued.id))
        .expect("the queued prompt's card is drawn");
    rt.pointer_move(x, y);
    rt.frame(0.0);
    assert!(find(&rt, &card_steer_key(queued.id)).is_none());
}

#[test]
fn the_palette_dims_compact_and_move_by_what_the_sessions_provider_declares() {
    let snapshot = on_gemini(fixtures::snapshot(&fixtures::session(), "Fixed in place"));
    let (mut rt, _) = open_session(&snapshot);
    hear_gemini(
        &mut rt,
        Outlook::Local,
        ProviderCapabilities {
            supports_move: false,
            manual_compaction: ManualCompaction::Unsupported,
            ..ProviderCapabilities::default()
        },
    );
    rt.update(|w, _| {
        let _ = w.open_palette();
    });
    settle(&mut rt);
    assert_eq!(
        text_of(
            &rt,
            &palette_row_reason_key(SemanticCommandId::SessionCompact)
        ),
        "Gemini compacts only when it chooses to, so it can't be asked to compact now"
    );
    assert_eq!(
        text_of(&rt, &palette_row_reason_key(SemanticCommandId::SessionMove)),
        CANNOT_MOVE
    );
}

#[test]
fn an_image_is_refused_before_it_is_attached_naming_a_provider_that_takes_none() {
    let snapshot = on_gemini(fixtures::snapshot(&fixtures::session(), "No images"));
    let (mut rt, mut replies) = open_session(&snapshot);
    hear_gemini(
        &mut rt,
        Outlook::Local,
        ProviderCapabilities {
            supports_image_attachments: false,
            ..ProviderCapabilities::default()
        },
    );
    rt.update(|w, _| w.attach_picture_bytes(b"\x89PNG\r\n\x1a\nshot".to_vec()));
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Gemini takes no images, so this one can't be attached"
    );
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::UploadAttachment { .. }))),
        "nothing is uploaded"
    );
}

/// The composer's reading leads with the plug for an ACP Provider its Origin's catalog lists, on this machine or a
/// paired Remote alike, and with no glyph where that Origin's catalog says nothing of it.
#[test]
fn an_acp_provider_is_drawn_by_the_plug_as_its_origins_catalog_says() {
    let snapshot = on_gemini(fixtures::snapshot(&fixtures::session(), "Plugged in"));
    let (mut rt, _) = open_session(&snapshot);
    let plug = shaman_icons::ACP_PROVIDER.to_string();
    let drawn = |rt: &Runtime<Window>| {
        within(rt, "composer-agent-reading")
            .into_iter()
            .any(|element| element.text.as_deref() == Some(plug.as_str()))
    };
    // A paired Remote listing it says nothing of this machine's Session.
    hear_gemini(
        &mut rt,
        Outlook::Remote("studio".to_owned()),
        ProviderCapabilities::default(),
    );
    assert!(!drawn(&rt));
    hear_gemini(&mut rt, Outlook::Local, ProviderCapabilities::default());
    assert!(drawn(&rt));
}

/// The Landing turned to a paired Remote draws the Remote's ACP Provider by the plug, from the Remote's own catalog.
#[test]
fn a_paired_remotes_acp_provider_is_drawn_by_the_plug_on_the_landing() {
    let mut rt = opened().rt;
    let _replies = running(&mut rt);
    let studio = Outlook::Remote("studio".to_owned());
    hear_gemini(&mut rt, studio.clone(), ProviderCapabilities::default());
    rt.update(move |w, _| w.turn_outlook(studio));
    rt.update(|w, _| {
        let _ = w.apply(shaman_client_model::entrance::ClientEvent::Reader(
            shaman_client_model::entrance::ReaderAct::ChooseAgentSelection(AgentSelection {
                provider: ProviderId::new("gemini"),
                model: ModelId::new("gemini-pro"),
                options: Vec::new(),
            }),
        ));
    });
    settle(&mut rt);
    let plug = shaman_icons::ACP_PROVIDER.to_string();
    assert!(
        within(&rt, "composer-agent-reading")
            .into_iter()
            .any(|element| element.text.as_deref() == Some(plug.as_str())),
        "the plug leads the reading"
    );
}

/// The Model picker on a paired Remote heads that Remote's ACP Provider with the plug, from the Remote's own catalog.
#[test]
fn a_paired_remotes_acp_provider_heads_its_models_with_the_plug_in_the_model_picker() {
    let mut rt = opened().rt;
    let _replies = running(&mut rt);
    let studio = Outlook::Remote("studio".to_owned());
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: ManagedEvent::ModelCatalog(ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("gemini"),
                    display_name: "Gemini".to_owned(),
                    models: vec![shaman_protocol::ModelDescriptor {
                        id: ModelId::new("gemini-pro"),
                        provider: ProviderId::new("gemini"),
                        display_name: "Gemini Pro".to_owned(),
                        description: String::new(),
                        is_default: true,
                        availability: shaman_protocol::ModelAvailability::Available,
                        options: Vec::new(),
                        details: shaman_protocol::ModelDetails::default(),
                    }],
                    status: ProviderCatalogStatus::Fresh,
                    approval_posture: None,
                    kind: Some(ProviderKind::Acp),
                    capabilities: Some(ProviderCapabilities::default()),
                }],
            }),
        },
    );
    rt.update(move |w, _| w.turn_outlook(studio));
    settle(&mut rt);
    rt.update(|w, _| w.open_model_picker());
    settle(&mut rt);
    let plug = shaman_icons::ACP_PROVIDER.to_string();
    assert!(
        within(&rt, "model-picker-provider-gemini")
            .into_iter()
            .any(|element| element.text.as_deref() == Some(plug.as_str())),
        "the plug heads the Remote's ACP Provider"
    );
}
