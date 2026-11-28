//! What the app asks of its operating system, each through a small interface of the app's own.
//!
//! A headless test cannot reach what an OS does with a request, so each service the app calls is a trait here with
//! the one implementation that calls Rune or the OS, and a recording stand-in a test hands the app in its place and
//! then asks what was requested of it. What the OS then does is for a person to check. The single-instance claim,
//! revealing a file, writing to the clipboard and the OS's light or dark appearance are here; posting and withdrawing
//! a Notification, a file dropped in, the App icon handed to Rune and opening a link follow them as the app reaches
//! them.
//!
//! A recording stand-in is compiled where the scenes are, into debug and test builds and never into a release, so a
//! scene whose handlers reach a service can be handed one as a test is.

#[cfg(any(debug_assertions, test))]
use std::cell::{Cell, RefCell};
use std::path::Path;
#[cfg(any(debug_assertions, test))]
use std::path::PathBuf;
#[cfg(any(debug_assertions, test))]
use std::rc::Rc;

use rune::{ColorScheme, Cx, Tx};

use crate::theme::Form;
use crate::window::Window;

/// The services a window and its handlers reach, each through its own interface.
pub(crate) struct Services {
    pub(crate) files: Box<dyn RevealFile>,
    pub(crate) clipboard: Box<dyn Clipboard>,
    pub(crate) appearance: Box<dyn Appearance>,
}

impl Services {
    /// The services as Rune and the OS give them.
    pub(crate) fn rune() -> Services {
        Services {
            files: Box::new(RuneFiles),
            clipboard: Box::new(RuneClipboard),
            appearance: Box::new(RuneAppearance),
        }
    }

    /// Recording stand-ins for every service, and what each records.
    #[cfg(any(debug_assertions, test))]
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "scenes take the window's own services")
    )]
    pub(crate) fn recording() -> (Services, Recorded) {
        let files = RecordingFiles::default();
        let clipboard = RecordingClipboard::default();
        let appearance = RecordingAppearance::default();
        let recorded = Recorded {
            revealed: files.revealed.clone(),
            copied: clipboard.copied.clone(),
            appearance: appearance.asked.clone(),
            unanswered: appearance.unanswered.clone(),
        };
        let services = Services {
            files: Box::new(files),
            clipboard: Box::new(clipboard),
            appearance: Box::new(appearance),
        };
        (services, recorded)
    }
}

/// Showing a file in the platform's file manager, as "Show log" does.
pub(crate) trait RevealFile {
    /// Asks for `path` to be shown, selected, in Finder, Explorer or the Linux file manager, once the handler's frame
    /// is done. It is not opened.
    fn reveal(&mut self, tx: &mut Tx, path: &Path);
}

/// Writing text to the system's clipboard, as "Copy details" does.
pub(crate) trait Clipboard {
    fn copy(&mut self, tx: &mut Tx, text: String);
}

/// The OS's light or dark appearance, which "system" follows, and the native frame's, which the app sets to the form
/// it paints in.
pub(crate) trait Appearance {
    /// The form of the OS's appearance as it stands for the view `cx` runs, or None where the OS answers none. The view
    /// runs again whenever it changes.
    fn system(&self, cx: &Cx<Window>) -> Option<Form>;

    /// Forces the window's native frame (its title bar, and on a Mac its traffic lights) into `form` once the handler
    /// is done, or with None clears what was forced, so the frame follows the OS again.
    fn force(&mut self, tx: &mut Tx, form: Option<Form>);
}

/// The appearance as Rune reads and sets it. Rune reads the OS's from the window's own event on macOS and Windows and
/// from the XDG desktop portal on Linux, and where the portal does not answer it says dark, so it always answers.
/// Forcing a form sets the window's `ColorScheme`: on Windows its title bar, on macOS its `NSWindow.appearance`, on
/// Wayland its client-side frame and on X11 `_GTK_THEME_VARIANT`. Everywhere but X11 a forced form then echoes back
/// as the OS's, which is why the window never reads the OS's while it forces one.
struct RuneAppearance;

impl Appearance for RuneAppearance {
    fn system(&self, cx: &Cx<Window>) -> Option<Form> {
        Some(Form::of_dark(cx.system_dark()))
    }

    fn force(&mut self, tx: &mut Tx, form: Option<Form>) {
        tx.set_color_scheme(match form {
            None => ColorScheme::System,
            Some(Form::Light) => ColorScheme::Light,
            Some(Form::Dark) => ColorScheme::Dark,
        });
    }
}

