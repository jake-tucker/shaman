//! What the app asks of its operating system, each through a small interface of the app's own.
//!
//! A headless test cannot reach what an OS does with a request, so each service the app calls is a trait here with
//! the one implementation that calls Rune or the OS, and a recording stand-in a test hands the app in its place and
//! then asks what was requested of it. What the OS then does is for a person to check. The single-instance claim,
//! the App icon handed to Rune, revealing a file, writing to the clipboard, opening a link, the OS's light or dark
//! appearance, quitting, updating the macOS menu bar, posting and withdrawing Notifications, inspecting and reading
//! dropped files, hosting isolated interactive visuals inside Rune [`NativeView`] slots, and what the OS says of the
//! path the app runs from are here. What the OS says of a
//! path is only read, never asked to do anything, so its stand-in, [`PosedPaths`], answers as a test poses it and
//! records nothing.
//!
//! A recording stand-in is compiled where the scenes are, into debug and test builds and never into a release, so a
//! scene whose handlers reach a service can be handed one as a test is.

#[cfg(any(debug_assertions, test))]
use std::cell::RefCell;
#[cfg(any(debug_assertions, test))]
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(any(debug_assertions, test))]
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(any(debug_assertions, test))]
use rune::NativeViewId;
use rune::{ClipboardContent, ClipboardImage, ColorScheme, Env, FileDialogOptions, NativeView, Tx};
use shaman_client_model::attachments::{
    IMAGE_SNIFF_BYTES, is_supported_image_extension, is_supported_image_magic,
};
use shaman_client_model::visuals::VisualDocumentBundle;
use shaman_protocol::MAX_ATTACHMENT_BYTES;

use crate::menu_bar::MenuEntry;
use crate::notifications::NotificationPoster;
use crate::theme::Form;
use crate::visuals::VisualKey;
use crate::visuals::theme_css::VisualThemeCss;

/// The name this machine reports when pairing. Read it once when opening a window.
pub(crate) trait Hostname {
    fn read(&self) -> String;
}

struct OsHostname;

impl Hostname for OsHostname {
    fn read(&self) -> String {
        shaman_pairing::machine_hostname()
    }
}

#[cfg(any(debug_assertions, test))]
struct PosedHostname;

#[cfg(any(debug_assertions, test))]
impl Hostname for PosedHostname {
    fn read(&self) -> String {
        "Desk".to_owned()
    }
}

/// The services a window and its handlers reach, each through its own interface.
pub(crate) struct Services {
    pub(crate) hostname: Box<dyn Hostname>,
    pub(crate) files: Box<dyn RevealFile>,
    pub(crate) save_file: Box<dyn SaveFile>,
    pub(crate) drops: Box<dyn FileDrop>,
    pub(crate) clipboard: Box<dyn Clipboard>,
    pub(crate) links: Box<dyn OpenLink>,
    pub(crate) appearance: Box<dyn Appearance>,
    pub(crate) quit: Box<dyn Quit>,
    pub(crate) window: Box<dyn BringForward>,
    pub(crate) menu_bar: Box<dyn MenuBar>,
    pub(crate) notifications: Arc<NotificationPoster>,
    pub(crate) visual_host: Box<dyn VisualHost>,
}

/// Slots the app binds to its Rune `AppHandle` once the window is built.
pub(crate) struct WindowSlots {
    pub(crate) focus: WindowFocusSlot,
    #[cfg(target_os = "macos")]
    pub(crate) menu_bar: MenuBarSlot,
}

/// A callback bound to the Rune window handle that brings the window forward, carrying any Linux XDG activation token.
type FocusCallback = Box<dyn Fn(Option<String>) + Send>;

/// A slot the app binds to its Rune window handle once the window is built, so [`Services::window`] can bring it
/// forward (for example when a Notification is clicked).
#[derive(Clone, Default)]
pub(crate) struct WindowFocusSlot(Arc<Mutex<Option<FocusCallback>>>);

impl WindowFocusSlot {
    pub(crate) fn bind(&self, focus: impl Fn(Option<String>) + Send + 'static) {
        *self.0.lock().unwrap() = Some(Box::new(focus));
    }
}

/// A callback bound to the Rune window handle on macOS that replaces the application menu bar's custom items.
#[cfg(target_os = "macos")]
type MenuBarCallback = Box<dyn Fn(&[MenuEntry]) -> bool + Send>;

/// A slot the app binds to its Rune window handle on macOS so [`Services::menu_bar`] can call `AppHandle::set_menu`.
#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
pub(crate) struct MenuBarSlot(Arc<Mutex<Option<MenuBarCallback>>>);

#[cfg(target_os = "macos")]
impl MenuBarSlot {
    pub(crate) fn bind(&self, set: impl Fn(&[MenuEntry]) -> bool + Send + 'static) {
        *self.0.lock().unwrap() = Some(Box::new(set));
    }
}

impl Services {
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn for_scene(self) -> Self {
        Self {
            hostname: Box::new(PosedHostname),
            ..self
        }
    }

    /// The services as Rune and the OS give them, sharing the process's one Notification `poster`, with slots to bind
    /// the window handle once built.
    pub(crate) fn rune(poster: Arc<NotificationPoster>) -> (Services, WindowSlots) {
        let focus = WindowFocusSlot::default();
        #[cfg(target_os = "macos")]
        let menu_bar_slot = MenuBarSlot::default();
        #[cfg(target_os = "macos")]
        let menu_bar: Box<dyn MenuBar> = Box::new(RuneMenuBar(menu_bar_slot.clone()));
        #[cfg(not(target_os = "macos"))]
        let menu_bar: Box<dyn MenuBar> = Box::new(NoopMenuBar);
        #[cfg(target_os = "macos")]
        let visual_host: Box<dyn VisualHost> =
            Box::new(crate::visuals::macos::MacOsVisualHost::new());
        #[cfg(target_os = "windows")]
        let visual_host: Box<dyn VisualHost> =
            Box::new(crate::visuals::windows::WindowsVisualHost::new());
        #[cfg(target_os = "linux")]
        let visual_host: Box<dyn VisualHost> =
            Box::new(crate::visuals::linux::LinuxVisualHost::new());
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        let visual_host: Box<dyn VisualHost> = Box::new(UnavailableVisualHost::new(
            "Interactive visuals are not available on this platform yet.",
        ));
        let services = Services {
            hostname: Box::new(OsHostname),
            files: Box::new(RuneFiles),
            save_file: Box::new(RuneSaveFile),
            drops: Box::new(OsFileDrop),
            clipboard: Box::new(RuneClipboard),
            links: Box::new(RuneLinks),
            appearance: Box::new(RuneAppearance),
            quit: Box::new(RuneQuit),
            window: Box::new(RuneBringForward(focus.clone())),
            menu_bar,
            notifications: poster,
            visual_host,
        };
        let slots = WindowSlots {
            focus,
            #[cfg(target_os = "macos")]
            menu_bar: menu_bar_slot,
        };
        (services, slots)
    }

