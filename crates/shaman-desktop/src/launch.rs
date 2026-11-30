//! What a launch of the executable comes to before any window: refusing what it was given, leaving the launch to a
//! window already open on its Channel, opening one, or opening one that says the app runs from a path that does not
//! last.

use shaman_managed_client::channel::Channel;

use crate::lasting::DoesNotLast;
use crate::os::{AppIdHandover, Claim, InstanceClaim};

/// The app's id on the release Channel: the macOS bundle id, the Windows `AppUserModelId`, the Linux app id and
/// desktop entry, and the single-instance id. Every other Channel's id is this with the Channel after it.
///
/// Do not change this lightly: it identifies the app to the OS (notification settings, taskbar grouping, single
/// instance, and desktop entries) across upgrades.
const APP_ID: &str = "ai.shaman.desktop";

/// What a launch comes to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Launch {
    /// It was given what it does not take. The message says what, and no window opens.
    Refuse(String),
    /// A window of the app is already open on this Channel and has been handed the launch.
    Leave,
    /// Open the window, on this Channel, and start its Server where `serves`: a window that only poses a scene
    /// reaches no Server, so looking at a state never attaches to, starts or replaces the one its user works with.
    Open { channel: Channel, serves: bool },
    /// Open the window on this Channel saying the app runs from a path that does not last, and nothing more: it
    /// claims nothing, so the app opened again from a path that lasts is not handed to this window, and it neither
    /// starts a Server nor attaches to one already running.
    DoesNotLast { channel: Channel, why: DoesNotLast },
}

/// Decides a launch from what it was given and the Channel it serves.
///
/// `arguments` are what Rune left the app: in a debug build every argument but Rune's own flags, and in a release
/// build, where Rune's `tooling` is off, every argument. The app takes none of its own, so any one is refused, and
/// `__server` and `__keep-server` are refused as any other: only `shaman` serves or keeps a Server. `channel` is the
/// Channel as `shaman` chooses it (`Channel::from_environment`), or why none could be chosen. A run that `poses` a
/// scene, headless (Rune's `--snap`, `--tree`, `--list-scenes`) or in a window (`--scene` alone), claims nothing, so
/// it never hands itself to a window already open, and starts no Server. Any other is asked whether the path the app
/// runs from lasts, `does_not_last`, before anything is claimed.
pub(crate) fn launch(
    arguments: &[String],
    channel: Result<Channel, String>,
    poses: bool,
    does_not_last: impl FnOnce() -> Option<DoesNotLast>,
    instance: &mut dyn InstanceClaim,
) -> Launch {
    if let Some(argument) = arguments.first() {
        return Launch::Refuse(format!(
            "shaman-desktop takes no arguments of its own, and was given {argument:?}"
        ));
    }
    let channel = match channel {
        Ok(channel) => channel,
        Err(error) => {
            return Launch::Refuse(format!(
                "shaman-desktop cannot serve the channel {} names: {error}",
                Channel::ENVIRONMENT_VARIABLE
            ));
        }
    };
    if poses {
        return Launch::Open {
            channel,
            serves: false,
        };
    }
    if let Some(why) = does_not_last() {
        return Launch::DoesNotLast { channel, why };
    }
    if instance.claim(&app_id(&channel)) == Claim::HeldElsewhere {
        return Launch::Leave;
    }
    Launch::Open {
        channel,
        serves: true,
    }
}

/// Whether a run poses the window for a look rather than serving: Rune's headless tooling, or a scene named for a
/// window (`--scene NAME` without `--snap`), whose state real events from a Server would move on at once.
pub(crate) fn poses(headless: bool, scene: Option<&str>) -> bool {
    headless || scene.is_some()
}

/// The app's id on `channel`: `ai.shaman.desktop` on the release Channel, and `ai.shaman.desktop.<channel>` on any
/// other Channel. Shared by the single-instance claim, Windows' `AppUserModelId`, and Linux's desktop entry id. A
/// Channel's name holds nothing an id may not.
pub(crate) fn app_id(channel: &Channel) -> String {
    if channel.is_release() {
        APP_ID.to_owned()
    } else {
        format!("{APP_ID}.{}", channel.as_str())
    }
}

