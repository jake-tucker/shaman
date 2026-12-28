//! Linux interactive visual capability probing, isolation policy, and fail-closed
//! [`VisualHost`] implementation (`#1230`, `#1211`).
//!
//! ## Linux interactive visual configuration matrix
//!
//! Shaman never weakens browser sandboxing, never launches an unclipped floating
//! window outside Rune's layout, and never relies on an unsafe host. On Linux,
//! live interactive visual hosting requires **every** layer below simultaneously:
//!
//! 1. **A live display session** (`WAYLAND_DISPLAY`, `WAYLAND_SOCKET`, or
//!    `DISPLAY`). Following Rune's vendored winit Linux backend selection,
//!    Wayland is selected whenever `WAYLAND_DISPLAY` or `WAYLAND_SOCKET` is set
//!    to a non-empty value (even if `DISPLAY` is also set for XWayland); X11 is
//!    selected when neither Wayland variable is set and `DISPLAY` is non-empty.
//! 2. **A backed Rune [`NativeView`] host container** (`NativeView::is_supported()`,
//!    `slot.is_backed()`, `slot.in_window()`, and a matching Xlib/Xcb or Wayland
//!    handle) providing frame-synchronized clipping during scroll, modal/overlay
//!    occlusion (`El::modal`), hit-test gating (`El::inert`), and Tab focus handoff.
//! 3. **Compositor-safe clipping:** on native Wayland, compositor-synchronized
//!    `wl_subsurface` + `wp_viewport` clipping (Wayland has no cross-client window
//!    reparenting).
//! 4. **WebKit2GTK 4.1:** `libwebkit2gtk-4.1.so.0`, over GTK 3, the only WebKitGTK whose window can stand inside
//!    another program's.
//! 5. **Enforced browser sandbox:** `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS`
//!    must be unset or `"0"` (any other value, including empty `""`, `"false"`,
//!    or non-UTF-8 bytes, fails closed), and outside Flatpak (`/.flatpak-info`)
//!    the host must have `bwrap`, `xdg-dbus-proxy`, and working unprivileged
//!    user namespaces.
//!
//! ### Where a live visual shows
//!
//! A page runs in the web view helper (`helper.rs`), a process of its own that Shaman starts with the first visual, and shows in
//! a window of the helper's placed inside the X11 child window Rune gives the visual. Everything short of that shows
//! the stored still and its text alternative, with Expand, View source, Copy source and Save as HTML:
//!
//! | Linux configuration | Shows | Why |
//! | --- | --- | --- |
//! | X11, or XWayland with the Wayland variables unset, and all of the above | Live | |
//! | Native Wayland (`WAYLAND_DISPLAY` or `WAYLAND_SOCKET` set) | Still | WebKitGTK has its own connection to the compositor, and cannot draw into a surface of Rune's |
//! | No display | Still | |
//! | `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS` set to anything but `"0"` | Still | Shaman runs no page without the browser sandbox |
//! | No `libwebkit2gtk-4.1` | Still | WebKitGTK 6.0 is over GTK 4, which cannot place a window inside another program's |
//! | No `bwrap`, `xdg-dbus-proxy` or unprivileged user namespaces, outside Flatpak | Still | The browser sandbox needs them |

pub(crate) mod client;
#[cfg(target_os = "linux")]
pub(crate) mod helper;
#[cfg(target_os = "linux")]
mod libraries;
#[cfg(all(target_os = "linux", debug_assertions))]
pub(crate) mod live_check;
pub(crate) mod wire;

use std::ffi::{OsStr, OsString};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use rune::NativeView;
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use self::client::Helper;
use crate::os::{HostedVisual, VisualHost, VisualHostAvailability, VisualMountRequest};

/// The WebKitGTK the helper runs, over GTK 3. WebKitGTK 6.0 is over GTK 4, which cannot place a window inside another
/// program's, and the older 4.0 is over libsoup 2.
pub(crate) const WEBKIT2GTK_41_SONAME: &str = "libwebkit2gtk-4.1.so.0";

/// Standard Linux shared-library search directories scanned without invoking
/// `dlopen` (avoiding GObject/bmalloc static constructor side effects and
/// unsafe `dlclose` crashes).
#[cfg(target_os = "linux")]
const STANDARD_LINUX_LIB_DIRS: &[&str] = &[
    "/usr/lib",
    "/usr/lib64",
    "/lib",
    "/lib64",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/usr/local/lib",
    "/usr/local/lib64",
];

/// Detected Linux display server / session backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LinuxDisplayServer {
    /// Native X11 session (`DISPLAY` set, no `WAYLAND_DISPLAY` or `WAYLAND_SOCKET`).
    X11,
    /// X11 backend running via XWayland (`DISPLAY` set with Wayland socket vars
    /// unset inside an `XDG_SESSION_TYPE=wayland` session).
    XWayland,
    /// Native Wayland compositor session (`WAYLAND_DISPLAY` or `WAYLAND_SOCKET` set).
    Wayland,
    /// No active graphical display (`WAYLAND_DISPLAY`, `WAYLAND_SOCKET`, and `DISPLAY` unset).
    Headless,
}

impl LinuxDisplayServer {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::X11 => "X11",
            Self::XWayland => "XWayland",
            Self::Wayland => "Wayland",
            Self::Headless => "headless",
        }
    }
}

/// Kind of raw platform window handle exposed by a Rune [`NativeView`] slot on
/// Linux.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LinuxNativeHandleKind {
    Unavailable,
    Xlib,
    Xcb,
    Wayland,
    Other,
}

impl LinuxNativeHandleKind {
    pub(crate) fn from_slot(slot: &NativeView) -> Self {
        match slot.window_handle() {
            Ok(handle) => match handle.as_raw() {
                RawWindowHandle::Xlib(_) => Self::Xlib,
                RawWindowHandle::Xcb(_) => Self::Xcb,
                RawWindowHandle::Wayland(_) => Self::Wayland,
                _ => Self::Other,
            },
            Err(_) => Self::Unavailable,
        }
    }

    pub(crate) const fn matches_display(self, display: LinuxDisplayServer) -> bool {
        match display {
            LinuxDisplayServer::X11 | LinuxDisplayServer::XWayland => {
                matches!(self, Self::Xlib | Self::Xcb)
            }
            LinuxDisplayServer::Wayland => matches!(self, Self::Wayland),
            LinuxDisplayServer::Headless => false,
        }
    }
}

/// The X11 window a page mounted in `slot` stands inside.
fn x11_window(slot: &NativeView) -> Option<u32> {
    match slot.window_handle().ok()?.as_raw() {
        // Xlib's id is a C `unsigned long`, whose width is the platform's, and an X11 id never needs more than 32 bits.
        #[allow(clippy::useless_conversion)]
        RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    }
}

/// Supported WebKitGTK runtime discovered on the Linux host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LinuxWebKitRuntime {
    /// GTK 3 / WebKit2GTK 4.1 (`libwebkit2gtk-4.1.so.0`).
    WebKit2Gtk41,
    /// WebKit2GTK 4.1 is not installed, whatever else is.
    Missing,
}

impl LinuxWebKitRuntime {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn soname(self) -> Option<&'static str> {
        match self {
            Self::WebKit2Gtk41 => Some(WEBKIT2GTK_41_SONAME),
            Self::Missing => None,
        }
    }
}

/// Unprivileged user-namespace availability required by WebKitGTK's bubblewrap
/// sandbox outside Flatpak.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsernsAvailability {
    /// Unprivileged user namespaces are usable by `bwrap`.
    Available,
    /// Blocked by `/proc/sys/kernel/unprivileged_userns_clone == 0`.
    DisabledBySysctl,
    /// Blocked by `/proc/sys/user/max_user_namespaces == 0`.
    DisabledByMaxUserns,
    /// Restricted by `/proc/sys/kernel/apparmor_restrict_unprivileged_userns == 1`
    /// without a verified `bwrap` profile permitting user namespaces.
    RestrictedByAppArmor,
    /// Could not verify user namespace support; fail closed.
    Unknown,
}

/// Pure snapshot of Linux desktop environment variables inspected to classify
/// display backend and unsafe sandbox overrides.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct LinuxDesktopEnv {
    pub(crate) xdg_session_type: Option<String>,
    pub(crate) wayland_display: Option<String>,
    pub(crate) wayland_socket: Option<String>,
    pub(crate) x11_display: Option<String>,
    pub(crate) xdg_current_desktop: Option<String>,
    /// Raw value of `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS` (preserved as
    /// `OsString` so empty strings and non-UTF-8 values fail closed).
    pub(crate) webkit_disable_sandbox: Option<OsString>,
}

impl LinuxDesktopEnv {
    #[cfg(target_os = "linux")]
    pub(crate) fn from_process_env() -> Self {
        let read_non_empty = |name: &str| std::env::var(name).ok().filter(|val| !val.is_empty());
        Self {
            xdg_session_type: read_non_empty("XDG_SESSION_TYPE"),
            wayland_display: read_non_empty("WAYLAND_DISPLAY"),
            wayland_socket: read_non_empty("WAYLAND_SOCKET"),
            x11_display: read_non_empty("DISPLAY"),
            xdg_current_desktop: read_non_empty("XDG_CURRENT_DESKTOP"),
            webkit_disable_sandbox: std::env::var_os("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS"),
        }
    }