    /// Recording stand-ins for every service, and what each records.
    #[cfg(any(debug_assertions, test))]
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "scenes take the window's own services")
    )]
    pub(crate) fn recording() -> (Services, Recorded) {
        let (notifications, recorded_notifications) = RecordingNotifications::new();
        let poster = NotificationPoster::new(Box::new(notifications), false);
        Self::recording_with_poster(poster, recorded_notifications)
    }

    /// Recording stand-ins sharing an existing process Notification `poster` (so two windows over one Server call into
    /// the same poster and stand-in).
    #[cfg(any(debug_assertions, test))]
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "only tests share one recording poster across windows"
        )
    )]
    pub(crate) fn recording_with_poster(
        poster: Arc<NotificationPoster>,
        recorded_notifications: RecordedNotifications,
    ) -> (Services, Recorded) {
        let files = RecordingFiles::default();
        let save_file = RecordingSaveFile::default();
        let drops = RecordingFileDrop::default();
        let clipboard = RecordingClipboard::default();
        let links = RecordingLinks::default();
        let appearance = RecordingAppearance::default();
        let quit = RecordingQuit::default();
        let window = RecordingBringForward::default();
        let menu_bar = RecordingMenuBar::default();
        let (visual_host, recorded_visual_host) = RecordingVisualHost::new();
        let recorded = Recorded {
            revealed: files.revealed.clone(),
            save_requests: save_file.requests.clone(),
            posed_saves: save_file.posed.clone(),
            dropped_files: drops.dropped.clone(),
            drop_hovers: drops.hovers.clone(),
            posed_files: drops.posed.clone(),
            copied: clipboard.copied.clone(),
            #[cfg(test)]
            fail_invite: clipboard.fail_invite.clone(),
            copied_images: clipboard.copied_images.clone(),
            #[cfg(test)]
            fail_links: links.fail.clone(),
            opened: links.opened.clone(),
            forced_or_read: appearance.forced_or_read.clone(),
            quits: quit.quits.clone(),
            brought_forward: window.brought_forward.clone(),
            activation_tokens: window.activation_tokens.clone(),
            menus: menu_bar.menus.clone(),
            notifications: recorded_notifications,
            visual_host: recorded_visual_host,
        };
        let services = Services {
            hostname: Box::new(PosedHostname),
            files: Box::new(files),
            save_file: Box::new(save_file),
            drops: Box::new(drops),
            clipboard: Box::new(clipboard),
            links: Box::new(links),
            appearance: Box::new(appearance),
            quit: Box::new(quit),
            window: Box::new(window),
            menu_bar: Box::new(menu_bar),
            notifications: poster,
            visual_host: Box::new(visual_host),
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

/// What inspecting and reading a dropped or pasted file yields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DroppedFileRead {
    /// A PNG, JPEG, GIF, or WebP picture read within the Server's size cap.
    Picture(Vec<u8>),
    /// A PNG, JPEG, GIF, or WebP picture exceeding the Server's size cap.
    PictureTooLarge { byte_length: usize },
    /// Any other file (or directory), whose path is written into the draft.
    OtherFile,
    /// Reading a picture file failed (e.g. permissions or I/O error).
    Unreadable(String),
}

/// Inspecting and reading files dropped into the window (or pasted from a file manager), behind an interface of the
/// app's own so headless tests can drive and record every hover and drop without touching real OS drag-and-drop.
pub(crate) trait FileDrop {
    /// Records a file drag hover state over the main view (`Some(paths)` when hovering, `None` when leaving/dropping).
    fn hover(&mut self, paths: Option<&[PathBuf]>);

    /// Cheaply checks during drag hover whether `path` is a supported picture (sniffs the leading magic bytes where
    /// readable, falling back to its extension).
    fn peek_is_image(&self, path: &Path) -> bool;

    /// Classifies and reads `path` when dropped or pasted from a file manager, sniffing magic bytes and enforcing the
    /// per-Attachment size cap before reading into memory.
    fn take_file(&mut self, path: &Path) -> DroppedFileRead;
}

/// The real OS filesystem implementation for dropped and file-manager-pasted files.
struct OsFileDrop;

impl OsFileDrop {
    fn read_head(path: &Path) -> std::io::Result<([u8; IMAGE_SNIFF_BYTES], usize)> {
        let mut file = std::fs::File::open(path)?;
        let mut buf = [0u8; IMAGE_SNIFF_BYTES];
        let mut total = 0;
        while total < buf.len() {
            let n = file.read(&mut buf[total..])?;
            if n == 0 {
                break;
            }
            total += n;
        }
        Ok((buf, total))
    }

    fn peek_disk(path: &Path) -> bool {
        let path = dunce::simplified(path);
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => false,
            Ok(_) => match Self::read_head(path) {
                Ok((head, n)) => is_supported_image_magic(&head[..n]),
                Err(_) => is_supported_image_extension(path),
            },
            Err(_) => is_supported_image_extension(path),
        }
    }

    fn unreadable_or_other(path: &Path, err: std::io::Error) -> DroppedFileRead {
        if is_supported_image_extension(path) {
            DroppedFileRead::Unreadable(err.to_string())
        } else {
            DroppedFileRead::OtherFile
        }
    }

    fn take_disk(path: &Path) -> DroppedFileRead {
        let path = dunce::simplified(path);
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) => return Self::unreadable_or_other(path, err),
        };
        if meta.is_dir() {
            return DroppedFileRead::OtherFile;
        }
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(err) => return Self::unreadable_or_other(path, err),
        };
        let mut head = [0u8; IMAGE_SNIFF_BYTES];
        let mut head_len = 0;
        while head_len < head.len() {
            match file.read(&mut head[head_len..]) {
                Ok(0) => break,
                Ok(n) => head_len += n,
                Err(err) => return Self::unreadable_or_other(path, err),
            }
        }
        if !is_supported_image_magic(&head[..head_len]) {
            return DroppedFileRead::OtherFile;
        }
        let declared_len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
        if declared_len > MAX_ATTACHMENT_BYTES {
            return DroppedFileRead::PictureTooLarge {
                byte_length: declared_len,
            };
        }
        let mut bytes = Vec::with_capacity(declared_len.max(head_len));
        bytes.extend_from_slice(&head[..head_len]);
        let limit = u64::try_from(MAX_ATTACHMENT_BYTES + 1 - head_len).unwrap_or(0);
        if let Err(err) = file.take(limit).read_to_end(&mut bytes) {
            return DroppedFileRead::Unreadable(err.to_string());
        }
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return DroppedFileRead::PictureTooLarge {
                byte_length: bytes.len(),
            };
        }
        DroppedFileRead::Picture(bytes)
    }
}

impl FileDrop for OsFileDrop {
    fn hover(&mut self, _paths: Option<&[PathBuf]>) {}

    fn peek_is_image(&self, path: &Path) -> bool {
        Self::peek_disk(path)
    }

    fn take_file(&mut self, path: &Path) -> DroppedFileRead {
        Self::take_disk(path)
    }
}

/// Specification for a user-initiated native Save dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SaveFileRequest {
    pub(crate) title: String,
    pub(crate) file_name: String,
    pub(crate) filter_name: String,
    pub(crate) extension: String,
}

/// Outcome of a user-initiated file save operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SaveOutcome {
    Saved(PathBuf),
    Cancelled,
    Failed(String),
}

/// Callback invoked once a native Save dialog and file write finish.
pub(crate) type SaveDoneCallback =
    Box<dyn FnOnce(&mut crate::window::Window, SaveOutcome, &mut Tx)>;

/// Presenting a native Save dialog and writing exported bytes to the chosen path.
pub(crate) trait SaveFile {
    /// Requests a Save dialog for `request` and writes `bytes` to the chosen destination.
    ///
    /// Returns `Some(outcome)` immediately when a recording stand-in resolves synchronously,
    /// or `None` when the OS dialog will report back on a later frame via `on_done`.
    fn save(
        &mut self,
        tx: &mut Tx,
        request: SaveFileRequest,
        bytes: Vec<u8>,
        on_done: SaveDoneCallback,
    ) -> Option<SaveOutcome>;
}

/// Writing text or images to the system's clipboard, as "Copy details" and "Copy image" do.
pub(crate) trait Clipboard {
    fn copy_invite(&mut self, tx: &mut Tx, text: String, serial: u64) -> Option<bool>;
    fn copy(&mut self, tx: &mut Tx, text: String);
    fn copy_image(&mut self, tx: &mut Tx, png: Vec<u8>);
}

/// Opening a link in the system's browser, as one followed in a Message does.
pub(crate) type OpenFailure = Box<dyn FnOnce(&mut crate::window::Window)>;
pub(crate) trait OpenLink {
    /// Asks for `url` to be opened by the system's own handler for it once the handler's frame is done: the browser
    /// for `http:` and `https:`, the mail app for `mailto:`. A link of any other scheme opens nothing.
    fn open(&mut self, tx: &mut Tx, url: &str) {
        self.try_open(tx, url, None);
    }
    fn try_open(&mut self, tx: &mut Tx, url: &str, failure: Option<OpenFailure>) -> bool;
}

/// Quitting the app, as a whole-window state's "Quit" does.
pub(crate) trait Quit {
    /// Asks for the app to quit once the handler is done. The Server runs on.
    fn quit(&mut self, tx: &mut Tx);
}