/// Hands `handover` the application id for `channel` (`ai.shaman.desktop` on the release Channel,
/// `ai.shaman.desktop.<channel>` elsewhere) before Rune opens any window.
///
/// Do not change the release id (`ai.shaman.desktop`) lightly: Linux compositors (Wayland `app_id`, X11 `WM_CLASS`)
/// and the XDG Desktop Portal match the window to `ai.shaman.desktop.desktop` and its icons by this id.
pub(crate) fn hand_app_id(channel: &Channel, handover: &mut dyn AppIdHandover) {
    handover.hand(&app_id(channel));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::RecordingInstance;

    /// The Channel chosen as `shaman` chooses it from `named`, as `SHAMAN_CHANNEL` would name it.
    fn chosen(named: Option<&str>) -> Result<Channel, String> {
        Channel::chosen(named.map(str::to_owned)).map_err(|error| format!("{error:#}"))
    }

    fn open(named: Option<&str>, instance: &mut RecordingInstance) -> Launch {
        launch(&[], chosen(named), false, lasts, instance)
    }

    fn lasts() -> Option<DoesNotLast> {
        None
    }

    fn unread() -> Option<DoesNotLast> {
        panic!("where the app runs from is not asked")
    }

    #[test]
    fn an_argument_is_refused_before_anything_is_claimed() {
        for argument in ["--bogus", "__server", "__keep-server", "file.txt"] {
            let mut instance = RecordingInstance::answering(Claim::First);
            let launched = launch(
                &[argument.to_owned()],
                chosen(None),
                false,
                unread,
                &mut instance,
            );
            let Launch::Refuse(message) = launched else {
                panic!("{argument} was not refused: {launched:?}");
            };
            assert!(message.contains(argument), "{message}");
            assert!(
                instance.claimed.is_empty(),
                "{argument} claimed {:?}",
                instance.claimed
            );
        }
    }

    #[test]
    fn the_claimed_id_carries_the_channel() {
        let mut instance = RecordingInstance::answering(Claim::First);
        open(Some("release"), &mut instance);
        open(Some("debug"), &mut instance);
        open(Some("issue-855"), &mut instance);
        assert_eq!(
            instance.claimed,
            [
                "ai.shaman.desktop",
                "ai.shaman.desktop.debug",
                "ai.shaman.desktop.issue-855"
            ]
        );
    }

    #[test]
    fn a_channel_shaman_would_refuse_is_refused_before_anything_is_claimed() {
        let mut instance = RecordingInstance::answering(Claim::First);
        let launched = open(Some("my channel"), &mut instance);
        let Launch::Refuse(message) = launched else {
            panic!("the channel was not refused: {launched:?}");
        };
        assert!(message.contains("SHAMAN_CHANNEL"), "{message}");
        assert!(instance.claimed.is_empty(), "{:?}", instance.claimed);
    }

    #[test]
    fn with_no_channel_named_the_build_chooses_it_as_shaman_does() {
        let mut instance = RecordingInstance::answering(Claim::First);
        assert_eq!(
            open(None, &mut instance),
            Launch::Open {
                channel: Channel::chosen(None).unwrap(),
                serves: true,
            }
        );
    }

    #[test]
    fn a_window_already_open_on_the_channel_takes_the_launch() {
        let mut instance = RecordingInstance::answering(Claim::HeldElsewhere);
        assert_eq!(open(Some("debug"), &mut instance), Launch::Leave);
    }

    #[test]
    fn a_run_that_poses_a_scene_claims_nothing_and_starts_no_server() {
        let mut instance = RecordingInstance::answering(Claim::HeldElsewhere);
        let launched = launch(&[], chosen(Some("debug")), true, unread, &mut instance);
        assert_eq!(
            launched,
            Launch::Open {
                channel: Channel::new("debug").unwrap(),
                serves: false,
            }
        );
        assert!(instance.claimed.is_empty());
    }

    #[test]
    fn a_path_that_does_not_last_claims_nothing_and_starts_no_server() {
        let mut instance = RecordingInstance::answering(Claim::HeldElsewhere);
        let launched = launch(
            &[],
            chosen(Some("debug")),
            false,
            || Some(DoesNotLast::DiskImage),
            &mut instance,
        );
        assert_eq!(
            launched,
            Launch::DoesNotLast {
                channel: Channel::new("debug").unwrap(),
                why: DoesNotLast::DiskImage,
            }
        );
        assert!(instance.claimed.is_empty(), "{:?}", instance.claimed);
    }

    #[test]
    fn a_path_that_does_not_last_is_asked_after_what_the_launch_was_given() {
        let mut instance = RecordingInstance::answering(Claim::First);
        let launched = launch(
            &["--bogus".to_owned()],
            chosen(None),
            false,
            unread,
            &mut instance,
        );
        assert!(matches!(launched, Launch::Refuse(_)));
        let launched = launch(
            &[],
            chosen(Some("my channel")),
            false,
            unread,
            &mut instance,
        );
        assert!(matches!(launched, Launch::Refuse(_)));
    }

    #[test]
    fn a_scene_named_for_a_window_poses_it() {
        assert!(poses(false, Some("start-failed")));
        assert!(poses(true, None));
        assert!(!poses(false, None));
    }

    #[test]
    fn hand_app_id_passes_release_id_and_channel_ids() {
        use crate::os::RecordingAppId;

        let mut handover = RecordingAppId::default();
        for name in ["release", "debug", "work"] {
            hand_app_id(&Channel::new(name).unwrap(), &mut handover);
        }
        assert_eq!(
            handover.handed,
            [
                "ai.shaman.desktop",
                "ai.shaman.desktop.debug",
                "ai.shaman.desktop.work",
            ]
        );
    }
}
