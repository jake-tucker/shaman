//! What a launch of the executable comes to before any window: refusing what it was given, leaving the launch to a
//! window already open on its Channel, or opening one.

use crate::os::{Claim, InstanceClaim};

/// The Channel a build that names none serves, as `shaman` chooses it.
pub(crate) const RELEASE_CHANNEL: &str = "release";

/// The app's id on the release Channel. Every other Channel's id is this with the Channel after it.
const APP_ID: &str = "ai.shaman.desktop";

/// What a launch comes to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Launch {
    /// It was given what it does not take. The message says what, and no window opens.
    Refuse(String),
    /// A window of the app is already open on this Channel and has been handed the launch.
    Leave,
    /// Open the window, on this Channel.
    Open { channel: String },
}

/// Decides a launch from what it was given and the Channel it serves.
///
/// `arguments` are what Rune left the app: in a debug build every argument but Rune's own flags, and in a release
/// build, where Rune's `tooling` is off, every argument. The app takes none of its own, so any one is refused, and
/// `__server` and `__keep-server` are refused as any other: only `shaman` serves or keeps a Server. `channel` is
/// `SHAMAN_CHANNEL` where it is set. A headless run (Rune's `--snap`, `--tree`, `--list-scenes`) opens no window and
/// claims nothing, so it never hands itself to a window already open.
pub(crate) fn launch(
    arguments: &[String],
    channel: Option<String>,
    headless: bool,
    instance: &mut dyn InstanceClaim,
) -> Launch {
    if let Some(argument) = arguments.first() {
        return Launch::Refuse(format!(
            "shaman-desktop takes no arguments of its own, and was given {argument:?}"
        ));
    }
    let channel = chosen_channel(channel);
    if !headless && instance.claim(&instance_id(&channel)) == Claim::HeldElsewhere {
        return Launch::Leave;
    }
    Launch::Open { channel }
}

/// The Channel as `shaman` chooses it: `SHAMAN_CHANNEL`, else `debug` in a debug build and `release` in a release one.
fn chosen_channel(from_environment: Option<String>) -> String {
    from_environment.unwrap_or_else(|| {
        if cfg!(debug_assertions) {
            "debug".to_owned()
        } else {
            RELEASE_CHANNEL.to_owned()
        }
    })
}

/// The id a window of the app on `channel` claims, so a second launch finds only a window of its own Channel. Every
/// character of the Channel but letters, digits, `.`, `-` and `_` becomes `-`, so the id is a name Linux's session bus
/// and a socket's path both take.
fn instance_id(channel: &str) -> String {
    if channel == RELEASE_CHANNEL {
        return APP_ID.to_owned();
    }
    let channel: String = channel
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{APP_ID}.{channel}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::RecordingInstance;

    fn open(channel: Option<&str>, instance: &mut RecordingInstance) -> Launch {
        launch(&[], channel.map(str::to_owned), false, instance)
    }

    #[test]
    fn an_argument_is_refused_before_anything_is_claimed() {
        for argument in ["--bogus", "__server", "__keep-server", "file.txt"] {
            let mut instance = RecordingInstance::answering(Claim::First);
            let launched = launch(&[argument.to_owned()], None, false, &mut instance);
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
    fn a_channel_takes_only_what_an_id_may_hold() {
        let mut instance = RecordingInstance::answering(Claim::First);
        open(Some("my channel/ü.v2_x"), &mut instance);
        assert_eq!(instance.claimed, ["ai.shaman.desktop.my-channel--.v2_x"]);
    }

    #[test]
    fn with_no_channel_named_the_build_chooses_it_as_shaman_does() {
        let mut instance = RecordingInstance::answering(Claim::First);
        let launched = open(None, &mut instance);
        let expected = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        assert_eq!(
            launched,
            Launch::Open {
                channel: expected.to_owned()
            }
        );
    }

    #[test]
    fn a_window_already_open_on_the_channel_takes_the_launch() {
        let mut instance = RecordingInstance::answering(Claim::HeldElsewhere);
        assert_eq!(open(Some("debug"), &mut instance), Launch::Leave);
    }

    #[test]
    fn a_headless_run_claims_nothing() {
        let mut instance = RecordingInstance::answering(Claim::HeldElsewhere);
        let launched = launch(&[], Some("debug".to_owned()), true, &mut instance);
        assert_eq!(
            launched,
            Launch::Open {
                channel: "debug".to_owned()
            }
        );
        assert!(instance.claimed.is_empty());
    }
}