/// Bringing the app's window forward, restoring it if minimised, as clicking a Notification does.
pub(crate) trait BringForward {
    fn bring_forward(&mut self, activation_token: Option<&str>);
}

/// Updating the macOS application menu bar (declared on macOS alone; a no-op on Windows and Linux).
pub(crate) trait MenuBar {
    /// Replaces the app's custom items in the menu bar with `entries`. Returns `true` once accepted, or `false` when
    /// the native app host is not yet running so the window retries on the next poll.
    fn set(&mut self, entries: &[MenuEntry]) -> bool;
}

/// Whether interactive visual hosting can enforce isolation on this host right now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum VisualHostAvailability {
    /// Native isolated web views can be created and hosted inside Rune [`NativeView`] slots.
    Available,
    /// Interactive hosting is unavailable or cannot enforce isolation; callers fail closed to the stored still preview.
    Unavailable(String),
}

/// Lifecycle event reported by a mounted [`HostedVisual`] back to the window.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) enum VisualInstanceEvent {
    /// Initial navigation finished and the live visual is ready to present.
    Ready,
    /// Bare `Escape` was pressed while the hosted native web view held keyboard focus.
    EscapePressed,
    /// Mouse-wheel scroll delta (in logical points, matching Rune's `WheelEvent` sign convention:
    /// negative `dy` scrolls down, positive `dy` scrolls up) forwarded from an unfocused inline
    /// native web view so the host Transcript viewport scrolls reliably.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", test)),
        allow(dead_code)
    )]
    WheelDelta { dx: f32, dy: f32 },
    /// Isolation enforcement or web content execution failed; fail closed to the stored still preview.
    Failed(String),
    /// Asynchronous result of a live viewport PNG capture requested via [`HostedVisual::capture_png`].
    Captured {
        request_id: u64,
        result: Result<Vec<u8>, String>,
    },
}

/// Immutable payload and initial configuration handed to [`VisualHost::mount`].
#[derive(Clone, Debug)]
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux",
        debug_assertions,
        test
    )),
    allow(dead_code)
)]
pub(crate) struct VisualMountRequest {
    #[cfg_attr(not(any(debug_assertions, test)), allow(dead_code))]
    pub(crate) key: VisualKey,
    #[cfg_attr(
        not(any(target_os = "windows", debug_assertions, test)),
        allow(dead_code)
    )]
    pub(crate) title: String,
    pub(crate) bundle: VisualDocumentBundle,
    pub(crate) theme: VisualThemeCss,
    pub(crate) initial_size: [f32; 2],
}

/// One live native web view hosted inside a Rune [`NativeView`] slot.
///
/// Dropping a `HostedVisual` tears down the native web view, removes it from its Rune container subview, and releases
/// its ephemeral data store.
pub(crate) trait HostedVisual {
    /// Drains pending lifecycle events emitted since the previous frame.
    fn poll_events(&mut self) -> Vec<VisualInstanceEvent>;

    /// Controls whether the mounted native web view is visually revealed over the stored still preview (`false` while
    /// loading, restarting, or offscreen, `true` once ready and visible).
    fn set_revealed(&mut self, revealed: bool);

    /// Suspends (`true`) or resumes (`false`) an offscreen live visual where the platform web view supports it,
    /// preserving JavaScript state, filters, camera position, and DOM state for fast remounting.
    fn set_suspended(&mut self, suspended: bool);

    /// Controls whether wheel and keyboard input are captured by this visual (`true` once deliberately focused inline
    /// or immediately in the expanded viewer; `false` while unfocused inline so transcript scrolling keeps wheel
    /// priority while hover, clicks, and drag remain immediate).
    fn set_input_capture(&mut self, capture: bool);

    /// Pushes updated CSS custom properties into the running document without reloading or losing interaction state.
    fn apply_theme(&mut self, theme: &VisualThemeCss);

    /// Reloads the captured published document from its initial authored state.
    fn restart(&mut self, theme: &VisualThemeCss);

    /// Requests a live PNG snapshot of the current rendered viewport (including
    /// interactive controls, filters, SVG, Canvas, and WebGL state, excluding
    /// Shaman chrome) without replaying JavaScript.
    ///
    /// Delivers the outcome asynchronously via [`VisualInstanceEvent::Captured`]
    /// carrying `request_id` and invokes the mount's `wake` callback. Returns
    /// `Err` immediately when capture cannot start (e.g. unsupported or hidden).
    fn capture_png(&mut self, _request_id: u64) -> Result<(), String> {
        Err("Live visual capture is unavailable on this host.".to_owned())
    }
}

/// OS service mounting isolated interactive visuals into Rune [`NativeView`] slots (`Services::visual_host`).
pub(crate) trait VisualHost {
    /// Whether this host can enforce isolation and mount interactive visuals.
    fn availability(&self) -> VisualHostAvailability;

    /// Whether this host reliably captures the current live viewport as a PNG
    /// image without replaying JavaScript or losing content.
    ///
    /// Defaults to `false` so hosts without verified live capture omit image
    /// copy/save actions.
    fn supports_live_capture(&self) -> bool {
        false
    }

    /// Whether a slot covers what the window draws beneath it even while its web view has nothing to show.
    ///
    /// Such a slot is drawn only until its visual is mounted, and again once it is ready, so the still shows between.
    fn slot_hides_still(&self) -> bool {
        false
    }

    /// Whether `slot`'s platform container has been attached and sized in the window so mounting gets its real
    /// non-zero measured dimensions instead of a detached 0×0 frame.
    fn ready_to_mount(&self, slot: &NativeView) -> bool;

    /// Mounts an isolated web view serving only `request.bundle` into `slot`, invoking `wake` whenever lifecycle
    /// events arrive so Rune polls again.
    ///
    /// Must fail closed (`Err`) whenever isolation cannot be enforced.
    fn mount(
        &mut self,
        slot: &NativeView,
        request: VisualMountRequest,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String>;

    /// Returns `true` when the host observes OS memory pressure that warrants evicting cached offscreen visuals.
    fn poll_memory_pressure(&mut self) -> bool {
        false
    }
}

/// Fail-closed visual host used on platforms where isolated native web view embedding is not yet implemented.
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
struct UnavailableVisualHost {
    reason: String,
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
impl UnavailableVisualHost {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
impl VisualHost for UnavailableVisualHost {
    fn availability(&self) -> VisualHostAvailability {
        VisualHostAvailability::Unavailable(self.reason.clone())
    }

    fn ready_to_mount(&self, _slot: &NativeView) -> bool {
        false
    }

    fn mount(
        &mut self,
        _slot: &NativeView,
        _request: VisualMountRequest,
        _wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String> {
        Err(self.reason.clone())
    }
}

/// The OS's light or dark appearance, which "system" follows, and the native frame's, which the app sets to the form
/// it paints in.
pub(crate) trait Appearance {
    /// The form of the OS's appearance as it stands in `env`, what a view's `Cx` says of the window it runs for. The
    /// view runs again whenever it changes.
    fn system(&self, env: Env) -> Form;