    /// Classifies the active display server matching Rune's vendored winit
    /// Linux selection logic (`WAYLAND_DISPLAY` or `WAYLAND_SOCKET` non-empty
    /// always selects Wayland; otherwise non-empty `DISPLAY` selects X11 /
    /// XWayland; otherwise headless).
    pub(crate) fn display_server(&self) -> LinuxDisplayServer {
        let has_wayland = self
            .wayland_display
            .as_deref()
            .is_some_and(|v| !v.is_empty())
            || self
                .wayland_socket
                .as_deref()
                .is_some_and(|v| !v.is_empty());
        let has_x11 = self.x11_display.as_deref().is_some_and(|v| !v.is_empty());

        if has_wayland {
            return LinuxDisplayServer::Wayland;
        }
        if has_x11 {
            let is_wayland_session = self
                .xdg_session_type
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| s.eq_ignore_ascii_case("wayland"));
            return if is_wayland_session {
                LinuxDisplayServer::XWayland
            } else {
                LinuxDisplayServer::X11
            };
        }
        LinuxDisplayServer::Headless
    }

    pub(crate) fn current_desktop(&self) -> Option<String> {
        self.xdg_current_desktop
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    /// Returns `true` when `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS` is set
    /// to any value other than `"0"` (including empty `""`, `"false"`, or
    /// non-UTF-8 bytes). Shaman fails closed whenever this is set.
    pub(crate) fn sandbox_disabled_by_env(&self) -> bool {
        match self.webkit_disable_sandbox.as_deref() {
            None => false,
            Some(raw) => raw != OsStr::new("0"),
        }
    }
}

/// Snapshot of Linux browser sandbox prerequisites.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LinuxSandboxProbe {
    pub(crate) sandbox_disabled_by_env: bool,
    pub(crate) in_flatpak: bool,
    pub(crate) has_bwrap: bool,
    pub(crate) has_xdg_dbus_proxy: bool,
    pub(crate) userns: UsernsAvailability,
}

impl LinuxSandboxProbe {
    pub(crate) fn verify(&self) -> Result<(), LinuxFallbackReason> {
        if self.sandbox_disabled_by_env {
            return Err(LinuxFallbackReason::SandboxDisabledByEnvironment);
        }
        if self.in_flatpak {
            // Flatpak provides WebKitGTK with its own portal-managed sub-sandbox.
            return Ok(());
        }
        if !self.has_bwrap {
            return Err(LinuxFallbackReason::SandboxPrerequisitesMissing(
                "bubblewrap (`bwrap`) is missing".to_owned(),
            ));
        }
        if !self.has_xdg_dbus_proxy {
            return Err(LinuxFallbackReason::SandboxPrerequisitesMissing(
                "`xdg-dbus-proxy` is missing".to_owned(),
            ));
        }
        match self.userns {
            UsernsAvailability::Available => Ok(()),
            UsernsAvailability::DisabledBySysctl => {
                Err(LinuxFallbackReason::SandboxPrerequisitesMissing(
                    "unprivileged user namespaces are disabled (`unprivileged_userns_clone=0`)"
                        .to_owned(),
                ))
            }
            UsernsAvailability::DisabledByMaxUserns => {
                Err(LinuxFallbackReason::SandboxPrerequisitesMissing(
                    "unprivileged user namespaces are disabled (`max_user_namespaces=0`)"
                        .to_owned(),
                ))
            }
            UsernsAvailability::RestrictedByAppArmor => {
                Err(LinuxFallbackReason::SandboxPrerequisitesMissing(
                    "unprivileged user namespaces are restricted by AppArmor without a verified `bwrap` profile"
                        .to_owned(),
                ))
            }
            UsernsAvailability::Unknown => Err(LinuxFallbackReason::SandboxPrerequisitesMissing(
                "unprivileged user namespace availability could not be verified".to_owned(),
            )),
        }
    }
}

/// Complete capability probe of one Linux host configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LinuxHostProbe {
    pub(crate) env: LinuxDesktopEnv,
    /// Whether Rune itself compiles a backed [`NativeView`] host on Linux
    /// (`rune::NativeView::is_supported()`).
    pub(crate) rune_native_view_supported: bool,
    /// Whether the Wayland compositor + Rune host can clip an embedded child
    /// surface via `wl_subsurface` + `wp_viewport`.
    pub(crate) wayland_clipped_subsurface_supported: bool,
    pub(crate) webkit_runtime: LinuxWebKitRuntime,
    pub(crate) sandbox: LinuxSandboxProbe,
}

impl LinuxHostProbe {
    /// Probes the real running Linux host without disabling sandboxing,
    /// spawning unnecessary subprocesses, or loading GTK/WebKit shared
    /// libraries into the process.
    #[cfg(target_os = "linux")]
    pub(crate) fn detect_system() -> Self {
        let env = LinuxDesktopEnv::from_process_env();
        let rune_native_view_supported = NativeView::is_supported();
        // Elsewhere no visual is mounted whatever the machine holds, so nothing is run to find out.
        let may_spawn = matches!(
            env.display_server(),
            LinuxDisplayServer::X11 | LinuxDisplayServer::XWayland
        );
        let webkit_runtime = detect_webkit_runtime(may_spawn);
        let sandbox = detect_sandbox_probe(&env, may_spawn);
        Self {
            env,
            rune_native_view_supported,
            // WebKitGTK draws on a Wayland connection of its own, so it cannot use the `wl_subsurface` Rune hosts.
            wayland_clipped_subsurface_supported: false,
            webkit_runtime,
            sandbox,
        }
    }
}

/// Specific reason a Linux host falls back to the stored still preview and text
/// alternative.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LinuxFallbackReason {
    SandboxDisabledByEnvironment,
    HeadlessEnvironment,
    RuneNativeViewUnsupported {
        display: LinuxDisplayServer,
        desktop: Option<String>,
    },
    WaylandClippingUnsupported {
        desktop: Option<String>,
    },
    WebKitRuntimeMissing,
    SandboxPrerequisitesMissing(String),
}

impl LinuxFallbackReason {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::SandboxDisabledByEnvironment => "Interactive visuals are disabled because WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS disables the browser sandbox; showing still preview.".to_owned(),
            Self::HeadlessEnvironment => {
                "No X11 or Wayland display is active; showing still preview.".to_owned()
            }
            Self::RuneNativeViewUnsupported { display, desktop } => match desktop.as_deref() {
                Some(desktop) => format!(
                    "Rune does not provide a clipped Linux native-view host container on {} ({desktop}); showing still preview.",
                    display.label()
                ),
                None => format!(
                    "Rune does not provide a clipped Linux native-view host container on {}; showing still preview.",
                    display.label()
                ),
            },
            Self::WaylandClippingUnsupported { desktop } => match desktop.as_deref() {
                Some(desktop) => format!(
                    "Wayland compositor ({desktop}) lacks verified clipped subsurface embedding; showing still preview."
                ),
                None => "Wayland compositor lacks verified clipped subsurface embedding; showing still preview.".to_owned(),
            },
            Self::WebKitRuntimeMissing => "WebKitGTK for GTK 3 (libwebkit2gtk-4.1) is not installed; showing still preview.".to_owned(),
            Self::SandboxPrerequisitesMissing(detail) => format!(
                "Linux browser sandbox prerequisites are unavailable ({detail}); showing still preview."
            ),
        }
    }
}

/// Outcome of evaluating Linux embedding, clipping, runtime, and sandbox
/// capabilities.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LinuxVisualDecision {
    /// Every embedding, clipping, runtime, and sandbox gate passed.
    Supported {
        display: LinuxDisplayServer,
        runtime: LinuxWebKitRuntime,
    },
    /// At least one capability or safety invariant is missing; fail closed to
    /// the stored still preview and text alternative.
    Fallback(LinuxFallbackReason),
}

impl LinuxVisualDecision {
    pub(crate) fn availability(&self) -> VisualHostAvailability {
        match self {
            Self::Supported { .. } => VisualHostAvailability::Available,
            Self::Fallback(reason) => VisualHostAvailability::Unavailable(reason.message()),
        }
    }
}