/// The file manager as Rune reaches it, off the UI thread once the frame is done.
struct RuneFiles;

impl RevealFile for RuneFiles {
    fn reveal(&mut self, tx: &mut Tx, path: &Path) {
        // Rune checks only the path's syntax here, and refuses only an empty one or one holding a NUL, which no log's
        // path is; what the file manager then does is the OS's.
        let _ = tx.reveal_path(path);
    }
}

/// The clipboard as Rune writes it, once the handler is done.
struct RuneClipboard;

impl Clipboard for RuneClipboard {
    fn copy(&mut self, tx: &mut Tx, text: String) {
        tx.copy(text);
    }
}

/// What the recording stand-ins were asked for, which a test reads after acting.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
pub(crate) struct Recorded {
    pub(crate) revealed: Rc<RefCell<Vec<PathBuf>>>,
    pub(crate) copied: Rc<RefCell<Vec<String>>>,
    /// Every read of the OS's appearance and every form forced, in order.
    pub(crate) appearance: Rc<RefCell<Vec<Asked>>>,
    /// Set, the OS answers no form, as a Linux desktop whose portal does not answer; otherwise it answers what Rune's
    /// runtime says, which a test sets.
    pub(crate) unanswered: Rc<Cell<bool>>,
}

/// What the appearance's stand-in was asked.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// The OS's form was read.
    Read,
    /// The native frame was forced into a form, or with None let follow the OS.
    Forced(Option<Form>),
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingAppearance {
    asked: Rc<RefCell<Vec<Asked>>>,
    unanswered: Rc<Cell<bool>>,
}

#[cfg(any(debug_assertions, test))]
impl Appearance for RecordingAppearance {
    fn system(&self, cx: &Cx<Window>) -> Option<Form> {
        self.asked.borrow_mut().push(Asked::Read);
        (!self.unanswered.get()).then(|| Form::of_dark(cx.system_dark()))
    }

    fn force(&mut self, _: &mut Tx, form: Option<Form>) {
        self.asked.borrow_mut().push(Asked::Forced(form));
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingFiles {
    revealed: Rc<RefCell<Vec<PathBuf>>>,
}

#[cfg(any(debug_assertions, test))]
impl RevealFile for RecordingFiles {
    fn reveal(&mut self, _: &mut Tx, path: &Path) {
        self.revealed.borrow_mut().push(path.to_owned());
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingClipboard {
    copied: Rc<RefCell<Vec<String>>>,
}

#[cfg(any(debug_assertions, test))]
impl Clipboard for RecordingClipboard {
    fn copy(&mut self, _: &mut Tx, text: String) {
        self.copied.borrow_mut().push(text);
    }
}

/// Holding this process as the only one of the app on its Channel.
pub(crate) trait InstanceClaim {
    /// Claims `id` for this process before any window opens. A later launch with the same id is handed to the first,
    /// which brings its window forward.
    fn claim(&mut self, id: &str) -> Claim;
}

/// What claiming the app's id came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    /// This is the first process with the id, or the first could not be reached: open a window.
    First,
    /// Another process holds the id and has been handed this launch: open no window.
    HeldElsewhere,
}

/// The claim as Rune makes it: a per-user named pipe on Windows, and a per-user socket (and the session bus) on Linux,
/// over which a later launch reaches the first. A process started from its bundle on macOS is held to one by the OS,
/// and Rune only says yes; one started outside a bundle claims a socket as Linux does.
pub(crate) struct RuneInstance;

impl InstanceClaim for RuneInstance {
    fn claim(&mut self, id: &str) -> Claim {
        if rune::single_instance(id) {
            Claim::First
        } else {
            Claim::HeldElsewhere
        }
    }
}

/// A stand-in that records every id it was asked to claim and answers as it was told to.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "no scene reaches the claim; only tests hand it in"
    )
)]
pub(crate) struct RecordingInstance {
    pub(crate) answer: Claim,
    pub(crate) claimed: Vec<String>,
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "no scene reaches the claim; only tests hand it in"
    )
)]
impl RecordingInstance {
    pub(crate) fn answering(answer: Claim) -> Self {
        Self {
            answer,
            claimed: Vec::new(),
        }
    }
}

#[cfg(any(debug_assertions, test))]
impl InstanceClaim for RecordingInstance {
    fn claim(&mut self, id: &str) -> Claim {
        self.claimed.push(id.to_owned());
        self.answer
    }
}
