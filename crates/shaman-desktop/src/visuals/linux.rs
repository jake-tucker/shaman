//! Linux interactive visual capability probing, isolation policy, and fail-closed
//! [`VisualHost`] implementation (`#1230`, `#1211`).
//!
//! ## Linux interactive visual configuration matrix
//!
//! Shaman never weakens browser sandboxing, never launches an unclipped floating
//! window outside Rune's layout, and never relies on an unsafe host. On Linux,
//! live interactive visual hosting requires **every** layer below simultaneously:
//!
//! 1. **A live display session** (`DISPLAY` and/or `WAYLAND_DISPLAY`).
//! 2. **A backed Rune [`NativeView`] host container** (`NativeView::is_supported()`,
//!    `slot.is_backed()`, `slot.in_window()`, and a matching Xlib/Xcb or Wayland
//!    handle) providing frame-synchronized clipping during scroll, modal/overlay
//!    occlusion (`El::modal`), hit-test gating (`El::inert`), and Tab focus handoff.
//! 3. **Compositor-safe clipping:** on native Wayland, compositor-synchronized
//!    `wl_subsurface` + `wp_viewport` clipping (Wayland has no cross-client window
//!    reparenting).
//! 4. **Supported WebKitGTK runtime:** `libwebkitgtk-6.0.so.4` (WebKitGTK 6.0) or
//!    `libwebkit2gtk-4.1.so.0` (WebKit2GTK 4.1) for ephemeral storage, custom URI
//!    scheme handling (`shaman-visual-doc://visual.invalid/`), and allowlist-only
//!    `WebKitUserContentFilterStore` rules. Legacy `libwebkit2gtk-4.0.so.37` is
//!    rejected.
//! 5. **Enforced browser sandbox:** `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS`
//!    must NOT be set, and outside Flatpak (`/.flatpak-info`) the host must have
//!    `bwrap`, `xdg-dbus-proxy`, and working unprivileged user namespaces.
//!
//! ### Current status on pinned Rune (`5df8fadfa61b48218d421d16b22280263beccd96`)
//!
//! Pinned Rune currently compiles Linux [`NativeView`] to `stub::Backend`
//! (`NativeView::is_supported() == false`, `window_handle() == Err(Unavailable)`),
//! with no Linux X11 or Wayland child-view container host in Rune's window layer.
//! Consequently, **all Linux desktop configurations currently fail closed cleanly
//! to the stored still preview and meaningful text alternative** (with full
//! support for Expand, View source, Copy source, and standalone Save as HTML):
//!
//! | Linux configuration | Live display | Fallback | Reason |
//! | --- | --- | --- | --- |
//! | Native Wayland (GNOME/Mutter, KDE/KWin, Sway/wlroots, Hyprland) | No | Still + text | Rune Linux `NativeView` is unbacked; Wayland also requires compositor-clipped `wl_subsurface` + `wp_viewport` |
//! | Wayland + XWayland (`WINIT_UNIX_BACKEND=x11` / `GDK_BACKEND=x11`) | No | Still + text | Rune Linux `NativeView` is unbacked |
//! | Native X11 (`DISPLAY` only) | No | Still + text | Rune Linux `NativeView` is unbacked |
//! | Headless / SSH / container (no `DISPLAY` or `WAYLAND_DISPLAY`) | No | Still + text | No display server available |
//! | `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1` | Never | Still + text | Refused unconditionally: never run with a disabled browser sandbox |
//! | Missing WebKitGTK 6.0 / 4.1 runtime | No | Still + text | Required isolated web engine runtime absent |
//! | Missing `bwrap`, `xdg-dbus-proxy`, or unprivileged userns (outside Flatpak) | No | Still + text | Browser sandbox prerequisites absent or blocked by kernel/AppArmor policy |

#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use rune::NativeView;
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::os::{HostedVisual, VisualHost, VisualHostAvailability, VisualMountRequest};

/// Supported Linux WebKitGTK shared-library SONAMEs, ordered newest first.
/// Legacy `libwebkit2gtk-4.0.so.37` (libsoup2) is intentionally excluded.
pub(crate) const WEBKITGTK_6_SONAME: &str = "libwebkitgtk-6.0.so.4";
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
    /// Native X11 session (`DISPLAY` set, no `WAYLAND_DISPLAY`).
    X11,
    /// Wayland session explicitly running the window on X11 via XWayland.
    XWayland,
    /// Native Wayland compositor session (`WAYLAND_DISPLAY` set).
    Wayland,
    /// No active graphical display (`DISPLAY` and `WAYLAND_DISPLAY` unset).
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

/// Supported WebKitGTK runtime discovered on the Linux host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LinuxWebKitRuntime {
    /// GTK 4 / WebKitGTK 6.0 (`libwebkitgtk-6.0.so.4`).
    WebKitGtk6,
    /// GTK 3 / WebKit2GTK 4.1 (`libwebkit2gtk-4.1.so.0`).
    WebKit2Gtk41,
    /// Neither supported WebKitGTK ABI is present.
    Missing,
}