/// Evaluates whether `probe` satisfies every embedding, clipping, runtime, and
/// browser-sandbox requirement for safe interactive visuals on Linux.
pub(crate) fn evaluate_linux_capabilities(probe: &LinuxHostProbe) -> LinuxVisualDecision {
    // Gate 1: Never accept an environment that disables the browser sandbox.
    if probe.env.sandbox_disabled_by_env() || probe.sandbox.sandbox_disabled_by_env {
        return LinuxVisualDecision::Fallback(LinuxFallbackReason::SandboxDisabledByEnvironment);
    }

    // Gate 2: Require an active X11 or Wayland display server.
    let display = probe.env.display_server();
    if display == LinuxDisplayServer::Headless {
        return LinuxVisualDecision::Fallback(LinuxFallbackReason::HeadlessEnvironment);
    }

    let desktop = probe.env.current_desktop();

    // Gate 3: Require Rune's native-view host container for clipped child embedding,
    // modal occlusion, inert hit-test gating, and focus handoff.
    if !probe.rune_native_view_supported {
        return LinuxVisualDecision::Fallback(LinuxFallbackReason::RuneNativeViewUnsupported {
            display,
            desktop,
        });
    }

    // Gate 4: On native Wayland, require verified subsurface + viewport clipping.
    if display == LinuxDisplayServer::Wayland && !probe.wayland_clipped_subsurface_supported {
        return LinuxVisualDecision::Fallback(LinuxFallbackReason::WaylandClippingUnsupported {
            desktop,
        });
    }

    // Gate 5: Require WebKitGTK 6.0 or WebKit2GTK 4.1 runtime.
    if probe.webkit_runtime == LinuxWebKitRuntime::Missing {
        return LinuxVisualDecision::Fallback(LinuxFallbackReason::WebKitRuntimeMissing);
    }

    // Gate 6: Require working browser sandbox prerequisites (bwrap, xdg-dbus-proxy,
    // and unprivileged user namespaces outside Flatpak).
    if let Err(reason) = probe.sandbox.verify() {
        return LinuxVisualDecision::Fallback(reason);
    }

    LinuxVisualDecision::Supported {
        display,
        runtime: probe.webkit_runtime,
    }
}

/// Validates a concrete Rune [`NativeView`] slot right before mounting.
pub(crate) fn validate_mount_slot(
    decision: &LinuxVisualDecision,
    slot_backed: bool,
    slot_in_window: bool,
    handle_kind: LinuxNativeHandleKind,
) -> Result<(LinuxDisplayServer, LinuxWebKitRuntime), String> {
    let (display, runtime) = match decision {
        LinuxVisualDecision::Supported { display, runtime } => (*display, *runtime),
        LinuxVisualDecision::Fallback(reason) => return Err(reason.message()),
    };
    if !slot_backed || !slot_in_window {
        return Err(
            "Linux native view container is not attached to a live window; showing still preview."
                .to_owned(),
        );
    }
    if !handle_kind.matches_display(display) {
        return Err(format!(
            "Linux native view handle ({handle_kind:?}) does not match {} embedding requirements; showing still preview.",
            display.label()
        ));
    }
    Ok((display, runtime))
}

/// Reads whether `ldconfig -p` lists WebKit2GTK 4.1, without opening it.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn parse_ldconfig_webkit_runtime(stdout: &str) -> LinuxWebKitRuntime {
    let found = stdout
        .lines()
        .any(|line| line.trim().starts_with(WEBKIT2GTK_41_SONAME));
    if found {
        LinuxWebKitRuntime::WebKit2Gtk41
    } else {
        LinuxWebKitRuntime::Missing
    }
}

/// Looks for WebKit2GTK 4.1 in `dirs` without opening it.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn find_webkit_runtime_in_dirs(dirs: &[PathBuf]) -> LinuxWebKitRuntime {
    if dirs
        .iter()
        .any(|dir| dir.join(WEBKIT2GTK_41_SONAME).exists())
    {
        LinuxWebKitRuntime::WebKit2Gtk41
    } else {
        LinuxWebKitRuntime::Missing
    }
}

/// Classifies kernel user-namespace sysctl values and optional `bwrap` probe
/// outcome into a fail-closed [`UsernsAvailability`].
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn parse_userns_status(
    unprivileged_clone: Option<&str>,
    max_user_namespaces: Option<&str>,
    apparmor_restrict: Option<&str>,
    bwrap_probe_ok: Option<bool>,
) -> UsernsAvailability {
    if unprivileged_clone.map(str::trim) == Some("0") {
        return UsernsAvailability::DisabledBySysctl;
    }
    if max_user_namespaces.map(str::trim) == Some("0") {
        return UsernsAvailability::DisabledByMaxUserns;
    }
    if apparmor_restrict.map(str::trim) == Some("1") {
        return match bwrap_probe_ok {
            Some(true) => UsernsAvailability::Available,
            _ => UsernsAvailability::RestrictedByAppArmor,
        };
    }
    if bwrap_probe_ok == Some(false) {
        return UsernsAvailability::Unknown;
    }
    if unprivileged_clone.is_some() || max_user_namespaces.is_some() || bwrap_probe_ok == Some(true)
    {
        UsernsAvailability::Available
    } else {
        UsernsAvailability::Unknown
    }
}

#[cfg(target_os = "linux")]
fn detect_webkit_runtime(may_spawn: bool) -> LinuxWebKitRuntime {
    let mut dirs = Vec::new();
    if let Some(ld_path) = std::env::var_os("LD_LIBRARY_PATH") {
        dirs.extend(std::env::split_paths(&ld_path));
    }
    dirs.extend(STANDARD_LINUX_LIB_DIRS.iter().map(PathBuf::from));
    let from_dirs = find_webkit_runtime_in_dirs(&dirs);
    if from_dirs != LinuxWebKitRuntime::Missing || !may_spawn {
        return from_dirs;
    }
    // Only spawn `ldconfig -p` when a visual could be mounted;
    // otherwise keep startup probing purely passive with zero subprocesses.
    for cmd in ["ldconfig", "/sbin/ldconfig", "/usr/sbin/ldconfig"] {
        if let Ok(output) = std::process::Command::new(cmd).arg("-p").output()
            && output.status.success()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let parsed = parse_ldconfig_webkit_runtime(&stdout);
            if parsed != LinuxWebKitRuntime::Missing {
                return parsed;
            }
        }
    }
    LinuxWebKitRuntime::Missing
}

