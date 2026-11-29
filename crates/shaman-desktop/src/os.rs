//! What the app asks of its operating system, each through a small interface of the app's own.
//!
//! A headless test cannot reach what an OS does with a request, so each service the app calls is a trait here with
//! the one implementation that calls Rune or the OS, and a recording stand-in a test hands the app in its place and
//! then asks what was requested of it. What the OS then does is for a person to check. The single-instance claim,
//! the App icon handed to Rune, revealing a file, writing to the clipboard, opening a link, the OS's light or dark
//! appearance, quitting, and what the OS says of the path the app runs from are here; posting and withdrawing a
//! Notification and a file dropped in follow them as the app reaches them. What the OS says of a path is only read,
//! never asked to do anything, so its stand-in, [`PosedPaths`], answers as a test poses it and records nothing.
//!
//! A recording stand-in is compiled where the scenes are, into debug and test builds and never into a release, so a
//! scene whose handlers reach a service can be handed one as a test is.

#[cfg(any(debug_assertions, test))]
use std::cell::RefCell;
use std::path::{Path, PathBuf};
#[cfg(any(debug_assertions, test))]
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use rune::{ColorScheme, Env, Tx};

use crate::theme::Form;

/// The services a window and its handlers reach, each through its own interface.
pub(crate) struct Services {
    pub(crate) files: Box<dyn RevealFile>,
    pub(crate) clipboard: Box<dyn Clipboard>,
    pub(crate) links: Box<dyn OpenLink>,
    pub(crate) appearance: Box<dyn Appearance>,
    pub(crate) quit: Box<dyn Quit>,
    pub(crate) window: Box<dyn BringForward>,
}

/// A callback bound to the Rune window handle that brings the window forward.
type FocusCallback = Box<dyn Fn() + Send>;

/// A slot the app binds to its Rune window handle once the window is built, so [`Services::window`] can bring it
/// forward (for example when a Notification is clicked).
#[derive(Clone, Default)]
pub(crate) struct WindowFocusSlot(Arc<Mutex<Option<FocusCallback>>>);

impl WindowFocusSlot {
    pub(crate) fn bind(&self, focus: impl Fn() + Send + 'static) {
        *self.0.lock().unwrap() = Some(Box::new(focus));
    }
}

impl Services {
    /// The services as Rune and the OS give them, with a slot to bind the window handle once built.
    pub(crate) fn rune() -> (Services, WindowFocusSlot) {
        let slot = WindowFocusSlot::default();
        let services = Services {
            files: Box::new(RuneFiles),
            clipboard: Box::new(RuneClipboard),
            links: Box::new(RuneLinks),
            appearance: Box::new(RuneAppearance),
            quit: Box::new(RuneQuit),
            window: Box::new(RuneBringForward(slot.clone())),
        };
        (services, slot)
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
        let links = RecordingLinks::default();
        let appearance = RecordingAppearance::default();
        let quit = RecordingQuit::default();
        let window = RecordingBringForward::default();
        let recorded = Recorded {
            revealed: files.revealed.clone(),
            copied: clipboard.copied.clone(),
            opened: links.opened.clone(),
            forced_or_read: appearance.forced_or_read.clone(),
            quits: quit.quits.clone(),
            brought_forward: window.brought_forward.clone(),
        };
        let services = Services {
            files: Box::new(files),
            clipboard: Box::new(clipboard),
            links: Box::new(links),
            appearance: Box::new(appearance),
            quit: Box::new(quit),
            window: Box::new(window),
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

/// Opening a link in the system's browser, as one followed in a Message does.
pub(crate) trait OpenLink {
    /// Asks for `url` to be opened by the system's own handler for it once the handler's frame is done: the browser
    /// for `http:` and `https:`, the mail app for `mailto:`. A link of any other scheme opens nothing.
    fn open(&mut self, tx: &mut Tx, url: &str);
}

/// Quitting the app, as a whole-window state's "Quit" does.
pub(crate) trait Quit {
    /// Asks for the app to quit once the handler is done. The Server runs on.
    fn quit(&mut self, tx: &mut Tx);
}

/// Bringing the app's window forward, restoring it if minimised, as clicking a Notification does.
pub(crate) trait BringForward {
    fn bring_forward(&mut self);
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

/// Bringing the window forward through Rune's `AppHandle::focus`, once bound after the app is constructed.
struct RuneBringForward(WindowFocusSlot);

impl BringForward for RuneBringForward {
    fn bring_forward(&mut self) {
        if let Some(focus) = self.0.0.lock().unwrap().as_ref() {
            focus();
        }
    }
}

/// Links as Rune opens them, through the OS once the frame is done: `NSWorkspace` on macOS, `ShellExecuteW` on
/// Windows and the desktop portal on Linux.
struct RuneLinks;

impl OpenLink for RuneLinks {
    fn open(&mut self, tx: &mut Tx, url: &str) {
        // Rune refuses a link of any scheme but `http:`, `https:` and `mailto:` here, and opens nothing for it: an
        // Agent's link to anything else is not the browser's to follow.
        let _ = tx.open_url(url);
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
    /// Every link asked to be opened, in order.
    pub(crate) opened: Rc<RefCell<Vec<String>>>,
    /// Every form forced on the native frame and every read of the OS's appearance, in order.
    pub(crate) forced_or_read: Rc<RefCell<Vec<Asked>>>,
    /// How many times the app was asked to quit.
    pub(crate) quits: Rc<RefCell<usize>>,
    /// How many times the window was asked to come forward.
    pub(crate) brought_forward: Rc<RefCell<usize>>,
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
struct RecordingClipboard {
    copied: Rc<RefCell<Vec<String>>>,
}

#[cfg(any(debug_assertions, test))]
impl Clipboard for RecordingClipboard {
    fn copy(&mut self, _: &mut Tx, text: String) {
        self.copied.borrow_mut().push(text);
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct RecordingLinks {
    opened: Rc<RefCell<Vec<String>>>,
}

#[cfg(any(debug_assertions, test))]
impl OpenLink for RecordingLinks {
    fn open(&mut self, _: &mut Tx, url: &str) {
        self.opened.borrow_mut().push(url.to_owned());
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
}

#[cfg(any(debug_assertions, test))]
impl BringForward for RecordingBringForward {
    fn bring_forward(&mut self) {
        *self.brought_forward.borrow_mut() += 1;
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
        Some(device_model(&volume)?.trim() == DISK_IMAGE)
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
    fn device_model(volume: &[u8]) -> Option<String> {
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
                return None;
            }
            let mut buffer = [0 as c_char; 256];
            if CFStringGetCString(model, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) == 0 {
                return None;
            }
            Some(
                CStr::from_ptr(buffer.as_ptr())
                    .to_string_lossy()
                    .into_owned(),
            )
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