    /// Forces the window's native frame (its title bar, and on a Mac its traffic lights) into `form` once the handler
    /// is done, or with None clears what was forced, so the frame follows the OS again.
    fn force(&mut self, tx: &mut Tx, form: Option<Form>);
}

/// The appearance as Rune reads and sets it. Rune reads the OS's from the window's own event on macOS and Windows and
/// from the XDG desktop portal on Linux, so it always answers: where no portal answers, Rune itself says dark
/// (`resolve_linux_dark`, in its `platform/preferences.rs`), which is where "a Linux desktop with no portal reads dark"
/// is decided.
/// Forcing a form sets the window's `ColorScheme`: on Windows its title bar, on macOS its `NSWindow.appearance`, on
/// Wayland its client-side frame and on X11 `_GTK_THEME_VARIANT`. Everywhere but X11 a forced form then echoes back
/// as the OS's, which is why the window never reads the OS's while it forces one.
struct RuneAppearance;

impl Appearance for RuneAppearance {
    fn system(&self, env: Env) -> Form {
        Form::of_dark(env.system_dark)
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

/// Quitting as Rune does it: every window ends, and with them the process.
struct RuneQuit;

impl Quit for RuneQuit {
    fn quit(&mut self, tx: &mut Tx) {
        tx.quit();
    }
}

/// Bringing the window forward through Rune's `AppHandle::focus` / `activate` (and `rune_notify::bring_to_front` on
/// macOS and Windows), once bound after the app is constructed.
struct RuneBringForward(WindowFocusSlot);

impl BringForward for RuneBringForward {
    fn bring_forward(&mut self, activation_token: Option<&str>) {
        if let Some(focus) = self.0.0.lock().unwrap().as_ref() {
            focus(activation_token.map(str::to_owned));
        }
    }
}

/// Updating the macOS application menu bar through Rune's `AppHandle::set_menu`, once bound after the app is
/// constructed.
#[cfg(target_os = "macos")]
struct RuneMenuBar(MenuBarSlot);

#[cfg(target_os = "macos")]
impl MenuBar for RuneMenuBar {
    fn set(&mut self, entries: &[MenuEntry]) -> bool {
        let guard = self.0.0.lock().unwrap();
        match guard.as_ref() {
            Some(set) => set(entries),
            None => false,
        }
    }
}

/// Menu bar no-op on Windows and Linux, where no native menu bar is declared.
#[cfg(not(target_os = "macos"))]
struct NoopMenuBar;

#[cfg(not(target_os = "macos"))]
impl MenuBar for NoopMenuBar {
    fn set(&mut self, _entries: &[MenuEntry]) -> bool {
        true
    }
}

/// Links as Rune opens them, through the OS once the frame is done: `NSWorkspace` on macOS, `ShellExecuteW` on
/// Windows and the desktop portal on Linux.
struct RuneLinks;

impl OpenLink for RuneLinks {
    fn try_open(&mut self, tx: &mut Tx, url: &str, failure: Option<OpenFailure>) -> bool {
        // Rune refuses a link of any scheme but `http:`, `https:` and `mailto:` here, and opens nothing for it: an
        // Agent's link to anything else is not the browser's to follow.
        if let Some(failed) = failure {
            tx.open_url_then(url, move |w: &mut crate::window::Window, result, _| {
                if result.is_err() {
                    failed(w);
                }
            })
            .is_ok()
        } else {
            tx.open_url(url).is_ok()
        }
    }
}

/// Native Save dialogs as Rune presents them, writing exported bytes once the reader chooses a destination.
struct RuneSaveFile;

impl SaveFile for RuneSaveFile {
    fn save(
        &mut self,
        tx: &mut Tx,
        request: SaveFileRequest,
        bytes: Vec<u8>,
        on_done: SaveDoneCallback,
    ) -> Option<SaveOutcome> {
        let ext = request.extension.as_str();
        let options = FileDialogOptions {
            title: request.title,
            file_name: Some(request.file_name),
            ..Default::default()
        }
        .filter(request.filter_name, &[ext]);
        tx.save_file::<crate::window::Window>(options, move |window, result, tx| {
            let outcome = match result {
                Ok(Some(path)) => match std::fs::write(&path, &bytes) {
                    Ok(()) => SaveOutcome::Saved(path),
                    Err(err) => SaveOutcome::Failed(err.to_string()),
                },
                Ok(None) => SaveOutcome::Cancelled,
                Err(err) => SaveOutcome::Failed(err.to_string()),
            };
            on_done(window, outcome, tx);
        });
        None
    }
}

/// The clipboard as Rune writes it, once the handler is done.
struct RuneClipboard;

impl Clipboard for RuneClipboard {
    fn copy_invite(&mut self, tx: &mut Tx, text: String, serial: u64) -> Option<bool> {
        tx.copy_then(text, move |w: &mut crate::window::Window, result, _| {
            w.model.invite_copied(serial, result.is_ok())
        });
        None
    }
    fn copy(&mut self, tx: &mut Tx, text: String) {
        tx.copy(text);
    }

    fn copy_image(&mut self, tx: &mut Tx, png: Vec<u8>) {
        if let Some(image) = ClipboardImage::from_png(png) {
            tx.copy_rich(ClipboardContent::default().with_image(image));
        }
    }
}

/// One recorded Save request and the exported payload handed to [`RecordingSaveFile`].
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecordedSave {
    pub(crate) request: SaveFileRequest,
    pub(crate) bytes: Vec<u8>,
}

/// Scripted Save dialog outcome queued by a test (`Ok(Some(path))` saves, `Ok(None)` cancels, `Err` fails).
#[cfg(any(debug_assertions, test))]
pub(crate) type PosedSave = Result<Option<PathBuf>, String>;

/// Queue of scripted Save dialog outcomes shared between [`Recorded`] and [`RecordingSaveFile`].
#[cfg(any(debug_assertions, test))]
pub(crate) type PosedSaves = Rc<RefCell<VecDeque<PosedSave>>>;

/// What the recording stand-ins were asked for, which a test reads after acting.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
pub(crate) struct Recorded {
    #[cfg(test)]
    pub(crate) fail_invite: Rc<std::cell::Cell<bool>>,
    pub(crate) revealed: Rc<RefCell<Vec<PathBuf>>>,
    /// Every save dialog request and payload submitted, in order.
    pub(crate) save_requests: Rc<RefCell<Vec<RecordedSave>>>,
    /// Scripted Save dialog responses (`Ok(Some(path))` answers Saved without touching disk, `Ok(None)` cancels, `Err` fails).
    pub(crate) posed_saves: PosedSaves,
    /// Every file path dropped into the window or pasted from a file manager, in order.
    pub(crate) dropped_files: Rc<RefCell<Vec<PathBuf>>>,
    /// Every file-drag hover transition over the main view, in order.
    pub(crate) drop_hovers: Rc<RefCell<Vec<Option<Vec<PathBuf>>>>>,
    /// Virtual files posed by a test for [`RecordingFileDrop`] without touching disk.
    pub(crate) posed_files: Rc<RefCell<HashMap<PathBuf, DroppedFileRead>>>,
    pub(crate) copied: Rc<RefCell<Vec<String>>>,
    /// Every PNG image payload written to the clipboard, in order.
    pub(crate) copied_images: Rc<RefCell<Vec<Vec<u8>>>>,
    #[cfg(test)]
    pub(crate) fail_links: Rc<std::cell::Cell<bool>>,
    /// Every link asked to be opened, in order.
    pub(crate) opened: Rc<RefCell<Vec<String>>>,
    /// Every form forced on the native frame and every read of the OS's appearance, in order.
    pub(crate) forced_or_read: Rc<RefCell<Vec<Asked>>>,
    /// How many times the app was asked to quit.
    pub(crate) quits: Rc<RefCell<usize>>,
    /// How many times the window was asked to come forward.
    pub(crate) brought_forward: Rc<RefCell<usize>>,
    /// Every activation token forwarded when bringing the window forward, in order.
    pub(crate) activation_tokens: Rc<RefCell<Vec<Option<String>>>>,
    /// Every macOS menu bar list sent to the OS, in order.
    pub(crate) menus: Rc<RefCell<Vec<Vec<MenuEntry>>>>,
    /// Everything asked of the OS Notification backend stand-in.
    pub(crate) notifications: RecordedNotifications,
    /// Everything asked of the interactive visual hosting stand-in.
    pub(crate) visual_host: RecordedVisualHost,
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
    forced_or_read: Rc<RefCell<Vec<Asked>>>,
}

#[cfg(any(debug_assertions, test))]
impl Appearance for RecordingAppearance {
    /// Answers what Rune's runtime says, which a test sets.
    fn system(&self, env: Env) -> Form {
        self.forced_or_read.borrow_mut().push(Asked::Read);
        Form::of_dark(env.system_dark)
    }

    fn force(&mut self, _: &mut Tx, form: Option<Form>) {
        self.forced_or_read.borrow_mut().push(Asked::Forced(form));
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
struct RecordingFileDrop {
    dropped: Rc<RefCell<Vec<PathBuf>>>,
    hovers: Rc<RefCell<Vec<Option<Vec<PathBuf>>>>>,
    posed: Rc<RefCell<HashMap<PathBuf, DroppedFileRead>>>,
}

#[cfg(any(debug_assertions, test))]
impl FileDrop for RecordingFileDrop {
    fn hover(&mut self, paths: Option<&[PathBuf]>) {
        self.hovers
            .borrow_mut()
            .push(paths.map(|slice| slice.to_vec()));
    }

    fn peek_is_image(&self, path: &Path) -> bool {
        if let Some(posed) = self.posed.borrow().get(path) {
            return matches!(
                posed,
                DroppedFileRead::Picture(_) | DroppedFileRead::PictureTooLarge { .. }
            );
        }
        OsFileDrop::peek_disk(path)
    }

    fn take_file(&mut self, path: &Path) -> DroppedFileRead {
        self.dropped.borrow_mut().push(path.to_owned());
        if let Some(posed) = self.posed.borrow().get(path) {
            return posed.clone();
        }
        OsFileDrop::take_disk(path)
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingSaveFile {
    requests: Rc<RefCell<Vec<RecordedSave>>>,
    posed: PosedSaves,
}

#[cfg(any(debug_assertions, test))]
impl SaveFile for RecordingSaveFile {
    fn save(
        &mut self,
        _: &mut Tx,
        request: SaveFileRequest,
        bytes: Vec<u8>,
        _: SaveDoneCallback,
    ) -> Option<SaveOutcome> {
        self.requests
            .borrow_mut()
            .push(RecordedSave { request, bytes });
        let answer = self.posed.borrow_mut().pop_front().unwrap_or(Ok(None));
        let outcome = match answer {
            Ok(Some(path)) => SaveOutcome::Saved(path),
            Ok(None) => SaveOutcome::Cancelled,
            Err(err) => SaveOutcome::Failed(err),
        };
        Some(outcome)
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingClipboard {
    fail_invite: Rc<std::cell::Cell<bool>>,
    copied: Rc<RefCell<Vec<String>>>,
    copied_images: Rc<RefCell<Vec<Vec<u8>>>>,
}

#[cfg(any(debug_assertions, test))]
impl Clipboard for RecordingClipboard {
    fn copy_invite(&mut self, tx: &mut Tx, text: String, _serial: u64) -> Option<bool> {
        if self.fail_invite.get() {
            return Some(false);
        }
        self.copy(tx, text);
        Some(true)
    }

    fn copy(&mut self, _: &mut Tx, text: String) {
        self.copied.borrow_mut().push(text);
    }

    fn copy_image(&mut self, _: &mut Tx, png: Vec<u8>) {
        self.copied_images.borrow_mut().push(png);
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingLinks {
    fail: Rc<std::cell::Cell<bool>>,
    opened: Rc<RefCell<Vec<String>>>,
}

#[cfg(any(debug_assertions, test))]
impl OpenLink for RecordingLinks {
    fn try_open(&mut self, _: &mut Tx, url: &str, _: Option<OpenFailure>) -> bool {
        self.opened.borrow_mut().push(url.to_owned());
        !self.fail.get()
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingQuit {
    quits: Rc<RefCell<usize>>,
}

#[cfg(any(debug_assertions, test))]
impl Quit for RecordingQuit {
    fn quit(&mut self, _: &mut Tx) {
        *self.quits.borrow_mut() += 1;
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingBringForward {
    brought_forward: Rc<RefCell<usize>>,
    activation_tokens: Rc<RefCell<Vec<Option<String>>>>,
}

#[cfg(any(debug_assertions, test))]
impl BringForward for RecordingBringForward {
    fn bring_forward(&mut self, activation_token: Option<&str>) {
        *self.brought_forward.borrow_mut() += 1;
        self.activation_tokens
            .borrow_mut()
            .push(activation_token.map(str::to_owned));
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingMenuBar {
    menus: Rc<RefCell<Vec<Vec<MenuEntry>>>>,
}

#[cfg(any(debug_assertions, test))]
impl MenuBar for RecordingMenuBar {
    fn set(&mut self, entries: &[MenuEntry]) -> bool {
        self.menus.borrow_mut().push(entries.to_vec());
        true
    }
}

/// Recorded state of one mounted visual instance inside [`RecordingVisualHost`].
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
#[derive(Clone, Debug)]
pub(crate) struct RecordedMountedVisual {
    pub(crate) id: usize,
    pub(crate) key: VisualKey,
    pub(crate) title: String,
    pub(crate) view_id: NativeViewId,
    pub(crate) bundle: VisualDocumentBundle,
    pub(crate) initial_size: [f32; 2],
    pub(crate) themes: Vec<VisualThemeCss>,
    pub(crate) restarts: Vec<VisualThemeCss>,
    pub(crate) revealed: bool,
    pub(crate) suspended: bool,
    pub(crate) suspend_transitions: Vec<bool>,
    pub(crate) input_capture: bool,
    pub(crate) input_capture_transitions: Vec<bool>,
    pub(crate) capture_requests: Vec<u64>,
    pub(crate) dropped: bool,
}

#[cfg(any(debug_assertions, test))]
struct RecordingVisualHostInner {
    availability: VisualHostAvailability,
    capture_supported: bool,
    slot_hides_still: bool,
    defer_captures: bool,
    fail_mounts: Option<String>,
    auto_ready: bool,
    memory_pressure: bool,
    mounts: Vec<RecordedMountedVisual>,
    queues: Vec<Vec<VisualInstanceEvent>>,
    wakers: Vec<Arc<dyn Fn() + Send + Sync>>,
    capture_results: HashMap<usize, VecDeque<Result<Vec<u8>, String>>>,
    sticky_capture_results: HashMap<usize, Result<Vec<u8>, String>>,
}

#[cfg(any(debug_assertions, test))]
impl Default for RecordingVisualHostInner {
    fn default() -> Self {
        Self {
            availability: VisualHostAvailability::Available,
            capture_supported: true,
            slot_hides_still: false,
            defer_captures: false,
            fail_mounts: None,
            auto_ready: false,
            memory_pressure: false,
            mounts: Vec::new(),
            queues: Vec::new(),
            wakers: Vec::new(),
            capture_results: HashMap::new(),
            sticky_capture_results: HashMap::new(),
        }
    }
}

/// Test handle for inspecting and driving [`RecordingVisualHost`] in headless desktop tests.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
#[derive(Clone, Default)]
pub(crate) struct RecordedVisualHost {
    inner: Rc<RefCell<RecordingVisualHostInner>>,
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
impl RecordedVisualHost {
    /// Poses the host's availability (e.g. `Unavailable(...)` to verify still fallback on unsupported/unsafe hosts).
    pub(crate) fn set_availability(&self, availability: VisualHostAvailability) {
        self.inner.borrow_mut().availability = availability;
    }

    /// Controls whether this host reports reliable live viewport PNG capture.
    pub(crate) fn set_capture_supported(&self, supported: bool) {
        self.inner.borrow_mut().capture_supported = supported;
    }

    /// Poses a host whose slots cover what is drawn beneath them.
    pub(crate) fn set_slot_hides_still(&self, hides: bool) {
        self.inner.borrow_mut().slot_hides_still = hides;
    }

    /// When `true`, [`HostedVisual::capture_png`] records the request without emitting
    /// [`VisualInstanceEvent::Captured`] until the test resolves it via [`Self::emit`].
    pub(crate) fn set_defer_captures(&self, defer: bool) {
        self.inner.borrow_mut().defer_captures = defer;
    }

    /// Sets the sticky live capture result returned for `mount_id`.
    pub(crate) fn set_capture_result(&self, mount_id: usize, result: Result<Vec<u8>, String>) {
        self.inner
            .borrow_mut()
            .sticky_capture_results
            .insert(mount_id, result);
    }

    /// Queues a one-shot live capture result consumed before any sticky result for `mount_id`.
    pub(crate) fn push_capture_result(&self, mount_id: usize, result: Result<Vec<u8>, String>) {
        self.inner
            .borrow_mut()
            .capture_results
            .entry(mount_id)
            .or_default()
            .push_back(result);
    }

    /// Causes subsequent [`VisualHost::mount`] calls to fail closed with `reason`.
    pub(crate) fn set_fail_mounts(&self, reason: Option<String>) {
        self.inner.borrow_mut().fail_mounts = reason;
    }

    /// When `true`, newly mounted visuals immediately queue [`VisualInstanceEvent::Ready`].
    pub(crate) fn set_auto_ready(&self, auto_ready: bool) {
        self.inner.borrow_mut().auto_ready = auto_ready;
    }

    /// Signals one OS memory pressure event to be consumed on the next [`VisualHost::poll_memory_pressure`].
    pub(crate) fn trigger_memory_pressure(&self) {
        self.inner.borrow_mut().memory_pressure = true;
    }

    /// Returns a snapshot of every visual mount recorded so far, in order.
    pub(crate) fn mounts(&self) -> Vec<RecordedMountedVisual> {
        self.inner.borrow().mounts.clone()
    }

    /// Pushes `event` into the `mount_id`th mounted visual's event queue and invokes its Rune waker.
    pub(crate) fn emit(&self, mount_id: usize, event: VisualInstanceEvent) {
        let wake = {
            let mut inner = self.inner.borrow_mut();
            if let Some(queue) = inner.queues.get_mut(mount_id) {
                queue.push(event);
            }
            inner.wakers.get(mount_id).cloned()
        };
        if let Some(wake) = wake {
            wake();
        }
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingVisualHost {
    recorded: RecordedVisualHost,
}

#[cfg(any(debug_assertions, test))]
impl RecordingVisualHost {
    fn new() -> (Self, RecordedVisualHost) {
        let recorded = RecordedVisualHost::default();
        (
            Self {
                recorded: recorded.clone(),
            },
            recorded,
        )
    }
}

#[cfg(any(debug_assertions, test))]
struct RecordingHostedVisual {
    id: usize,
    inner: Rc<RefCell<RecordingVisualHostInner>>,
}

#[cfg(any(debug_assertions, test))]
impl HostedVisual for RecordingHostedVisual {
    fn poll_events(&mut self) -> Vec<VisualInstanceEvent> {
        let mut inner = self.inner.borrow_mut();
        inner
            .queues
            .get_mut(self.id)
            .map(std::mem::take)
            .unwrap_or_default()
    }

    fn set_revealed(&mut self, revealed: bool) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id) {
            mount.revealed = revealed;
        }
    }

    fn set_suspended(&mut self, suspended: bool) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id)
            && mount.suspended != suspended
        {
            mount.suspended = suspended;
            mount.suspend_transitions.push(suspended);
        }
    }

    fn set_input_capture(&mut self, capture: bool) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id)
            && mount.input_capture != capture
        {
            mount.input_capture = capture;
            mount.input_capture_transitions.push(capture);
        }
    }

    fn apply_theme(&mut self, theme: &VisualThemeCss) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id) {
            mount.themes.push(theme.clone());
        }
    }

    fn restart(&mut self, theme: &VisualThemeCss) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id) {
            mount.revealed = false;
            mount.restarts.push(theme.clone());
        }
        if inner.auto_ready
            && let Some(queue) = inner.queues.get_mut(self.id)
        {
            queue.push(VisualInstanceEvent::Ready);
        }
    }

    fn capture_png(&mut self, request_id: u64) -> Result<(), String> {
        let wake = {
            let mut inner = self.inner.borrow_mut();
            if inner.availability != VisualHostAvailability::Available || !inner.capture_supported {
                return Err("Live visual capture is unavailable on this host.".to_owned());
            }
            if let Some(mount) = inner.mounts.get_mut(self.id) {
                mount.capture_requests.push(request_id);
            }
            if inner.defer_captures {
                return Ok(());
            }
            let result = inner
                .capture_results
                .get_mut(&self.id)
                .and_then(VecDeque::pop_front)
                .or_else(|| inner.sticky_capture_results.get(&self.id).cloned())
                .unwrap_or_else(|| Err("Live visual capture produced no image data.".to_owned()));
            if let Some(queue) = inner.queues.get_mut(self.id) {
                queue.push(VisualInstanceEvent::Captured { request_id, result });
            }
            inner.wakers.get(self.id).cloned()
        };
        if let Some(wake) = wake {
            wake();
        }
        Ok(())
    }
}

#[cfg(any(debug_assertions, test))]
impl Drop for RecordingHostedVisual {
    fn drop(&mut self) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id) {
            mount.dropped = true;
        }
    }
}

#[cfg(any(debug_assertions, test))]
impl VisualHost for RecordingVisualHost {
    fn availability(&self) -> VisualHostAvailability {
        self.recorded.inner.borrow().availability.clone()
    }

    fn supports_live_capture(&self) -> bool {
        let inner = self.recorded.inner.borrow();
        inner.availability == VisualHostAvailability::Available && inner.capture_supported
    }

    fn slot_hides_still(&self) -> bool {
        self.recorded.inner.borrow().slot_hides_still
    }

    fn ready_to_mount(&self, _slot: &NativeView) -> bool {
        true
    }

    fn mount(
        &mut self,
        slot: &NativeView,
        request: VisualMountRequest,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String> {
        let mut inner = self.recorded.inner.borrow_mut();
        if let VisualHostAvailability::Unavailable(reason) = &inner.availability {
            return Err(reason.clone());
        }
        if let Some(reason) = &inner.fail_mounts {
            return Err(reason.clone());
        }
        let id = inner.mounts.len();
        inner.mounts.push(RecordedMountedVisual {
            id,
            key: request.key,
            title: request.title,
            view_id: slot.id(),
            bundle: request.bundle,
            initial_size: request.initial_size,
            themes: vec![request.theme],
            restarts: Vec::new(),
            revealed: false,
            suspended: false,
            suspend_transitions: Vec::new(),
            input_capture: false,
            input_capture_transitions: Vec::new(),
            capture_requests: Vec::new(),
            dropped: false,
        });
        let initial_events = if inner.auto_ready {
            vec![VisualInstanceEvent::Ready]
        } else {
            Vec::new()
        };
        inner.queues.push(initial_events);
        inner.wakers.push(wake);
        Ok(Box::new(RecordingHostedVisual {
            id,
            inner: Rc::clone(&self.recorded.inner),
        }))
    }

    fn poll_memory_pressure(&mut self) -> bool {
        std::mem::take(&mut self.recorded.inner.borrow_mut().memory_pressure)
    }
}

/// What the OS says of a path the app could run from, which [`crate::lasting`] reads to tell whether it lasts.
pub(crate) trait Paths {
    /// This user's temporary directories as the OS names them: on macOS `$TMPDIR` under `/var/folders`, on Windows
    /// `%TEMP%` and Windows' own, and on Linux `$TMPDIR` or `/tmp`.
    fn temporary(&self) -> Vec<PathBuf>;

    /// This user's home directory, where the OS names one.
    fn home(&self) -> Option<PathBuf>;

    /// `path` as it resolves, through links and any other spelling of the same file (Windows' short names), or as
    /// given where it cannot be resolved.
    fn resolved(&self, path: &Path) -> PathBuf;

    /// Whether `path` lies on a disk image mounted as a volume, or None where the OS cannot say. Only macOS mounts one
    /// an app is opened from, so elsewhere it never does.
    fn on_disk_image(&self, path: &Path) -> Option<bool>;
}

/// The paths as the OS reports them.
pub(crate) struct OsPaths;

impl Paths for OsPaths {
    fn temporary(&self) -> Vec<PathBuf> {
        #[cfg_attr(
            not(windows),
            allow(unused_mut, reason = "only Windows adds a directory of its own")
        )]
        let mut temporary = vec![std::env::temp_dir()];
        // Windows' own temporary directory, where a user's may not be.
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            temporary.push(PathBuf::from(root).join("Temp"));
        }
        temporary
    }

    fn home(&self) -> Option<PathBuf> {
        let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        std::env::var_os(variable)
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
    }

    fn resolved(&self, path: &Path) -> PathBuf {
        // Windows' resolution names a path as a verbatim `\\?\C:\…`, which `dunce` gives back as `C:\…` where that
        // names the same file, so the two sides compared, and the folder a reader is shown, read as they were named.
        dunce::canonicalize(path).unwrap_or_else(|_| path.to_owned())
    }

    fn on_disk_image(&self, path: &Path) -> Option<bool> {
        #[cfg(target_os = "macos")]
        {
            disk_image::holds(path)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            Some(false)
        }
    }
}

/// Paths as a test poses them, the stand-in for [`OsPaths`]: the user's temporary directories and home as the OS
/// names them, the spellings that resolve to another (`from`, `to`), the disk images mounted, and whether macOS
/// answers about volumes. It records nothing, since nothing is asked of the OS that a test would read back.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "no scene reaches the paths; only tests hand them in"
    )
)]
pub(crate) struct PosedPaths {
    pub(crate) temporary: Vec<PathBuf>,
    pub(crate) home: Option<PathBuf>,
    pub(crate) resolves: Vec<(PathBuf, PathBuf)>,
    pub(crate) images: Vec<PathBuf>,
    pub(crate) answers: bool,
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "no scene reaches the paths; only tests hand them in"
    )
)]
impl PosedPaths {
    /// The OS naming `temporary` as its user's temporary directories, and nothing more.
    pub(crate) fn temporary(temporary: impl IntoIterator<Item = PathBuf>) -> PosedPaths {
        PosedPaths {
            temporary: temporary.into_iter().collect(),
            home: None,
            resolves: Vec::new(),
            images: Vec::new(),
            answers: true,
        }
    }
}

#[cfg(any(debug_assertions, test))]
impl Paths for PosedPaths {
    fn temporary(&self) -> Vec<PathBuf> {
        self.temporary.clone()
    }