#[cfg(target_os = "linux")]
fn find_executable_in_paths(name: &str, fallbacks: &[&str]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let is_executable = |path: &Path| {
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
    };

    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(name);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    for fallback in fallbacks {
        let candidate = PathBuf::from(fallback);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_sysctl(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[cfg(target_os = "linux")]
fn detect_sandbox_probe(env: &LinuxDesktopEnv, may_spawn: bool) -> LinuxSandboxProbe {
    let sandbox_disabled_by_env = env.sandbox_disabled_by_env();
    let in_flatpak = Path::new("/.flatpak-info").exists();
    let bwrap_path = find_executable_in_paths("bwrap", &["/usr/bin/bwrap", "/bin/bwrap"]);
    let has_xdg_dbus_proxy = find_executable_in_paths(
        "xdg-dbus-proxy",
        &["/usr/bin/xdg-dbus-proxy", "/usr/libexec/xdg-dbus-proxy"],
    )
    .is_some();

    let unprivileged_clone = read_sysctl("/proc/sys/kernel/unprivileged_userns_clone");
    let max_user_namespaces = read_sysctl("/proc/sys/user/max_user_namespaces");
    let apparmor_restrict = read_sysctl("/proc/sys/kernel/apparmor_restrict_unprivileged_userns");

    // Only spawn `bwrap` to probe AppArmor userns exemptions when a visual
    // could be mounted; otherwise keep startup probe purely passive.
    let bwrap_probe_ok = if may_spawn
        && !sandbox_disabled_by_env
        && !in_flatpak
        && apparmor_restrict.as_deref().map(str::trim) == Some("1")
    {
        bwrap_path.as_ref().map(|bwrap| {
            std::process::Command::new(bwrap)
                .args(["--unshare-user", "--ro-bind", "/", "/", "--", "/bin/true"])
                .status()
                .is_ok_and(|status| status.success())
        })
    } else {
        None
    };

    let userns = parse_userns_status(
        unprivileged_clone.as_deref(),
        max_user_namespaces.as_deref(),
        apparmor_restrict.as_deref(),
        bwrap_probe_ok,
    );

    LinuxSandboxProbe {
        sandbox_disabled_by_env,
        in_flatpak,
        has_bwrap: bwrap_path.is_some(),
        has_xdg_dbus_proxy,
        userns,
    }
}

/// Linux [`VisualHost`] that checks actual display, Rune [`NativeView`],
/// clipping, WebKitGTK runtime, and browser-sandbox capabilities and fails
/// closed to the stored still preview and text alternative whenever any
/// requirement is not safely satisfied.
pub(crate) struct LinuxVisualHost {
    decision: LinuxVisualDecision,
    start_helper: fn() -> Result<Helper, String>,
    /// The helper every visual is mounted in, started with the first.
    helper: Option<Helper>,
}

impl LinuxVisualHost {
    #[cfg(target_os = "linux")]
    pub(crate) fn new() -> Self {
        Self::from_probe(&LinuxHostProbe::detect_system(), start_helper)
    }

    pub(crate) fn from_probe(
        probe: &LinuxHostProbe,
        start_helper: fn() -> Result<Helper, String>,
    ) -> Self {
        Self {
            decision: evaluate_linux_capabilities(probe),
            start_helper,
            helper: None,
        }
    }

    #[cfg(all(target_os = "linux", debug_assertions))]
    pub(crate) fn decision(&self) -> &LinuxVisualDecision {
        &self.decision
    }
}

impl VisualHost for LinuxVisualHost {
    fn availability(&self) -> VisualHostAvailability {
        self.decision.availability()
    }

    fn supports_live_capture(&self) -> bool {
        true
    }

    fn slot_hides_still(&self) -> bool {
        true
    }

    fn ready_to_mount(&self, slot: &NativeView) -> bool {
        let LinuxVisualDecision::Supported { display, .. } = self.decision else {
            return false;
        };
        slot.is_backed()
            && slot.in_window()
            && LinuxNativeHandleKind::from_slot(slot).matches_display(display)
    }

    fn mount(
        &mut self,
        slot: &NativeView,
        request: VisualMountRequest,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String> {
        validate_mount_slot(
            &self.decision,
            slot.is_backed(),
            slot.in_window(),
            LinuxNativeHandleKind::from_slot(slot),
        )?;
        let parent = x11_window(slot)
            .ok_or("Linux native view has no X11 window; showing still preview.")?;
        // One helper holds every visual, which costs half the memory of one each. A helper that ended is replaced by
        // the next visual to mount.
        if self.helper.as_ref().is_none_or(Helper::ended) {
            self.helper = Some((self.start_helper)()?);
        }
        let helper = self.helper.as_ref().expect("a helper was just started");
        Ok(Box::new(helper.mount(parent, request, wake)?))
    }
}

/// Starts this executable again as the web view helper.
#[cfg(target_os = "linux")]
fn start_helper() -> Result<Helper, String> {
    use std::process::{Command, Stdio};

    let could_not = |error: std::io::Error| {
        format!("Could not start the web view helper ({error}); showing still preview.")
    };
    // The file this process runs, even where an update has since put another in its place.
    let mut child = Command::new("/proc/self/exe")
        .arg(helper::HELPER_ARGUMENT)
        // Left with the screen's own DPI, as Rune is, GTK draws a page's text the size of Shaman's.
        .env_remove("GDK_SCALE")
        .env_remove("GDK_DPI_SCALE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(could_not)?;
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(could_not(std::io::ErrorKind::BrokenPipe.into()));
    };
    Helper::over(input, output, move || match child.wait() {
        Ok(status) if !status.success() => {
            tracing::warn!(%status, "the web view helper failed");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "could not wait for the web view helper"),
    })
    .map_err(could_not)
}

// ---------------------------------------------------------------------------
// Linux host probe & isolation smoke verification (debug builds + unit tests)
// ---------------------------------------------------------------------------

/// Entry point invoked by the `harness = false` Linux integration test
/// `tests/linux_visual_webview.rs`.
///
/// Probes the real Linux runner environment, verifies Rune's Linux `NativeView`
/// status and fail-closed `LinuxVisualHost` behavior, checks every row of the
/// Linux capability matrix, validates shared isolation rules and `--shaman-*`
/// theme tokens, and exercises Rune's `El::native_view` scroll-clipping and
/// modal overlay occlusion geometry on Linux.
#[cfg(all(target_os = "linux", debug_assertions))]
pub(crate) fn verify_linux_visual_host_on_main_thread(captured_png: &[u8]) -> Result<(), String> {
    let live_probe = LinuxHostProbe::detect_system();
    let mut live_host = LinuxVisualHost::from_probe(&live_probe, start_helper);
    println!(
        "Linux visual host probe: display={}, rune_native_view={}, webkit_runtime={:?}, sandbox={:?}, decision={:?}",
        live_probe.env.display_server().label(),
        live_probe.rune_native_view_supported,
        live_probe.webkit_runtime,
        live_probe.sandbox,
        live_host.decision(),
    );

    // Rune backs a Linux NativeView once a window draws it, so one in no window must report
    // unavailable without panicking.
    if !NativeView::is_supported() {
        return Err("Rune no longer hosts a NativeView on Linux".to_owned());
    }
    let live_slot = NativeView::new();
    if live_slot.is_backed() || live_slot.in_window() {
        return Err("expected a Linux NativeView in no window to be unbacked".to_owned());
    }
    if LinuxNativeHandleKind::from_slot(&live_slot) != LinuxNativeHandleKind::Unavailable {
        return Err(
            "expected HandleError::Unavailable from a Linux NativeView in no window".to_owned(),
        );
    }
    if live_host.ready_to_mount(&live_slot) {
        return Err("LinuxVisualHost::ready_to_mount must be false for unbacked slot".to_owned());
    }

    verify_linux_capability_matrix()?;
    verify_shared_isolation_and_fail_closed_mount(&mut live_host, captured_png)?;
    verify_rune_native_view_clipping_and_modal_geometry()?;
    Ok(())
}

/// Verifies shared isolation rules (`VisualResourceResolver`, CSP, navigation,
/// WebKit allowlist content rules, documented `--shaman-*` theme tokens) and
/// confirms `host.mount` fails closed on an unsupported Linux host.
#[cfg(any(all(target_os = "linux", debug_assertions), test))]
fn verify_shared_isolation_and_fail_closed_mount(
    host: &mut LinuxVisualHost,
    captured_png: &[u8],
) -> Result<(), String> {
    use shaman_client_model::visuals::{VisualCapturedAsset, VisualDocumentBundle};
    use shaman_protocol::{Origin, SessionId, SessionReference, VisualId};

    use super::host::{
        VISUAL_CONTENT_RULE_LIST_JSON, VISUAL_DOCUMENT_URL, VisualResourceResolver,
        VisualResourceResponse, allow_navigation, allow_navigation_response,
    };
    use super::theme_css::{DOCUMENTED_THEME_VARIABLES, VisualThemeCss};
    use crate::theme::{self, Form, Theme};
    use crate::visuals::VisualKey;

    let bundle = VisualDocumentBundle {
        html: Arc::from(
            b"<!doctype html><h1>Linux visual</h1><img src=\"assets/pixel.png\">".to_vec(),
        ),
        assets: Arc::from(vec![VisualCapturedAsset {
            key: "assets/pixel.png".to_owned(),
            content_hash: "pixel".to_owned(),
            mime_type: "image/png".to_owned(),
            bytes: Arc::from(captured_png.to_vec()),
        }]),
    };
    let resolver = VisualResourceResolver::new(&bundle);
    match resolver.resolve(VISUAL_DOCUMENT_URL) {
        VisualResourceResponse::Serve { headers, .. } => {
            let csp = headers
                .iter()
                .find(|(k, _)| k == "Content-Security-Policy")
                .map(|(_, v)| v.as_str())
                .ok_or_else(|| "missing CSP header on visual document".to_owned())?;
            for required in [
                "sandbox allow-scripts",
                "default-src 'none'",
                "connect-src 'none'",
                "frame-src 'none'",
                "form-action 'none'",
            ] {
                if !csp.contains(required) {
                    return Err(format!("visual CSP missing {required:?}: {csp}"));
                }
            }
        }
        other => return Err(format!("expected Serve for index.html, got {other:?}")),
    }
    if !matches!(
        resolver.resolve("shaman-visual-doc://visual.invalid/assets/pixel.png"),
        VisualResourceResponse::Serve { .. }
    ) {
        return Err("expected captured asset to resolve from memory".to_owned());
    }
    for blocked in [
        "https://example.com/exfil",
        "http://127.0.0.1:41234/v1/sessions",
        "file:///etc/passwd",
        "shaman-visual-doc://visual.invalid/assets/../secret.txt",
        "shaman-visual-doc://visual.invalid/assets/uncaptured.png",
    ] {
        if !matches!(
            resolver.resolve(blocked),
            VisualResourceResponse::Blocked(_)
        ) {
            return Err(format!("expected {blocked} to be blocked by resolver"));
        }
    }
    if !allow_navigation(VISUAL_DOCUMENT_URL, true)
        || allow_navigation(VISUAL_DOCUMENT_URL, false)
        || allow_navigation("https://example.com/", true)
        || allow_navigation("file:///etc/passwd", true)
        || allow_navigation("javascript:alert(1)", true)
        || allow_navigation_response("https://example.com/", true)
    {
        return Err("navigation isolation policy failed".to_owned());
    }
    for required_rule in [
        r#""url-filter": ".*""#,
        r#""type": "block""#,
        r#"^shaman-visual-doc://visual\\.invalid/"#,
        r#""type": "ignore-previous-rules""#,
    ] {
        if !VISUAL_CONTENT_RULE_LIST_JSON.contains(required_rule) {
            return Err(format!(
                "content rule list missing allowlist entry {required_rule}"
            ));
        }
    }

    let light_theme = VisualThemeCss::from_styles(
        &theme::styles(Theme::NEUTRAL, Form::Light),
        Theme::NEUTRAL,
        Form::Light,
    );
    let dark_theme = VisualThemeCss::from_styles(
        &theme::styles(Theme::NEUTRAL, Form::Dark),
        Theme::NEUTRAL,
        Form::Dark,
    );
    for &var in DOCUMENTED_THEME_VARIABLES {
        if light_theme.get(var).is_none() || dark_theme.get(var).is_none() {
            return Err(format!("missing documented theme CSS variable {var}"));
        }
    }
    if light_theme.get("--shaman-bg") == dark_theme.get("--shaman-bg") {
        return Err("expected distinct light and dark --shaman-bg tokens".to_owned());
    }

    let test_slot = NativeView::new();
    let visual_id = VisualId::parse("vis_11111111111111111111111111111111")
        .ok_or_else(|| "parse visual_id".to_owned())?;
    let mount_req = VisualMountRequest {
        key: VisualKey {
            session: SessionReference::new(Origin::Local, SessionId::new()),
            visual_id,
        },
        title: "Linux latency chart".to_owned(),
        bundle,
        theme: light_theme,
        initial_size: [640.0, 360.0],
    };
    if host.mount(&test_slot, mount_req, Arc::new(|| {})).is_ok() {
        return Err("LinuxVisualHost::mount must refuse a slot in no window".to_owned());
    }

    Ok(())
}

/// Exercises Rune's own `El::native_view` scroll-clipping, partial visibility,
/// offscreen culling, `El::inert`, and `El::modal` overlay occlusion invariants
/// on Linux (so the layout and occlusion math beneath a web view is verified on Linux runners).
#[cfg(any(all(target_os = "linux", debug_assertions), test))]
fn verify_rune_native_view_clipping_and_modal_geometry() -> Result<(), String> {
    use rune::{Cx, El, Env, Runtime, ScrollSpec, col, el};

    struct State {
        top: NativeView,
        mid: NativeView,
        bot: NativeView,
        modal_open: bool,
        inert_mid: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mid_el = el().key("mid").size(160.0, 80.0).native_view(&s.mid);
        let mid_wrap = if s.inert_mid {
            el().inert().child(mid_el)
        } else {
            mid_el
        };
        let mut root = el().size(240.0, 120.0).child(
            col()
                .size(240.0, 120.0)
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .w_full()
                        .child(el().key("top").size(160.0, 80.0).native_view(&s.top))
                        .child(mid_wrap)
                        .child(el().key("bot").size(160.0, 80.0).native_view(&s.bot)),
                ),
        );
        if s.modal_open {
            root = root.child(
                el().key("overlay-modal")
                    .absolute(20.0, 10.0)
                    .size(200.0, 100.0)
                    .modal(true, |_: &mut State| {}),
            );
        }
        root
    }

    let state = State {
        top: NativeView::new(),
        mid: NativeView::new(),
        bot: NativeView::new(),
        modal_open: false,
        inert_mid: false,
    };
    let (id_top, id_mid, id_bot) = (state.top.id(), state.mid.id(), state.bot.id());
    let mut rt = Runtime::new(state, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // At scroll=0: top [0..80] unclipped, mid [80..160] clipped to [80..120], bot culled.
    if rt.native_views().len() != 2
        || rt.native_views()[0].view_id != id_top
        || rt.native_views()[0].clip.is_some()
        || rt.native_views()[1].view_id != id_mid
        || rt.native_views()[1].clip != Some([0.0, 80.0, 160.0, 40.0])
    {
        return Err(format!(
            "unexpected initial NativeView clipping: {:?}",
            rt.native_views()
        ));
    }

    // Scroll down 100pt: top culled, mid [-20..60] top-clipped to [0..60], bot [60..140] bottom-clipped to [60..120].
    rt.wheel(100.0, 60.0, -100.0);
    rt.frame(1.0 / 60.0);
    if rt.native_views().len() != 2
        || rt.native_views()[0].view_id != id_mid
        || rt.native_views()[0].clip != Some([0.0, 0.0, 160.0, 60.0])
        || rt.native_views()[1].view_id != id_bot
        || rt.native_views()[1].clip != Some([0.0, 60.0, 160.0, 60.0])
    {
        return Err(format!(
            "unexpected scrolled NativeView partial clipping: {:?}",
            rt.native_views()
        ));
    }

    // El::inert marks mid non-hit-testable without hiding it.
    rt.state.inert_mid = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt.native_views()[0].inert || rt.native_views()[1].inert {
        return Err("expected inert flag only on mid NativeView".to_owned());
    }

    // Active El::modal overlay omits covered NativeView hosts completely.
    rt.state.modal_open = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt.native_views().is_empty() {
        return Err("active modal overlay must omit covered NativeView hosts".to_owned());
    }

    // Closing modal restores clipped NativeView hosts.
    rt.state.modal_open = false;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if rt.native_views().len() != 2 {
        return Err("closing modal did not restore clipped NativeView hosts".to_owned());
    }

    Ok(())
}

/// Verifies every configuration row in the Linux interactive visual support
/// matrix produces the expected fail-closed or supported decision.
#[cfg(any(all(target_os = "linux", debug_assertions), test))]
fn verify_linux_capability_matrix() -> Result<(), String> {
    let healthy_sandbox = || LinuxSandboxProbe {
        sandbox_disabled_by_env: false,
        in_flatpak: false,
        has_bwrap: true,
        has_xdg_dbus_proxy: true,
        userns: UsernsAvailability::Available,
    };

    // 1. Native X11 without Rune NativeView -> Fallback (RuneNativeViewUnsupported { X11 })
    let x11_no_rune = LinuxHostProbe {
        env: LinuxDesktopEnv {
            xdg_session_type: Some("x11".to_owned()),
            x11_display: Some(":0".to_owned()),
            ..Default::default()
        },
        rune_native_view_supported: false,
        wayland_clipped_subsurface_supported: false,
        webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
        sandbox: healthy_sandbox(),
    };
    let x11_fallback = evaluate_linux_capabilities(&x11_no_rune);
    if !matches!(
        &x11_fallback,
        LinuxVisualDecision::Fallback(LinuxFallbackReason::RuneNativeViewUnsupported {
            display: LinuxDisplayServer::X11,
            desktop: None,
        })
    ) {
        return Err(format!(
            "native X11 without Rune NativeView must fall back, got {x11_fallback:?}"
        ));
    }

    // 2. Native Wayland without Rune NativeView -> Fallback without duplicating display label
    let wayland_no_rune = LinuxHostProbe {
        env: LinuxDesktopEnv {
            xdg_session_type: Some("wayland".to_owned()),
            wayland_display: Some("wayland-0".to_owned()),
            x11_display: Some(":0".to_owned()),
            xdg_current_desktop: Some("GNOME".to_owned()),
            ..Default::default()
        },
        rune_native_view_supported: false,
        wayland_clipped_subsurface_supported: false,
        webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
        sandbox: healthy_sandbox(),
    };
    let wayland_fallback = evaluate_linux_capabilities(&wayland_no_rune);
    match &wayland_fallback {
        LinuxVisualDecision::Fallback(
            reason @ LinuxFallbackReason::RuneNativeViewUnsupported {
                display: LinuxDisplayServer::Wayland,
                desktop: Some(desktop),
            },
        ) if desktop == "GNOME" => {
            let msg = reason.message();
            if !msg.contains("on Wayland (GNOME);") || msg.contains("Wayland (Wayland") {
                return Err(format!(
                    "unexpected duplicated display label in fallback message: {msg:?}"
                ));
            }
        }
        other => {
            return Err(format!(
                "native Wayland without Rune NativeView must fall back with desktop name, got {other:?}"
            ));
        }
    }

    // 3. Wayland with Rune NativeView but without verified wl_subsurface clipping -> Fallback
    let wayland_unclipped = LinuxHostProbe {
        rune_native_view_supported: true,
        wayland_clipped_subsurface_supported: false,
        ..wayland_no_rune.clone()
    };
    if !matches!(
        evaluate_linux_capabilities(&wayland_unclipped),
        LinuxVisualDecision::Fallback(LinuxFallbackReason::WaylandClippingUnsupported { .. })
    ) {
        return Err("Wayland without verified subsurface clipping must fall back".to_owned());
    }

    // 4. XWayland (DISPLAY only with Wayland vars unset under XDG_SESSION_TYPE=wayland) -> Fallback
    let xwayland_no_rune = LinuxHostProbe {
        env: LinuxDesktopEnv {
            xdg_session_type: Some("wayland".to_owned()),
            x11_display: Some(":0".to_owned()),
            ..Default::default()
        },
        rune_native_view_supported: false,
        wayland_clipped_subsurface_supported: false,
        webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
        sandbox: healthy_sandbox(),
    };
    if !matches!(
        evaluate_linux_capabilities(&xwayland_no_rune),
        LinuxVisualDecision::Fallback(LinuxFallbackReason::RuneNativeViewUnsupported {
            display: LinuxDisplayServer::XWayland,
            ..
        })
    ) {
        return Err("XWayland without Rune NativeView must fall back".to_owned());
    }

    // 5. Headless (no WAYLAND_DISPLAY, WAYLAND_SOCKET, or DISPLAY) -> Fallback
    let headless = LinuxHostProbe {
        env: LinuxDesktopEnv::default(),
        rune_native_view_supported: true,
        wayland_clipped_subsurface_supported: true,
        webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
        sandbox: healthy_sandbox(),
    };
    if !matches!(
        evaluate_linux_capabilities(&headless),
        LinuxVisualDecision::Fallback(LinuxFallbackReason::HeadlessEnvironment)
    ) {
        return Err("headless environment must fall back".to_owned());
    }

    // 6. WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS set to anything other than "0" -> ALWAYS refused
    for unsafe_val in ["", "1", "false", "FALSE"] {
        let disabled_sandbox = LinuxHostProbe {
            env: LinuxDesktopEnv {
                xdg_session_type: Some("x11".to_owned()),
                x11_display: Some(":0".to_owned()),
                webkit_disable_sandbox: Some(OsString::from(unsafe_val)),
                ..Default::default()
            },
            rune_native_view_supported: true,
            wayland_clipped_subsurface_supported: true,
            webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
            sandbox: healthy_sandbox(),
        };
        if !matches!(
            evaluate_linux_capabilities(&disabled_sandbox),
            LinuxVisualDecision::Fallback(LinuxFallbackReason::SandboxDisabledByEnvironment)
        ) {
            return Err(format!(
                "WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS={unsafe_val:?} must unconditionally fail closed"
            ));
        }
    }

    // 7. Missing WebKitGTK runtime -> Fallback
    let missing_webkit = LinuxHostProbe {
        env: x11_no_rune.env.clone(),
        rune_native_view_supported: true,
        wayland_clipped_subsurface_supported: false,
        webkit_runtime: LinuxWebKitRuntime::Missing,
        sandbox: healthy_sandbox(),
    };
    if !matches!(
        evaluate_linux_capabilities(&missing_webkit),
        LinuxVisualDecision::Fallback(LinuxFallbackReason::WebKitRuntimeMissing)
    ) {
        return Err("missing WebKitGTK runtime must fall back".to_owned());
    }

    // 8. Missing sandbox prerequisites (bwrap / xdg-dbus-proxy / userns) -> Fallback
    for bad_sandbox in [
        LinuxSandboxProbe {
            has_bwrap: false,
            ..healthy_sandbox()
        },
        LinuxSandboxProbe {
            has_xdg_dbus_proxy: false,
            ..healthy_sandbox()
        },
        LinuxSandboxProbe {
            userns: UsernsAvailability::DisabledBySysctl,
            ..healthy_sandbox()
        },
        LinuxSandboxProbe {
            userns: UsernsAvailability::DisabledByMaxUserns,
            ..healthy_sandbox()
        },
        LinuxSandboxProbe {
            userns: UsernsAvailability::RestrictedByAppArmor,
            ..healthy_sandbox()
        },
        LinuxSandboxProbe {
            userns: UsernsAvailability::Unknown,
            ..healthy_sandbox()
        },
    ] {
        let probe = LinuxHostProbe {
            env: x11_no_rune.env.clone(),
            rune_native_view_supported: true,
            wayland_clipped_subsurface_supported: false,
            webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
            sandbox: bad_sandbox,
        };
        if !matches!(
            evaluate_linux_capabilities(&probe),
            LinuxVisualDecision::Fallback(LinuxFallbackReason::SandboxPrerequisitesMissing(_))
        ) {
            return Err("missing sandbox prerequisites must fall back".to_owned());
        }
    }

    // 9. Fully capable X11 / Flatpak Wayland probes evaluate to Supported (and
    //    slot validation still requires a matching backed window handle).
    let fully_capable_x11 = LinuxHostProbe {
        env: x11_no_rune.env,
        rune_native_view_supported: true,
        wayland_clipped_subsurface_supported: false,
        webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
        sandbox: healthy_sandbox(),
    };
    let x11_decision = evaluate_linux_capabilities(&fully_capable_x11);
    if x11_decision
        != (LinuxVisualDecision::Supported {
            display: LinuxDisplayServer::X11,
            runtime: LinuxWebKitRuntime::WebKit2Gtk41,
        })
    {
        return Err(format!(
            "expected Supported for full X11 probe, got {x11_decision:?}"
        ));
    }
    if validate_mount_slot(&x11_decision, true, true, LinuxNativeHandleKind::Xlib).is_err()
        || validate_mount_slot(&x11_decision, true, true, LinuxNativeHandleKind::Xcb).is_err()
        || validate_mount_slot(&x11_decision, true, true, LinuxNativeHandleKind::Wayland).is_ok()
        || validate_mount_slot(&x11_decision, false, true, LinuxNativeHandleKind::Xlib).is_ok()
        || validate_mount_slot(&x11_decision, true, false, LinuxNativeHandleKind::Xlib).is_ok()
    {
        return Err("X11 mount slot handle validation failed".to_owned());
    }

    let flatpak_wayland = LinuxHostProbe {
        env: wayland_no_rune.env,
        rune_native_view_supported: true,
        wayland_clipped_subsurface_supported: true,
        webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
        sandbox: LinuxSandboxProbe {
            sandbox_disabled_by_env: false,
            in_flatpak: true,
            has_bwrap: false,
            has_xdg_dbus_proxy: false,
            userns: UsernsAvailability::Unknown,
        },
    };
    let wayland_decision = evaluate_linux_capabilities(&flatpak_wayland);
    if wayland_decision
        != (LinuxVisualDecision::Supported {
            display: LinuxDisplayServer::Wayland,
            runtime: LinuxWebKitRuntime::WebKit2Gtk41,
        })
    {
        return Err(format!(
            "expected Supported for clipped Flatpak Wayland probe, got {wayland_decision:?}"
        ));
    }
    if validate_mount_slot(
        &wayland_decision,
        true,
        true,
        LinuxNativeHandleKind::Wayland,
    )
    .is_err()
        || validate_mount_slot(&wayland_decision, true, true, LinuxNativeHandleKind::Xlib).is_ok()
    {
        return Err("Wayland mount slot handle validation failed".to_owned());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_helper() -> Result<Helper, String> {
        Err("a test starts no web view helper".to_owned())
    }

    #[test]
    fn display_server_classification_matches_vendored_winit_rules() {
        assert_eq!(
            LinuxDesktopEnv::default().display_server(),
            LinuxDisplayServer::Headless
        );
        assert_eq!(
            LinuxDesktopEnv {
                wayland_display: Some(String::new()),
                wayland_socket: Some(String::new()),
                x11_display: Some(String::new()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::Headless
        );
        // Vendored winit picks Wayland whenever WAYLAND_DISPLAY or WAYLAND_SOCKET is non-empty,
        // even when DISPLAY or XDG_SESSION_TYPE=x11 is also present.
        assert_eq!(
            LinuxDesktopEnv {
                wayland_display: Some("wayland-0".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::Wayland
        );
        assert_eq!(
            LinuxDesktopEnv {
                wayland_socket: Some("3".to_owned()),
                x11_display: Some(":0".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::Wayland
        );
        assert_eq!(
            LinuxDesktopEnv {
                xdg_session_type: Some("x11".to_owned()),
                wayland_display: Some("wayland-0".to_owned()),
                x11_display: Some(":0".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::Wayland
        );
        // Without Wayland env vars, non-empty DISPLAY picks X11 (or XWayland when XDG_SESSION_TYPE=wayland).
        assert_eq!(
            LinuxDesktopEnv {
                x11_display: Some(":0".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::X11
        );
        assert_eq!(
            LinuxDesktopEnv {
                xdg_session_type: Some("wayland".to_owned()),
                x11_display: Some(":0".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::XWayland
        );
    }

    #[test]
    fn sandbox_disable_env_override_fails_closed_on_any_set_value_except_zero() {
        for disabled in ["", " ", "1", "true", "TRUE", "yes", "false", "FALSE", "00"] {
            let env = LinuxDesktopEnv {
                webkit_disable_sandbox: Some(OsString::from(disabled)),
                ..Default::default()
            };
            assert!(
                env.sandbox_disabled_by_env(),
                "expected {disabled:?} to trigger fail-closed sandbox refusal"
            );
        }

        // Non-UTF-8 / ill-formed OS string must also fail closed.
        #[cfg(unix)]
        let non_utf8 = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xff, 0xfe])
        };
        #[cfg(windows)]
        let non_utf8 = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xd800])
        };
        assert!(
            LinuxDesktopEnv {
                webkit_disable_sandbox: Some(non_utf8),
                ..Default::default()
            }
            .sandbox_disabled_by_env(),
            "non-UTF-8 WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS must fail closed"
        );

        for safe in [None, Some(OsString::from("0"))] {
            let env = LinuxDesktopEnv {
                webkit_disable_sandbox: safe.clone(),
                ..Default::default()
            };
            assert!(
                !env.sandbox_disabled_by_env(),
                "expected {safe:?} not to be treated as sandbox disable"
            );
        }
    }

    #[test]
    fn ldconfig_and_directory_probes_find_only_the_webkit_a_foreign_window_can_hold() {
        let ldconfig_both = "\
            \tlibwebkit2gtk-4.0.so.37 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.0.so.37\n\
            \tlibwebkit2gtk-4.1.so.0 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.1.so.0\n\
            \tlibwebkitgtk-6.0.so.4 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkitgtk-6.0.so.4\n";
        assert_eq!(
            parse_ldconfig_webkit_runtime(ldconfig_both),
            LinuxWebKitRuntime::WebKit2Gtk41
        );
        let ldconfig_6_only = "\
            \tlibwebkitgtk-6.0.so.4 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkitgtk-6.0.so.4\n";
        assert_eq!(
            parse_ldconfig_webkit_runtime(ldconfig_6_only),
            LinuxWebKitRuntime::Missing
        );

        let ldconfig_41_only = "\
            \tlibwebkit2gtk-4.0.so.37 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.0.so.37\n\
            \tlibwebkit2gtk-4.1.so.0 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.1.so.0\n";
        assert_eq!(
            parse_ldconfig_webkit_runtime(ldconfig_41_only),
            LinuxWebKitRuntime::WebKit2Gtk41
        );
        assert_eq!(
            LinuxWebKitRuntime::WebKit2Gtk41.soname(),
            Some(WEBKIT2GTK_41_SONAME)
        );

        let ldconfig_legacy_only = "\
            \tlibwebkit2gtk-4.0.so.37 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.0.so.37\n";
        assert_eq!(
            parse_ldconfig_webkit_runtime(ldconfig_legacy_only),
            LinuxWebKitRuntime::Missing
        );
        assert_eq!(LinuxWebKitRuntime::Missing.soname(), None);

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            find_webkit_runtime_in_dirs(&[dir.path().to_path_buf()]),
            LinuxWebKitRuntime::Missing
        );
        std::fs::write(dir.path().join("libwebkit2gtk-4.0.so.37"), b"").unwrap();
        std::fs::write(dir.path().join("libwebkitgtk-6.0.so.4"), b"").unwrap();
        assert_eq!(
            find_webkit_runtime_in_dirs(&[dir.path().to_path_buf()]),
            LinuxWebKitRuntime::Missing
        );
        std::fs::write(dir.path().join(WEBKIT2GTK_41_SONAME), b"").unwrap();
        assert_eq!(
            find_webkit_runtime_in_dirs(&[dir.path().to_path_buf()]),
            LinuxWebKitRuntime::WebKit2Gtk41
        );
    }

    #[test]
    fn userns_status_parser_fails_closed_on_kernel_and_apparmor_restrictions() {
        assert_eq!(
            parse_userns_status(Some("0\n"), Some("65536\n"), Some("0\n"), Some(true)),
            UsernsAvailability::DisabledBySysctl
        );
        assert_eq!(
            parse_userns_status(Some("1\n"), Some("0\n"), Some("0\n"), Some(true)),
            UsernsAvailability::DisabledByMaxUserns
        );
        assert_eq!(
            parse_userns_status(Some("1\n"), Some("65536\n"), Some("1\n"), None),
            UsernsAvailability::RestrictedByAppArmor
        );
        assert_eq!(
            parse_userns_status(Some("1\n"), Some("65536\n"), Some("1\n"), Some(false)),
            UsernsAvailability::RestrictedByAppArmor
        );
        assert_eq!(
            parse_userns_status(Some("1\n"), Some("65536\n"), Some("1\n"), Some(true)),
            UsernsAvailability::Available
        );
        assert_eq!(
            parse_userns_status(None, Some("65536\n"), Some("0\n"), None),
            UsernsAvailability::Available
        );
        assert_eq!(
            parse_userns_status(None, None, None, None),
            UsernsAvailability::Unknown
        );
        assert_eq!(
            parse_userns_status(Some("1\n"), Some("65536\n"), Some("0\n"), Some(false)),
            UsernsAvailability::Unknown
        );
    }

    #[test]
    fn linux_visual_host_smoke_verifies_matrix_fallback_scrolling_overlays_theme_and_isolation() {
        use rune::{Key, KeyEvent, Mods, PopupEntry};
        use shaman_client_model::transcript::UnitKey;
        use shaman_client_model::visuals::VisualStillFailure;
        use shaman_client_runtime::RuntimeRequest;
        use shaman_protocol::{
            Activity, ActivityId, ActivityStatus, AppearanceMode, BROKER_SERVER_NAME, MessageRole,
            MessageStatus, Origin, PUBLISH_VISUAL_TOOL, SessionReference, SessionTimestamp,
            TurnStatus, VisualDisplayMode, VisualId, VisualMeasurements,
        };

        use crate::fixtures;
        use crate::palette::{PALETTE_LAYER_KEY, PALETTE_PANEL_KEY};
        use crate::platform::Platform;
        use crate::run::Ask;
        use crate::testing::{Opening, element, find, press};
        use crate::theme::Form;
        use crate::visuals::{
            VIEWER_COPY_SOURCE_KEY, VIEWER_DESCRIPTION_KEY, VIEWER_HEADER_KEY, VIEWER_IMAGE_KEY,
            VIEWER_SOURCE_KEY, VIEWER_TITLE_KEY, VIEWER_VIEW_SOURCE_KEY, VisualKey,
            inline_activate_key, inline_card_key, inline_description_key, inline_expand_key,
            inline_live_key, inline_more_key, inline_preview_key, inline_title_key,
            measured_inline_frame,
        };
        use crate::whole_window::ServerStanding;

        let probe = LinuxHostProbe {
            env: LinuxDesktopEnv {
                xdg_session_type: Some("wayland".to_owned()),
                wayland_display: Some("wayland-0".to_owned()),
                x11_display: Some(":0".to_owned()),
                xdg_current_desktop: Some("GNOME".to_owned()),
                ..Default::default()
            },
            rune_native_view_supported: false,
            wayland_clipped_subsurface_supported: false,
            webkit_runtime: LinuxWebKitRuntime::WebKit2Gtk41,
            sandbox: LinuxSandboxProbe {
                sandbox_disabled_by_env: false,
                in_flatpak: false,
                has_bwrap: true,
                has_xdg_dbus_proxy: true,
                userns: UsernsAvailability::Available,
            },
        };
        let captured_png = crate::pictures::assets::solid_png(4, 4, [0x22, 0x77, 0xcc]);

        // 1. Capability matrix, shared isolation policy, fail-closed mount, and
        //    Rune NativeView clipping / modal occlusion geometry.
        verify_linux_capability_matrix().expect("Linux capability matrix");
        let mut host = LinuxVisualHost::from_probe(&probe, no_helper);
        verify_shared_isolation_and_fail_closed_mount(&mut host, &captured_png)
            .expect("shared isolation and fail-closed mount");
        verify_rune_native_view_clipping_and_modal_geometry()
            .expect("Rune NativeView clipping and modal occlusion");

        // 2. Headless `Platform::Linux` window backed by `LinuxVisualHost` using
        //    shared `src/testing.rs` helpers (zero sleeping).
        let mut opened = Opening::new()
            .opened_as(crate::layout::opening(None, Platform::Linux))
            .os(Form::Light)
            .open();

        let visual_id_1 = VisualId::parse("vis_11111111111111111111111111111111").unwrap();
        let visual_id_2 = VisualId::parse("vis_22222222222222222222222222222222").unwrap();
        let visual_id_3 = VisualId::parse("vis_33333333333333333333333333333333").unwrap();

        let mut msg_ids = Vec::new();
        let mut open_session_ref = None;
        opened.rt.update(|w, _| {
            w.platform = Platform::Linux;
            w.server = ServerStanding::Attached;
            w.services.visual_host = Box::new(LinuxVisualHost::from_probe(&probe, no_helper));
            fixtures::settled(w, AppearanceMode::Light);
            let session = fixtures::session();
            let now = SessionTimestamp(1_700_000_000_000);
            fixtures::listing(
                w,
                vec![fixtures::listed_at(&session, "Linux visual check", now)],
            );
            let mut snap = fixtures::snapshot(&session, "Linux visual check");
            let visuals_spec = [
                (
                    &visual_id_1,
                    "Cold build latency",
                    "Bar chart showing cold build times across Linux targets.",
                ),
                (
                    &visual_id_2,
                    "Warm incremental build",
                    "Line chart showing warm rebuild times after caching.",
                ),
                (
                    &visual_id_3,
                    "Peak memory footprint",
                    "Area chart showing linker memory usage across crates.",
                ),
            ];
            for (vid, title, desc) in visuals_spec {
                let turn = fixtures::turn(TurnStatus::Completed);
                let turn_id = turn.id;
                snap.turns.push(turn);
                fixtures::say(
                    &mut snap,
                    turn_id,
                    MessageRole::User,
                    MessageStatus::Completed,
                    &format!("Show {title}"),
                );
                let output = format!(
                    concat!(
                        "{{\"visual_id\":\"{id}\",\"title\":\"{title}\",",
                        "\"description\":\"{desc}\",",
                        "\"markdown_reference\":\"[{title}](shaman-visual://{id})\",",
                        "\"measurements\":{{\"viewport_width\":760,\"content_width\":760,",
                        "\"content_height\":360,\"captured_height\":360}},",
                        "\"document_bytes\":4096,\"still_bytes\":24576}}"
                    ),
                    id = vid,
                    title = title,
                    desc = desc,
                );
                fixtures::act(
                    &mut snap,
                    Activity::ToolCall {
                        id: ActivityId::new(),
                        turn_id,
                        status: ActivityStatus::Completed,
                        name: PUBLISH_VISUAL_TOOL.to_owned(),
                        server: Some(BROKER_SERVER_NAME.to_owned()),
                        input: format!("{{\"title\":\"{title}\"}}"),
                        input_truncated: false,
                        output,
                        output_truncated: false,
                        omitted_parts: 0,
                        read: None,
                        pictures: Vec::new(),
                        progress: None,
                    },
                );
                let msg_id = fixtures::say(
                    &mut snap,
                    turn_id,
                    MessageRole::Agent,
                    MessageStatus::Completed,
                    &format!(
                        "Detailed metrics for {title}:\n\n{}\n\nNotes: every target stays within memory budgets across clean and incremental runs.",
                        vid.markdown_reference(title)
                    ),
                );
                msg_ids.push(msg_id);
            }

            let sref = SessionReference::new(Origin::Local, session.id);
            fixtures::open(w, snap);
            for vid in [&visual_id_1, &visual_id_2, &visual_id_3] {
                w.visuals
                    .seed_ready(sref.clone(), vid.clone(), captured_png.clone());
                w.visuals.seed_ready_source(
                    sref.clone(),
                    vid.clone(),
                    "<!doctype html><html><body><h1>Linux visual</h1></body></html>",
                );
            }
            w.visuals.wait_all_decoded();
            open_session_ref = Some(sref);
        });
        let session_ref = open_session_ref.expect("open session reference");
        opened.rt.settle_all();
        opened.rt.frame(0.0);

        let first_row_key = UnitKey::Message(msg_ids[0]).to_string();
        let first_card = inline_card_key(&first_row_key, 0);
        let last_card = inline_card_key(&UnitKey::Message(msg_ids[2]).to_string(), 0);

        // Fallback across Interactive, OnDemand, and Static modes.
        for mode in [
            VisualDisplayMode::Interactive,
            VisualDisplayMode::OnDemand,
            VisualDisplayMode::Static,
        ] {
            opened.rt.update(|w, tx| {
                let _ = w.model.apply(fixtures::settings_event(|settings| {
                    settings.visuals.display = mode;
                }));
                let _ = w.poll_visuals(tx);
            });
            opened.rt.frame(1.0 / 60.0);

            assert!(
                opened.rt.native_views().is_empty(),
                "Linux fallback must not mount NativeView slots in {mode:?}"
            );
            let preview = element(&opened.rt, &inline_preview_key(&last_card));
            assert_eq!(preview.role, "image");
            let expected_frame = measured_inline_frame(
                &VisualMeasurements {
                    viewport_width: 760,
                    content_width: 760,
                    content_height: 360,
                    captured_height: 360,
                    truncated: false,
                    horizontal_overflow: false,
                },
                opened.rt.state.viewport[1],
            );
            assert!(
                (preview.rect[3] - expected_frame[1]).abs() <= 4.0,
                "fallback preview height ({}) drifted from reserved measured frame ({})",
                preview.rect[3],
                expected_frame[1]
            );
            assert!(find(&opened.rt, &inline_activate_key(&last_card)).is_none());
            assert!(find(&opened.rt, &inline_live_key(&last_card)).is_none());
            assert!(
                element(&opened.rt, &inline_description_key(&last_card))
                    .text
                    .unwrap_or_default()
                    .contains("linker memory usage")
            );
            assert_eq!(
                element(&opened.rt, &inline_title_key(&last_card))
                    .text
                    .as_deref(),
                Some("Peak memory footprint")
            );
        }

        // Scroll past partially visible visual frames to bring the first visual card into view.
        let viewport_key = crate::transcript::viewport_key(&session_ref);
        let transcript_el = element(&opened.rt, &viewport_key);
        let tx_mid_x = transcript_el.rect[0] + transcript_el.rect[2] * 0.5;
        let tx_mid_y = transcript_el.rect[1] + transcript_el.rect[3] * 0.5;
        let tx_top = transcript_el.rect[1];
        let tx_bot = transcript_el.rect[1] + transcript_el.rect[3];

        let before_y = opened.rt.presented(&last_card).map(|(rect, _)| rect[1]);
        opened.rt.wheel(tx_mid_x, tx_mid_y, 40.0);
        opened.rt.frame(1.0 / 60.0);
        let after_y = opened.rt.presented(&last_card).map(|(rect, _)| rect[1]);
        let scroll_up_dy = if after_y > before_y { 120.0 } else { -120.0 };

        let mut saw_partial_frame = false;
        let mut first_fully_visible = false;
        for _ in 0..80 {
            opened.rt.wheel(tx_mid_x, tx_mid_y, scroll_up_dy);
            opened.rt.frame(1.0 / 60.0);
            for msg_id in &msg_ids {
                let ck = inline_card_key(&UnitKey::Message(*msg_id).to_string(), 0);
                if let Some(card) = find(&opened.rt, &ck) {
                    let top_cut = card.rect[1] < tx_top && card.rect[1] + card.rect[3] > tx_top;
                    let bot_cut = card.rect[1] < tx_bot && card.rect[1] + card.rect[3] > tx_bot;
                    if top_cut || bot_cut {
                        saw_partial_frame = true;
                    }
                }
            }
            assert!(opened.rt.native_views().is_empty());
            if let Some(expand_el) = find(&opened.rt, &inline_expand_key(&first_row_key, 0))
                && expand_el.rect[1] >= tx_top
                && expand_el.rect[1] + expand_el.rect[3] <= tx_bot
                && find(&opened.rt, &inline_preview_key(&first_card)).is_some()
            {
                first_fully_visible = true;
                if saw_partial_frame {
                    break;
                }
            }
        }
        assert!(
            saw_partial_frame,
            "scrolling across multi-visual transcript must pass through a partially visible frame"
        );
        assert!(
            first_fully_visible,
            "scrolling to top must bring first visual card into view"
        );

        // Overlays: More menu, expanded viewer, View source, Escape dismissal, and Command Palette.
        press(&mut opened.rt, &inline_more_key(&first_card));
        let popup = opened
            .rt
            .popup_menu()
            .expect("More popup menu over visual card");
        let labels: Vec<&str> = popup
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                PopupEntry::Item(item) => Some(item.title()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&"Expand"));
        assert!(labels.contains(&"Save as HTML"));
        assert!(labels.contains(&"View source"));
        assert!(!labels.contains(&"Load interactive"));
        let _ = opened.rt.resolve_popup(None);
        opened.rt.frame(1.0 / 60.0);

        let expand_key = inline_expand_key(&first_row_key, 0);
        press(&mut opened.rt, &expand_key);
        assert!(find(&opened.rt, VIEWER_HEADER_KEY).is_some());
        assert!(find(&opened.rt, VIEWER_TITLE_KEY).is_some());
        assert!(find(&opened.rt, VIEWER_DESCRIPTION_KEY).is_some());
        assert!(find(&opened.rt, VIEWER_IMAGE_KEY).is_some());

        press(&mut opened.rt, VIEWER_VIEW_SOURCE_KEY);
        assert!(find(&opened.rt, VIEWER_SOURCE_KEY).is_some());
        assert!(find(&opened.rt, VIEWER_COPY_SOURCE_KEY).is_some());

        opened.rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        opened.rt.frame(1.0 / 60.0);
        assert!(!opened.rt.state.visual_viewer_open());
        assert!(find(&opened.rt, VIEWER_HEADER_KEY).is_none());
        let returned_focus = opened
            .rt
            .elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting)
            .and_then(|e| e.key);
        assert!(
            matches!(
                returned_focus.as_deref(),
                Some(key) if key == expand_key || key == "composer"
            ),
            "Escape from visual viewer left unexpected focus: {returned_focus:?}"
        );

        // Text-only fallback when a visual's still preview cannot be fetched.
        opened.rt.update(|w, _| {
            let key = VisualKey {
                session: session_ref.clone(),
                visual_id: visual_id_1.clone(),
            };
            if let Some(Ask::Runtime(RuntimeRequest::FetchVisualStill { request, .. })) =
                w.visuals.retry(key)
            {
                w.land_visual_still(
                    request,
                    Err(VisualStillFailure::Refused(
                        "Preview unavailable on this host.".to_owned(),
                    )),
                );
            }
        });
        opened.rt.frame(1.0 / 60.0);
        assert_eq!(
            element(&opened.rt, &inline_preview_key(&first_card)).role,
            "group"
        );
        assert!(
            element(&opened.rt, &inline_description_key(&first_card))
                .text
                .unwrap_or_default()
                .contains("cold build times across Linux targets")
        );

        // Command Palette modal overlay over the transcript visuals.
        opened.rt.update(|w, _| {
            let _ = w.open_palette();
        });
        opened.rt.frame(1.0 / 60.0);
        assert!(find(&opened.rt, PALETTE_LAYER_KEY).is_some());
        assert!(find(&opened.rt, PALETTE_PANEL_KEY).is_some());
        opened.rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        opened.rt.frame(1.0 / 60.0);
        assert!(find(&opened.rt, PALETTE_LAYER_KEY).is_none());

        // Light -> Dark theme transition on Linux window.
        opened.rt.update(|w, _| {
            let _ = w.model.apply(fixtures::settings_event(|settings| {
                settings.appearance.mode = AppearanceMode::Dark;
            }));
        });
        opened.rt.frame(1.0 / 60.0);
        assert!(find(&opened.rt, &inline_preview_key(&first_card)).is_some());
        assert!(opened.rt.native_views().is_empty());
    }
}