impl LinuxWebKitRuntime {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn soname(self) -> Option<&'static str> {
        match self {
            Self::WebKitGtk6 => Some(WEBKITGTK_6_SONAME),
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
    pub(crate) x11_display: Option<String>,
    pub(crate) gdk_backend: Option<String>,
    pub(crate) winit_unix_backend: Option<String>,
    pub(crate) xdg_current_desktop: Option<String>,
    pub(crate) webkit_disable_sandbox: Option<String>,
}

impl LinuxDesktopEnv {
    #[cfg(target_os = "linux")]
    pub(crate) fn from_process_env() -> Self {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|val| val.trim().to_owned())
                .filter(|val| !val.is_empty())
        };
        Self {
            xdg_session_type: read("XDG_SESSION_TYPE"),
            wayland_display: read("WAYLAND_DISPLAY"),
            x11_display: read("DISPLAY"),
            gdk_backend: read("GDK_BACKEND"),
            winit_unix_backend: read("WINIT_UNIX_BACKEND"),
            xdg_current_desktop: read("XDG_CURRENT_DESKTOP"),
            webkit_disable_sandbox: read("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS"),
        }
    }

    fn non_empty(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|s| !s.is_empty())
    }

    /// Classifies the active display server matching winit/Rune's Linux backend
    /// selection rules.
    pub(crate) fn display_server(&self) -> LinuxDisplayServer {
        let has_wayland = Self::non_empty(self.wayland_display.as_deref()).is_some();
        let has_x11 = Self::non_empty(self.x11_display.as_deref()).is_some();

        if !has_wayland && !has_x11 {
            return LinuxDisplayServer::Headless;
        }

        let winit_backend =
            Self::non_empty(self.winit_unix_backend.as_deref()).map(str::to_ascii_lowercase);
        let gdk_first_backend = Self::non_empty(self.gdk_backend.as_deref()).and_then(|raw| {
            raw.split(',')
                .map(str::trim)
                .find(|part| !part.is_empty())
                .map(str::to_ascii_lowercase)
        });
        let session_type =
            Self::non_empty(self.xdg_session_type.as_deref()).map(str::to_ascii_lowercase);

        if has_wayland && has_x11 {
            if winit_backend.as_deref() == Some("x11")
                || gdk_first_backend.as_deref() == Some("x11")
                || session_type.as_deref() == Some("x11")
            {
                return LinuxDisplayServer::XWayland;
            }
            return LinuxDisplayServer::Wayland;
        }

        if has_wayland {
            LinuxDisplayServer::Wayland
        } else {
            LinuxDisplayServer::X11
        }
    }

    /// Human-readable display summary including `XDG_CURRENT_DESKTOP` when
    /// available (e.g. `"Wayland (GNOME)"` or `"X11"`).
    pub(crate) fn display_summary(&self) -> String {
        let base = self.display_server().label();
        match Self::non_empty(self.xdg_current_desktop.as_deref()) {
            Some(desktop) => format!("{base} ({desktop})"),
            None => base.to_owned(),
        }
    }

    /// Returns `true` when the environment explicitly disables WebKitGTK's
    /// browser sandbox (`WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS`). Shaman
    /// always fails closed when this is set.
    pub(crate) fn sandbox_disabled_by_env(&self) -> bool {
        let Some(raw) = Self::non_empty(self.webkit_disable_sandbox.as_deref()) else {
            return false;
        };
        !(raw == "0" || raw.eq_ignore_ascii_case("false"))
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
    /// Probes the real running Linux host without disabling sandboxing or
    /// loading GTK/WebKit shared libraries into the process.
    #[cfg(target_os = "linux")]
    pub(crate) fn detect_system() -> Self {
        let env = LinuxDesktopEnv::from_process_env();
        let rune_native_view_supported = NativeView::is_supported();
        let webkit_runtime = detect_webkit_runtime();
        let sandbox = detect_sandbox_probe(&env, rune_native_view_supported);
        Self {
            env,
            rune_native_view_supported,
            // Pinned Rune 5df8fadfa61b48218d421d16b22280263beccd96 has no Linux
            // Wayland `wl_subsurface` + `wp_viewport` NativeView container.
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
        summary: String,
    },
    WaylandClippingUnsupported {
        summary: String,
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
            Self::RuneNativeViewUnsupported { display, summary } => format!(
                "Rune does not provide a clipped Linux native-view host container on {} ({summary}); showing still preview.",
                display.label()
            ),
            Self::WaylandClippingUnsupported { summary } => format!(
                "Wayland compositor ({summary}) lacks verified clipped subsurface embedding; showing still preview."
            ),
            Self::WebKitRuntimeMissing => "WebKitGTK runtime (libwebkitgtk-6.0 or libwebkit2gtk-4.1) is unavailable; showing still preview.".to_owned(),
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

    let summary = probe.env.display_summary();

    // Gate 3: Require Rune's native-view host container for clipped child embedding,
    // modal occlusion, inert hit-test gating, and focus handoff.
    if !probe.rune_native_view_supported {
        return LinuxVisualDecision::Fallback(LinuxFallbackReason::RuneNativeViewUnsupported {
            display,
            summary,
        });
    }

    // Gate 4: On native Wayland, require verified subsurface + viewport clipping.
    if display == LinuxDisplayServer::Wayland && !probe.wayland_clipped_subsurface_supported {
        return LinuxVisualDecision::Fallback(LinuxFallbackReason::WaylandClippingUnsupported {
            summary,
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

/// Parses `ldconfig -p` output to detect WebKitGTK 6.0 or WebKit2GTK 4.1
/// without executing `dlopen`.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn parse_ldconfig_webkit_runtime(stdout: &str) -> LinuxWebKitRuntime {
    let mut found_41 = false;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(WEBKITGTK_6_SONAME) {
            return LinuxWebKitRuntime::WebKitGtk6;
        }
        if trimmed.starts_with(WEBKIT2GTK_41_SONAME) {
            found_41 = true;
        }
    }
    if found_41 {
        LinuxWebKitRuntime::WebKit2Gtk41
    } else {
        LinuxWebKitRuntime::Missing
    }
}

/// Scans library directories for supported WebKitGTK SONAMEs without loading
/// them into the process.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn find_webkit_runtime_in_dirs(dirs: &[PathBuf]) -> LinuxWebKitRuntime {
    for dir in dirs {
        if dir.join(WEBKITGTK_6_SONAME).exists() {
            return LinuxWebKitRuntime::WebKitGtk6;
        }
    }
    for dir in dirs {
        if dir.join(WEBKIT2GTK_41_SONAME).exists() {
            return LinuxWebKitRuntime::WebKit2Gtk41;
        }
    }
    LinuxWebKitRuntime::Missing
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
fn detect_webkit_runtime() -> LinuxWebKitRuntime {
    let mut dirs = Vec::new();
    if let Some(ld_path) = std::env::var_os("LD_LIBRARY_PATH") {
        dirs.extend(std::env::split_paths(&ld_path));
    }
    dirs.extend(STANDARD_LINUX_LIB_DIRS.iter().map(PathBuf::from));
    let from_dirs = find_webkit_runtime_in_dirs(&dirs);
    if from_dirs != LinuxWebKitRuntime::Missing {
        return from_dirs;
    }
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
fn detect_sandbox_probe(
    env: &LinuxDesktopEnv,
    rune_native_view_supported: bool,
) -> LinuxSandboxProbe {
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

    // Only spawn `bwrap` to probe AppArmor userns exemptions when Rune actually
    // supports native view hosting; otherwise keep startup probe purely passive.
    let bwrap_probe_ok = if rune_native_view_supported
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
}

impl LinuxVisualHost {
    #[cfg(target_os = "linux")]
    pub(crate) fn new() -> Self {
        Self::from_probe(LinuxHostProbe::detect_system())
    }

    pub(crate) fn from_probe(probe: LinuxHostProbe) -> Self {
        let decision = evaluate_linux_capabilities(&probe);
        Self { decision }
    }

    #[cfg(any(all(target_os = "linux", debug_assertions), test))]
    pub(crate) fn decision(&self) -> &LinuxVisualDecision {
        &self.decision
    }
}

impl VisualHost for LinuxVisualHost {
    fn availability(&self) -> VisualHostAvailability {
        // Pinned Rune 5df8fadfa61b48218d421d16b22280263beccd96 does not ship a
        // Linux NativeView container backend yet, so even a synthetic probe that
        // poses `rune_native_view_supported = true` cannot safely mount unless
        // a real backed Rune NativeView + sandboxed WebKitGTK embedder exists.
        if !NativeView::is_supported()
            && matches!(self.decision, LinuxVisualDecision::Supported { .. })
        {
            return VisualHostAvailability::Unavailable(
                "Rune does not provide a Linux native-view host container on this build; showing still preview."
                    .to_owned(),
            );
        }
        self.decision.availability()
    }

    fn ready_to_mount(&self, slot: &NativeView) -> bool {
        let LinuxVisualDecision::Supported { display, .. } = self.decision else {
            return false;
        };
        NativeView::is_supported()
            && slot.is_backed()
            && slot.in_window()
            && LinuxNativeHandleKind::from_slot(slot).matches_display(display)
    }

    fn mount(
        &mut self,
        slot: &NativeView,
        _request: VisualMountRequest,
        _wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String> {
        let handle_kind = LinuxNativeHandleKind::from_slot(slot);
        let (display, runtime) = validate_mount_slot(
            &self.decision,
            slot.is_backed(),
            slot.in_window(),
            handle_kind,
        )?;
        // Fail closed until Rune provides a Linux NativeView host container and
        // a real clipped, sandboxed WebKitGTK embedder is wired against it.
        Err(format!(
            "Linux clipped WebKitGTK embedding ({runtime:?} on {}) requires a Linux Rune NativeView backend; showing still preview.",
            display.label()
        ))
    }
}

// ---------------------------------------------------------------------------
// Linux smoke verification (compiled on Linux debug builds AND cross-platform
// unit tests so Windows/macOS runs also validate the full verification suite)
// ---------------------------------------------------------------------------

/// Entry point invoked by the `harness = false` Linux integration test
/// `tests/linux_visual_webview.rs`.
#[cfg(all(target_os = "linux", debug_assertions))]
pub(crate) fn verify_linux_visual_host_on_main_thread(captured_png: &[u8]) -> Result<(), String> {
    let live_probe = LinuxHostProbe::detect_system();
    // On pinned Rune 5df8fadfa61b48218d421d16b22280263beccd96, Linux NativeView
    // is unbacked and must report unavailable without panicking.
    if NativeView::is_supported() {
        return Err(
            "Rune NativeView::is_supported() became true on Linux; wire the WebKitGTK embedder and update the Linux configuration matrix."
                .to_owned(),
        );
    }
    let live_slot = NativeView::new();
    if live_slot.is_backed() || live_slot.in_window() {
        return Err("expected unbacked Linux NativeView slot on pinned Rune".to_owned());
    }
    if LinuxNativeHandleKind::from_slot(&live_slot) != LinuxNativeHandleKind::Unavailable {
        return Err("expected HandleError::Unavailable from Linux NativeView stub".to_owned());
    }
    let live_host = LinuxVisualHost::new();
    if live_host.availability() == VisualHostAvailability::Available {
        return Err(
            "LinuxVisualHost must fail closed while Rune Linux NativeView is unbacked".to_owned(),
        );
    }
    if live_host.ready_to_mount(&live_slot) {
        return Err("LinuxVisualHost::ready_to_mount must be false for unbacked slot".to_owned());
    }
    verify_linux_visual_host_with_probe(live_probe, captured_png)
}

#[cfg(any(all(target_os = "linux", debug_assertions), test))]
fn verify_linux_visual_host_with_probe(
    probe: LinuxHostProbe,
    captured_png: &[u8],
) -> Result<(), String> {
    use std::time::{Duration, Instant};

    use rune::{Env, Key, KeyEvent, Mods};
    use shaman_client_model::visuals::{VisualCapturedAsset, VisualDocumentBundle};
    use shaman_protocol::{
        Activity, ActivityId, ActivityStatus, AppearanceMode, BROKER_SERVER_NAME, MessageRole,
        MessageStatus, Outlook, PUBLISH_VISUAL_TOOL, SessionId, SessionReference, SessionTimestamp,
        TurnStatus, VisualDisplayMode, VisualId,
    };

    use super::host::{
        VISUAL_CONTENT_RULE_LIST_JSON, VISUAL_DOCUMENT_URL, VisualResourceResolver,
        VisualResourceResponse, allow_navigation, allow_navigation_response,
    };
    use super::theme_css::{DOCUMENTED_THEME_VARIABLES, VisualThemeCss};
    use crate::fixtures;
    use crate::os::{PosedPaths, Services};
    use crate::palette::{PALETTE_LAYER_KEY, PALETTE_PANEL_KEY};
    use crate::platform::Platform;
    use crate::start::StartRequests;
    use crate::theme::{self, Form, Theme};
    use crate::visuals::{
        VIEWER_COPY_SOURCE_KEY, VIEWER_DESCRIPTION_KEY, VIEWER_HEADER_KEY, VIEWER_IMAGE_KEY,
        VIEWER_SOURCE_KEY, VIEWER_TITLE_KEY, VIEWER_VIEW_SOURCE_KEY, VisualKey,
        inline_activate_key, inline_card_key, inline_description_key, inline_expand_key,
        inline_live_key, inline_more_key, inline_preview_key, inline_title_key,
        measured_inline_frame,
    };
    use crate::window::{Window, app};

    // 1. Verify the documented Linux capability matrix across X11, XWayland,
    //    Wayland, headless, missing runtime, missing sandbox tools, and
    //    disabled sandbox override.
    verify_linux_capability_matrix()?;

    // 2. Verify shared isolation rules (resolver, CSP, navigation, content rules).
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

    // 3. Verify LinuxVisualHost fails closed on mount with the live probe.
    let mut linux_host = LinuxVisualHost::from_probe(probe.clone());
    if !matches!(linux_host.decision(), LinuxVisualDecision::Fallback(_)) {
        return Err(format!(
            "expected Fallback decision for Linux probe without Rune NativeView, got {:?}",
            linux_host.decision()
        ));
    }
    let test_slot = NativeView::new();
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
    let visual_id_1 = VisualId::parse("vis_11111111111111111111111111111111")
        .ok_or_else(|| "parse visual_id_1".to_owned())?;
    let visual_id_2 = VisualId::parse("vis_22222222222222222222222222222222")
        .ok_or_else(|| "parse visual_id_2".to_owned())?;
    let visual_id_3 = VisualId::parse("vis_33333333333333333333333333333333")
        .ok_or_else(|| "parse visual_id_3".to_owned())?;
    let mount_req = VisualMountRequest {
        key: VisualKey {
            session: SessionReference::new(Outlook::Local, SessionId::new()),
            visual_id: visual_id_1.clone(),
        },
        title: "Linux latency chart".to_owned(),
        bundle: bundle.clone(),
        theme: light_theme,
        initial_size: [640.0, 360.0],
    };
    if linux_host
        .mount(&test_slot, mount_req, Arc::new(|| {}))
        .is_ok()
    {
        return Err("LinuxVisualHost::mount must fail closed when unsupported".to_owned());
    }

    // 4. Exercise Rune's NativeView scroll-clipping, partial visibility, culling,
    //    modal overlay occlusion, and El::inert geometry directly on Linux.
    verify_rune_native_view_clipping_and_modal_geometry()?;

    // 5. Run a real headless Shaman desktop `Window` configured for
    //    `Platform::Linux` and backed by `LinuxVisualHost`:
    //    - Fallback to stored still + text alternative across Interactive,
    //      OnDemand, and Static modes
    //    - Text-only fallback remains readable when a visual still is absent
    //    - Scrolling past partially visible visual frames
    //    - Overlays (More menu, expanded viewer, View source, Command Palette)
    //      and Escape focus restoration
    //    - Light <-> Dark theme consistency
    let (mut services, _recorded) = Services::recording();
    services.visual_host = Box::new(LinuxVisualHost::from_probe(probe));
    let (start, _requests) = StartRequests::channel();
    let paths = PosedPaths::temporary([]);
    let channel = shaman_managed_client::channel::Channel::new("debug")
        .map_err(|e| format!("channel: {e}"))?;
    let opening = crate::layout::opening(None, Platform::Linux);
    let window = Window::opened_as(opening, channel, start, services, &paths);
    let size = window.size.points();
    let mut rt = app(window).headless_runtime(size, Env::new(false, 2.0));
    rt.frame(0.0);

    let mut msg_ids = Vec::new();
    let mut open_session_ref = None;
    rt.update(|w, _| {
        w.platform = Platform::Linux;
        w.server = crate::whole_window::ServerStanding::Attached;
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

        let sref = SessionReference::new(Outlook::Local, session.id);
        fixtures::open(w, snap);
        for vid in [&visual_id_1, &visual_id_2, &visual_id_3] {
            w.visuals
                .seed_ready(sref.clone(), vid.clone(), captured_png.to_vec());
            w.visuals.seed_ready_source(
                sref.clone(),
                vid.clone(),
                "<!doctype html><html><body><h1>Linux visual</h1></body></html>",
            );
        }
        open_session_ref = Some(sref);
    });
    let session_ref = open_session_ref.ok_or_else(|| "missing open session".to_owned())?;

    // Wait for background Rune PNG decodes to settle.
    let decode_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.update(|w, tx| {
            let _ = w.poll_visuals(tx);
        });
        rt.frame(1.0 / 60.0);
        let all_ready = [&visual_id_1, &visual_id_2, &visual_id_3]
            .iter()
            .all(|vid| {
                matches!(
                    rt.state.visuals.state_of(&VisualKey {
                        session: session_ref.clone(),
                        visual_id: (*vid).clone(),
                    }),
                    crate::pictures::PictureState::Ready(_)
                )
            });
        if all_ready {
            break;
        }
        if Instant::now() >= decode_deadline {
            return Err("timed out waiting for seeded visual still decode".to_owned());
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let first_row_key = shaman_client_model::transcript::UnitKey::Message(msg_ids[0]).to_string();
    let first_card = inline_card_key(&first_row_key, 0);
    let last_card = inline_card_key(
        &shaman_client_model::transcript::UnitKey::Message(msg_ids[2]).to_string(),
        0,
    );

    // Check fallback across all three display modes (`Interactive`, `OnDemand`, `Static`).
    for mode in [
        VisualDisplayMode::Interactive,
        VisualDisplayMode::OnDemand,
        VisualDisplayMode::Static,
    ] {
        rt.update(|w, tx| {
            let _ = w.model.apply(fixtures::settings_event(|settings| {
                settings.visuals.display = mode;
            }));
            let _ = w.poll_visuals(tx);
        });
        rt.frame(1.0 / 60.0);

        if !rt.native_views().is_empty() {
            return Err(format!(
                "Linux fallback must not mount NativeView slots in {mode:?}"
            ));
        }
        let preview = find_el(&rt, &inline_preview_key(&last_card))
            .ok_or_else(|| format!("expected still preview in {mode:?}"))?;
        if preview.role != "image" {
            return Err(format!(
                "expected role \"image\" on fallback preview in {mode:?}, got {:?}",
                preview.role
            ));
        }
        let expected_frame = measured_inline_frame(
            &shaman_protocol::VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 360,
                captured_height: 360,
                truncated: false,
                horizontal_overflow: false,
            },
            rt.state.viewport[1],
        );
        if (preview.rect[3] - expected_frame[1]).abs() > 4.0 {
            return Err(format!(
                "fallback preview height ({}) drifted from reserved measured frame ({})",
                preview.rect[3], expected_frame[1]
            ));
        }
        if find_el(&rt, &inline_activate_key(&last_card)).is_some() {
            return Err(format!(
                "unavailable Linux host must not render Load interactive button in {mode:?}"
            ));
        }
        if find_el(&rt, &inline_live_key(&last_card)).is_some() {
            return Err(format!(
                "unavailable Linux host must not render live container in {mode:?}"
            ));
        }
        let desc = find_el(&rt, &inline_description_key(&last_card))
            .and_then(|e| e.text)
            .unwrap_or_default();
        if !desc.contains("linker memory usage") {
            return Err(format!("missing text alternative description: {desc:?}"));
        }
        let title = find_el(&rt, &inline_title_key(&last_card))
            .and_then(|e| e.text)
            .unwrap_or_default();
        if title != "Peak memory footprint" {
            return Err(format!("unexpected card title: {title:?}"));
        }
    }

    // Exercise scrolling up past partially visible visual frames across the
    // multi-visual transcript until the first visual card is brought into view.
    let viewport_key = crate::transcript::viewport_key(&session_ref);
    let transcript_el = find_el(&rt, &viewport_key)
        .ok_or_else(|| format!("missing Transcript scroll viewport {viewport_key:?}"))?;
    let tx_mid_x = transcript_el.rect[0] + transcript_el.rect[2] * 0.5;
    let tx_mid_y = transcript_el.rect[1] + transcript_el.rect[3] * 0.5;
    let tx_top = transcript_el.rect[1];
    let tx_bot = transcript_el.rect[1] + transcript_el.rect[3];

    // Probe wheel sign (natural vs non-natural scroll): moving toward earlier
    // rows pushes `last_card` downward (increasing its `rect[1]`).
    let before_y = rt.presented(&last_card).map(|(rect, _)| rect[1]);
    rt.wheel(tx_mid_x, tx_mid_y, 40.0);
    rt.frame(1.0 / 60.0);
    let after_y = rt.presented(&last_card).map(|(rect, _)| rect[1]);
    let scroll_up_dy = if after_y > before_y { 120.0 } else { -120.0 };

    let mut saw_partial_frame = false;
    let mut first_fully_visible = false;
    for _ in 0..80 {
        rt.wheel(tx_mid_x, tx_mid_y, scroll_up_dy);
        rt.frame(1.0 / 60.0);
        for msg_id in &msg_ids {
            let ck = inline_card_key(
                &shaman_client_model::transcript::UnitKey::Message(*msg_id).to_string(),
                0,
            );
            if let Some(card) = find_el(&rt, &ck) {
                let top_cut = card.rect[1] < tx_top && card.rect[1] + card.rect[3] > tx_top;
                let bot_cut = card.rect[1] < tx_bot && card.rect[1] + card.rect[3] > tx_bot;
                if top_cut || bot_cut {
                    saw_partial_frame = true;
                }
            }
        }
        if !rt.native_views().is_empty() {
            return Err("scrolling fallback visuals must never spawn native views".to_owned());
        }
        if let Some(expand_el) = find_el(&rt, &inline_expand_key(&first_row_key, 0))
            && expand_el.rect[1] >= tx_top
            && expand_el.rect[1] + expand_el.rect[3] <= tx_bot
            && find_el(&rt, &inline_preview_key(&first_card)).is_some()
        {
            first_fully_visible = true;
            if saw_partial_frame {
                break;
            }
        }
    }
    if !saw_partial_frame {
        return Err(
            "scrolling across multi-visual transcript did not pass through a partially visible frame"
                .to_owned(),
        );
    }
    if !first_fully_visible {
        return Err("scrolling to top did not bring first visual card into view".to_owned());
    }

    // Exercise overlays: open `More` frame menu and verify actions (no Load interactive).
    let more_key = inline_more_key(&first_card);
    press_el(&mut rt, &more_key)?;
    let popup = rt
        .popup_menu()
        .ok_or_else(|| "expected More popup menu to open over visual card".to_owned())?;
    let labels: Vec<&str> = popup
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            rune::PopupEntry::Item(item) => Some(item.title()),
            _ => None,
        })
        .collect();
    if !labels.contains(&"Expand")
        || !labels.contains(&"Save as HTML")
        || !labels.contains(&"View source")
        || labels.contains(&"Load interactive")
    {
        return Err(format!("unexpected Linux More menu items: {labels:?}"));
    }
    let _ = rt.resolve_popup(None);
    rt.frame(1.0 / 60.0);

    // Open expanded visual viewer overlay, toggle View source, then dismiss with Escape.
    let expand_key = inline_expand_key(&first_row_key, 0);
    press_el(&mut rt, &expand_key)?;
    if find_el(&rt, VIEWER_HEADER_KEY).is_none()
        || find_el(&rt, VIEWER_TITLE_KEY).is_none()
        || find_el(&rt, VIEWER_DESCRIPTION_KEY).is_none()
        || find_el(&rt, VIEWER_IMAGE_KEY).is_none()
    {
        return Err("expanded visual viewer overlay did not render expected elements".to_owned());
    }
    press_el(&mut rt, VIEWER_VIEW_SOURCE_KEY)?;
    if find_el(&rt, VIEWER_SOURCE_KEY).is_none() || find_el(&rt, VIEWER_COPY_SOURCE_KEY).is_none() {
        return Err("View source overlay did not render authored HTML source".to_owned());
    }
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    if rt.state.visual_viewer_open() || find_el(&rt, VIEWER_HEADER_KEY).is_some() {
        return Err("Escape did not dismiss visual viewer overlay".to_owned());
    }
    let returned_focus = rt
        .elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key);
    if !matches!(
        returned_focus.as_deref(),
        Some(key) if key == expand_key || key == "composer"
    ) {
        return Err(format!(
            "Escape from visual viewer left unexpected focus: {returned_focus:?}"
        ));
    }

    // Verify text-only fallback when a visual's still preview cannot be fetched:
    // the card keeps its title, meaningful description, and retry control readable.
    rt.update(|w, _| {
        let key = VisualKey {
            session: session_ref.clone(),
            visual_id: visual_id_1.clone(),
        };
        if let Some(crate::run::Ask::Runtime(
            shaman_client_runtime::RuntimeRequest::FetchVisualStill { request, .. },
        )) = w.visuals.retry(key)
        {
            w.land_visual_still(
                request,
                Err(shaman_client_model::visuals::VisualStillFailure::Refused(
                    "Preview unavailable on this host.".to_owned(),
                )),
            );
        }
    });
    rt.frame(1.0 / 60.0);
    let failed_preview = find_el(&rt, &inline_preview_key(&first_card))
        .ok_or_else(|| "expected failed-still fallback frame".to_owned())?;
    if failed_preview.role != "group" {
        return Err(format!(
            "expected failed-still fallback role \"group\", got {:?}",
            failed_preview.role
        ));
    }
    let failed_desc = find_el(&rt, &inline_description_key(&first_card))
        .and_then(|e| e.text)
        .unwrap_or_default();
    if !failed_desc.contains("cold build times across Linux targets") {
        return Err(format!(
            "text alternative missing when still fails: {failed_desc:?}"
        ));
    }

    // Open and dismiss Command Palette modal overlay over the transcript visuals.
    rt.update(|w, _| {
        let _ = w.open_palette();
    });
    rt.frame(1.0 / 60.0);
    if find_el(&rt, PALETTE_LAYER_KEY).is_none() || find_el(&rt, PALETTE_PANEL_KEY).is_none() {
        return Err("Command Palette modal overlay did not open over visual transcript".to_owned());
    }
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    if find_el(&rt, PALETTE_LAYER_KEY).is_some() {
        return Err("Escape did not dismiss Command Palette modal overlay".to_owned());
    }

    // Exercise Light -> Dark theme transition on Linux window.
    rt.update(|w, _| {
        let _ = w.model.apply(fixtures::settings_event(|settings| {
            settings.appearance.mode = AppearanceMode::Dark;
        }));
    });
    rt.frame(1.0 / 60.0);
    if find_el(&rt, &inline_preview_key(&first_card)).is_none() {
        return Err("switching Linux window to dark theme lost visual preview".to_owned());
    }

    if !rt.native_views().is_empty() {
        return Err("unexpected NativeView slots left mounted on Linux fallback host".to_owned());
    }

    Ok(())
}

#[cfg(any(all(target_os = "linux", debug_assertions), test))]
fn find_el(rt: &rune::Runtime<crate::window::Window>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

#[cfg(any(all(target_os = "linux", debug_assertions), test))]
fn press_el(rt: &mut rune::Runtime<crate::window::Window>, key: &str) -> Result<(), String> {
    let (x, y) = rt
        .find(key)
        .ok_or_else(|| format!("could not locate element {key:?} to press"))?;
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    Ok(())
}

/// Exercises Rune's own `El::native_view` scroll-clipping, partial visibility,
/// offscreen culling, `El::inert`, and `El::modal` overlay occlusion invariants
/// on Linux (so whenever Rune gains a Linux `NativeView` backend, layout and
/// occlusion math are already verified on Linux runners).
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
        webkit_runtime: LinuxWebKitRuntime::WebKitGtk6,
        sandbox: healthy_sandbox(),
    };
    if !matches!(
        evaluate_linux_capabilities(&x11_no_rune),
        LinuxVisualDecision::Fallback(LinuxFallbackReason::RuneNativeViewUnsupported {
            display: LinuxDisplayServer::X11,
            ..
        })
    ) {
        return Err("native X11 without Rune NativeView must fall back".to_owned());
    }

    // 2. Native Wayland without Rune NativeView -> Fallback (RuneNativeViewUnsupported { Wayland })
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
        webkit_runtime: LinuxWebKitRuntime::WebKitGtk6,
        sandbox: healthy_sandbox(),
    };
    let wayland_decision = evaluate_linux_capabilities(&wayland_no_rune);
    if !matches!(
        &wayland_decision,
        LinuxVisualDecision::Fallback(LinuxFallbackReason::RuneNativeViewUnsupported {
            display: LinuxDisplayServer::Wayland,
            summary,
        }) if summary == "Wayland (GNOME)"
    ) {
        return Err(format!(
            "native Wayland without Rune NativeView must fall back with desktop summary, got {wayland_decision:?}"
        ));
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

    // 4. XWayland (WINIT_UNIX_BACKEND=x11) without Rune NativeView -> Fallback (XWayland)
    let xwayland_no_rune = LinuxHostProbe {
        env: LinuxDesktopEnv {
            xdg_session_type: Some("wayland".to_owned()),
            wayland_display: Some("wayland-0".to_owned()),
            x11_display: Some(":0".to_owned()),
            winit_unix_backend: Some("x11".to_owned()),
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

    // 5. Headless (no DISPLAY or WAYLAND_DISPLAY) -> Fallback
    let headless = LinuxHostProbe {
        env: LinuxDesktopEnv::default(),
        rune_native_view_supported: true,
        wayland_clipped_subsurface_supported: true,
        webkit_runtime: LinuxWebKitRuntime::WebKitGtk6,
        sandbox: healthy_sandbox(),
    };
    if !matches!(
        evaluate_linux_capabilities(&headless),
        LinuxVisualDecision::Fallback(LinuxFallbackReason::HeadlessEnvironment)
    ) {
        return Err("headless environment must fall back".to_owned());
    }

    // 6. WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1 -> ALWAYS refused even if everything else is present!
    let disabled_sandbox = LinuxHostProbe {
        env: LinuxDesktopEnv {
            xdg_session_type: Some("x11".to_owned()),
            x11_display: Some(":0".to_owned()),
            webkit_disable_sandbox: Some("1".to_owned()),
            ..Default::default()
        },
        rune_native_view_supported: true,
        wayland_clipped_subsurface_supported: true,
        webkit_runtime: LinuxWebKitRuntime::WebKitGtk6,
        sandbox: healthy_sandbox(),
    };
    if !matches!(
        evaluate_linux_capabilities(&disabled_sandbox),
        LinuxVisualDecision::Fallback(LinuxFallbackReason::SandboxDisabledByEnvironment)
    ) {
        return Err(
            "WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1 must unconditionally fail closed"
                .to_owned(),
        );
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
            webkit_runtime: LinuxWebKitRuntime::WebKitGtk6,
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
        webkit_runtime: LinuxWebKitRuntime::WebKitGtk6,
        sandbox: healthy_sandbox(),
    };
    let x11_decision = evaluate_linux_capabilities(&fully_capable_x11);
    if x11_decision
        != (LinuxVisualDecision::Supported {
            display: LinuxDisplayServer::X11,
            runtime: LinuxWebKitRuntime::WebKitGtk6,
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

    #[test]
    fn display_server_classification_handles_x11_xwayland_wayland_and_headless() {
        assert_eq!(
            LinuxDesktopEnv::default().display_server(),
            LinuxDisplayServer::Headless
        );
        assert_eq!(
            LinuxDesktopEnv {
                wayland_display: Some("   ".to_owned()),
                x11_display: Some("".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::Headless
        );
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
                wayland_display: Some("wayland-0".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::Wayland
        );
        // GNOME/KDE Wayland sessions set both WAYLAND_DISPLAY and DISPLAY (for XWayland);
        // Rune runs natively on Wayland unless WINIT_UNIX_BACKEND / GDK_BACKEND / XDG_SESSION_TYPE forces x11.
        assert_eq!(
            LinuxDesktopEnv {
                xdg_session_type: Some("wayland".to_owned()),
                wayland_display: Some("wayland-0".to_owned()),
                x11_display: Some(":0".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::Wayland
        );
        assert_eq!(
            LinuxDesktopEnv {
                xdg_session_type: Some("wayland".to_owned()),
                wayland_display: Some("wayland-0".to_owned()),
                x11_display: Some(":0".to_owned()),
                winit_unix_backend: Some("x11".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::XWayland
        );
        assert_eq!(
            LinuxDesktopEnv {
                wayland_display: Some("wayland-0".to_owned()),
                x11_display: Some(":0".to_owned()),
                gdk_backend: Some("x11,wayland".to_owned()),
                ..Default::default()
            }
            .display_server(),
            LinuxDisplayServer::XWayland
        );
    }

    #[test]
    fn sandbox_disable_env_override_is_always_detected_and_refused() {
        for disabled in ["1", "true", "TRUE", "yes"] {
            let env = LinuxDesktopEnv {
                webkit_disable_sandbox: Some(disabled.to_owned()),
                ..Default::default()
            };
            assert!(
                env.sandbox_disabled_by_env(),
                "expected {disabled:?} to trigger sandbox refusal"
            );
        }
        for safe in [None, Some(""), Some("0"), Some("false"), Some("FALSE")] {
            let env = LinuxDesktopEnv {
                webkit_disable_sandbox: safe.map(str::to_owned),
                ..Default::default()
            };
            assert!(
                !env.sandbox_disabled_by_env(),
                "expected {safe:?} not to be treated as sandbox disable"
            );
        }
    }

    #[test]
    fn ldconfig_and_directory_probes_prefer_webkitgtk_6_over_41_and_ignore_40() {
        let ldconfig_both = "\
            \tlibwebkit2gtk-4.0.so.37 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.0.so.37\n\
            \tlibwebkit2gtk-4.1.so.0 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.1.so.0\n\
            \tlibwebkitgtk-6.0.so.4 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libwebkitgtk-6.0.so.4\n";
        assert_eq!(
            parse_ldconfig_webkit_runtime(ldconfig_both),
            LinuxWebKitRuntime::WebKitGtk6
        );
        assert_eq!(
            LinuxWebKitRuntime::WebKitGtk6.soname(),
            Some(WEBKITGTK_6_SONAME)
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
        assert_eq!(
            find_webkit_runtime_in_dirs(&[dir.path().to_path_buf()]),
            LinuxWebKitRuntime::Missing
        );
        std::fs::write(dir.path().join(WEBKIT2GTK_41_SONAME), b"").unwrap();
        assert_eq!(
            find_webkit_runtime_in_dirs(&[dir.path().to_path_buf()]),
            LinuxWebKitRuntime::WebKit2Gtk41
        );
        std::fs::write(dir.path().join(WEBKITGTK_6_SONAME), b"").unwrap();
        assert_eq!(
            find_webkit_runtime_in_dirs(&[dir.path().to_path_buf()]),
            LinuxWebKitRuntime::WebKitGtk6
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
            webkit_runtime: LinuxWebKitRuntime::WebKitGtk6,
            sandbox: LinuxSandboxProbe {
                sandbox_disabled_by_env: false,
                in_flatpak: false,
                has_bwrap: true,
                has_xdg_dbus_proxy: true,
                userns: UsernsAvailability::Available,
            },
        };
        let png = crate::pictures::assets::solid_png(4, 4, [0x22, 0x77, 0xcc]);
        verify_linux_visual_host_with_probe(probe, &png)
            .expect("Linux visual host smoke verification should pass");
    }
}