    fn home(&self) -> Option<PathBuf> {
        self.home.clone()
    }

    fn resolved(&self, path: &Path) -> PathBuf {
        self.resolves
            .iter()
            .find_map(|(from, to)| Some(to.join(path.strip_prefix(from).ok()?)))
            .unwrap_or_else(|| path.to_owned())
    }

    fn on_disk_image(&self, path: &Path) -> Option<bool> {
        self.answers
            .then(|| self.images.iter().any(|image| path.starts_with(image)))
    }
}

/// Whether a path lies on a mounted disk image, as Disk Arbitration describes the volume holding it: a disk image's
/// device model is "Disk Image", as `diskutil info` shows it, where a Mac's own disk and an external drive name their
/// hardware.
#[cfg(target_os = "macos")]
mod disk_image {
    use std::ffi::{CStr, c_char, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    type CFTypeRef = *const c_void;

    /// `kCFStringEncodingUTF8`.
    const UTF8: u32 = 0x0800_0100;

    /// The device model Disk Arbitration gives a disk image.
    const DISK_IMAGE: &str = "Disk Image";

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: CFTypeRef,
            buffer: *const u8,
            length: isize,
            is_directory: u8,
        ) -> CFTypeRef;
        fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFGetTypeID(object: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFStringGetCString(
            string: CFTypeRef,
            buffer: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(object: CFTypeRef);
    }

    #[link(name = "DiskArbitration", kind = "framework")]
    unsafe extern "C" {
        static kDADiskDescriptionDeviceModelKey: CFTypeRef;
        fn DASessionCreate(allocator: CFTypeRef) -> CFTypeRef;
        fn DADiskCreateFromVolumePath(
            allocator: CFTypeRef,
            session: CFTypeRef,
            path: CFTypeRef,
        ) -> CFTypeRef;
        fn DADiskCopyDescription(disk: CFTypeRef) -> CFTypeRef;
    }

    /// A Core Foundation object this holds a reference to, released as it is dropped. Never null.
    struct Owned(CFTypeRef);

    impl Owned {
        fn new(object: CFTypeRef) -> Option<Owned> {
            (!object.is_null()).then_some(Owned(object))
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the reference is one this holds, from a Create or Copy function, released once.
            unsafe { CFRelease(self.0) }
        }
    }

    /// Whether `path` is on a disk image, or None where the volume holding it or its description cannot be read.
    pub(super) fn holds(path: &Path) -> Option<bool> {
        let volume = volume(path)?;
        let model = device_model(&volume)?;
        Some(model.as_deref().is_some_and(|m| m.trim() == DISK_IMAGE))
    }

    /// Where the volume holding `path` is mounted, as the OS says: on a Mac's own disk, a folder at its root such as
    /// `/Applications` is the data volume's, mounted at `/System/Volumes/Data`.
    fn volume(path: &Path) -> Option<Vec<u8>> {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: `path` is NUL-terminated and `stat` is room for the one `statfs` fills.
        if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: `statfs` succeeded, so it filled `stat`, whose mount point is NUL-terminated.
        let stat = unsafe { stat.assume_init() };
        let mounted = unsafe { CStr::from_ptr(stat.f_mntonname.as_ptr()) };
        Some(mounted.to_bytes().to_vec())
    }

    /// The device model Disk Arbitration describes the volume mounted at `volume` with.
    ///
    /// Returns `None` if Disk Arbitration cannot describe the volume at all, `Some(None)` if the volume's
    /// description omits a device model (as virtual block devices under Apple Virtualization.framework do),
    /// and `Some(Some(model))` when a model string is present.
    fn device_model(volume: &[u8]) -> Option<Option<String>> {
        // SAFETY: each call is given what it documents, a null allocator being the default one, and every object
        // created or copied is released by `Owned`. The model is read out of the description while it is held.
        unsafe {
            let url = Owned::new(CFURLCreateFromFileSystemRepresentation(
                std::ptr::null(),
                volume.as_ptr(),
                isize::try_from(volume.len()).ok()?,
                1,
            ))?;
            let session = Owned::new(DASessionCreate(std::ptr::null()))?;
            let disk = Owned::new(DADiskCreateFromVolumePath(
                std::ptr::null(),
                session.0,
                url.0,
            ))?;
            let description = Owned::new(DADiskCopyDescription(disk.0))?;
            let model = CFDictionaryGetValue(description.0, kDADiskDescriptionDeviceModelKey);
            if model.is_null() || CFGetTypeID(model) != CFStringGetTypeID() {
                return Some(None);
            }
            let mut buffer = [0 as c_char; 256];
            if CFStringGetCString(model, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) == 0 {
                return Some(None);
            }
            Some(Some(
                CStr::from_ptr(buffer.as_ptr())
                    .to_string_lossy()
                    .into_owned(),
            ))
        }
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

/// What the app hands Rune as its App icon, which every window opened afterwards shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppIcon {
    /// One of the executable's own icon resources, by its id: on Windows, where `build.rs` links the `.ico` in.
    Resource(u16),
    /// An image's bytes: the PNG the executable holds.
    Image(&'static [u8]),
}

impl std::fmt::Debug for AppIcon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppIcon::Resource(id) => write!(f, "Resource({id})"),
            AppIcon::Image(bytes) => write!(f, "Image({} bytes)", bytes.len()),
        }
    }
}

/// Handing Rune the App icon, before `run` so the first window shows it.
pub(crate) trait AppIconHandover {
    /// Hands Rune `icon`. Fails where Rune cannot take it.
    fn hand(&mut self, icon: AppIcon) -> Result<(), String>;
}

/// The App icon as Rune sets it: on Windows each window loads the resource at the sizes it shows (`LoadImageW`), on
/// Linux each window carries the image (`xdg-toplevel-icon-v1` or `_NET_WM_ICON`), and on macOS the image is the Dock's
/// once the app has launched. A headless run sets nothing.
pub(crate) struct RuneAppIcon;

impl AppIconHandover for RuneAppIcon {
    fn hand(&mut self, icon: AppIcon) -> Result<(), String> {
        match icon {
            AppIcon::Image(bytes) => rune::set_app_icon(bytes),
            #[cfg(windows)]
            AppIcon::Resource(id) => {
                rune::set_app_icon_resource(id);
                Ok(())
            }
            #[cfg(not(windows))]
            AppIcon::Resource(id) => Err(format!(
                "icon resource {id} is a Windows executable's, and this is not one"
            )),
        }
    }
}

/// A stand-in that records every App icon it was handed.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "no scene reaches the App icon; only tests hand it in"
    )
)]
#[derive(Default)]
pub(crate) struct RecordingAppIcon {
    pub(crate) handed: Vec<AppIcon>,
}

#[cfg(any(debug_assertions, test))]
impl AppIconHandover for RecordingAppIcon {
    fn hand(&mut self, icon: AppIcon) -> Result<(), String> {
        self.handed.push(icon);
        Ok(())
    }
}

/// Handing Rune the process's application id before `run`, so Linux desktops (Wayland `app_id`, X11 `WM_CLASS`, and
/// XDG Desktop Portal) match `ai.shaman.desktop.desktop` and its icons.
pub(crate) trait AppIdHandover {
    /// Hands Rune `id`.
    fn hand(&mut self, id: &str);
}

/// The application id as Rune sets it (`rune::set_app_id`).
pub(crate) struct RuneAppId;

impl AppIdHandover for RuneAppId {
    fn hand(&mut self, id: &str) {
        // `rune::set_app_id` takes `&'static str` and keeps the first value set for the process's life.
        static STORED: OnceLock<String> = OnceLock::new();
        let static_id: &'static str = STORED.get_or_init(|| id.to_owned()).as_str();
        rune::set_app_id(static_id);
    }
}

/// A stand-in that records every application id it was handed.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "no scene reaches the application id; only tests hand it in"
    )
)]
#[derive(Default)]
pub(crate) struct RecordingAppId {
    pub(crate) handed: Vec<String>,
}

#[cfg(any(debug_assertions, test))]
impl AppIdHandover for RecordingAppId {
    fn hand(&mut self, id: &str) {
        self.handed.push(id.to_owned());
    }
}

/// Who the app's OS Notifications come from, handed to the OS at start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotificationIdentity {
    /// Reverse-DNS id, per Channel (`ai.shaman.desktop`, or `ai.shaman.desktop.<channel>`).
    pub(crate) id: String,
    /// Display name shown on toasts and in Notification Settings (`Shaman`, or `Shaman · <channel>`).
    pub(crate) name: String,
    /// Windows toast icon path (`IconUri`): `app-icon-256.png` beside the executable. `None` elsewhere.
    pub(crate) icon: Option<PathBuf>,
}

/// One silent, buttonless OS Notification posted (or replaced) under `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OsNotification {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) body: String,
}

/// A press on a standing OS Notification, carrying its `id` and any Linux XDG activation token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotificationPress {
    pub(crate) id: String,
    pub(crate) activation_token: Option<String>,
}

type PermissionReply = Box<dyn FnOnce(rune_notify::Permission) + Send>;

/// Posting and withdrawing OS Notifications, and registering the app's identity with the OS.
pub(crate) trait OsNotifications: Send + Sync {
    /// Gives this process its notification identity before any window opens.
    ///
    /// - **Windows**: writes `HKCU\Software\Classes\AppUserModelId\<id>` with `DisplayName` and `IconUri`, and sets
    ///   the process's explicit `AppUserModelID`, with no activation scheme.
    /// - **Linux**: records app name and `<id>.desktop` in memory without touching D-Bus.
    /// - **macOS**: no-op (identity comes from the `.app` bundle).
    fn register(&self, identity: &NotificationIdentity) -> Result<(), String>;

    /// Reads the current permission without prompting. The OS may answer on a background thread.
    fn permission(&self, reply: PermissionReply);

    /// Posts `notification` silently and with no buttons, replacing any standing one with the same `id`.
    ///
    /// - **macOS**: asks permission on first post; outside a signed bundle or if refused, posts nothing and says
    ///   nothing.
    /// - **Windows**: shows a silent generic toast under the process's `AppUserModelID`.
    /// - **Linux**: connects on first call (called only after the first frame); where no server answers, shows nothing
    ///   and says nothing.
    fn post(&self, notification: &OsNotification);

    /// Withdraws the standing OS Notifications with these `ids`.
    fn remove(&self, ids: &[&str]);
}

/// OS Notifications through `rune-notify`.
pub(crate) struct RuneNotifications;

impl OsNotifications for RuneNotifications {
    fn register(&self, identity: &NotificationIdentity) -> Result<(), String> {
        let mut built = rune_notify::Identity::new(&identity.id, &identity.name);
        if let Some(icon) = &identity.icon {
            built = built.icon(icon);
        }
        // No activation scheme in the first cut (E15).
        rune_notify::register(&built)
    }

    fn permission(&self, reply: PermissionReply) {
        rune_notify::permission(reply);
    }

    fn post(&self, notification: &OsNotification) {
        let built = rune_notify::Notification::new(&notification.id, &notification.title)
            .body(&notification.body)
            .sound(false);
        let _ = rune_notify::post(&built);
    }

    fn remove(&self, ids: &[&str]) {
        if !ids.is_empty() {
            rune_notify::remove(ids);
        }
    }
}

/// Installs the process-wide click callback on `rune-notify`, forwarding each press to `on_press`.
///
/// Instant on every platform: on macOS installs the delegate only when running from a `.app` bundle (without asking
/// permission); on Windows and Linux only stores the callback (without touching Linux D-Bus).
pub(crate) fn install_notification_click_handler(
    on_press: impl Fn(NotificationPress) + Send + Sync + 'static,
) {
    rune_notify::on_click(move |click| {
        let activation_token = click.activation_token().map(str::to_owned);
        on_press(NotificationPress {
            id: click.id,
            activation_token,
        });
    });
}

/// One call received by [`RecordingNotifications`], in order.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "only tests read what the stand-in recorded")
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NotificationRecord {
    Posted(OsNotification),
    Removed(Vec<String>),
}

/// Shared state recorded by [`RecordingNotifications`], readable by tests even across multiple windows sharing one
/// process poster.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "only tests read what the stand-in recorded")
)]
#[derive(Clone, Default)]
pub(crate) struct RecordedNotifications {
    inner: Arc<Mutex<RecordedNotificationsInner>>,
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordedNotificationsInner {
    registered: Vec<NotificationIdentity>,
    permission_checks: std::collections::VecDeque<PermissionReply>,
    events: Vec<NotificationRecord>,
    standing: BTreeMap<String, OsNotification>,
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "only tests read what the stand-in recorded")
)]
impl RecordedNotifications {
    pub(crate) fn take_permission_check(&self) -> Option<PermissionReply> {
        self.inner.lock().unwrap().permission_checks.pop_front()
    }

    pub(crate) fn registered(&self) -> Vec<NotificationIdentity> {
        self.inner.lock().unwrap().registered.clone()
    }

    pub(crate) fn events(&self) -> Vec<NotificationRecord> {
        self.inner.lock().unwrap().events.clone()
    }

    pub(crate) fn standing(&self) -> Vec<OsNotification> {
        self.inner
            .lock()
            .unwrap()
            .standing
            .values()
            .cloned()
            .collect()
    }

    pub(crate) fn standing_by_id(&self, id: &str) -> Option<OsNotification> {
        self.inner.lock().unwrap().standing.get(id).cloned()
    }

    pub(crate) fn clear_events(&self) {
        self.inner.lock().unwrap().events.clear();
    }
}

/// Recording stand-in for [`OsNotifications`].
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
pub(crate) struct RecordingNotifications {
    recorded: RecordedNotifications,
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
impl RecordingNotifications {
    pub(crate) fn new() -> (Self, RecordedNotifications) {
        let recorded = RecordedNotifications::default();
        (
            Self {
                recorded: recorded.clone(),
            },
            recorded,
        )
    }
}

#[cfg(any(debug_assertions, test))]
impl OsNotifications for RecordingNotifications {
    fn permission(&self, reply: PermissionReply) {
        self.recorded
            .inner
            .lock()
            .unwrap()
            .permission_checks
            .push_back(reply);
    }

    fn register(&self, identity: &NotificationIdentity) -> Result<(), String> {
        self.recorded
            .inner
            .lock()
            .unwrap()
            .registered
            .push(identity.clone());
        Ok(())
    }

    fn post(&self, notification: &OsNotification) {
        let mut inner = self.recorded.inner.lock().unwrap();
        inner
            .standing
            .insert(notification.id.clone(), notification.clone());
        inner
            .events
            .push(NotificationRecord::Posted(notification.clone()));
    }

    fn remove(&self, ids: &[&str]) {
        if ids.is_empty() {
            return;
        }
        let mut inner = self.recorded.inner.lock().unwrap();
        let removed: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        for id in &removed {
            inner.standing.remove(id);
        }
        inner.events.push(NotificationRecord::Removed(removed));
    }
}
