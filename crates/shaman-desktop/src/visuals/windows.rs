//! Isolated Windows WebView2 implementation of [`VisualHost`] (`#1229`).
//!
//! Security & isolation layers enforced on every mounted visual (new or
//! replayed):
//! 1. **Ephemeral private storage:** a dedicated temporary user-data folder per
//!    host (`%TEMP%\shaman-visual-wv2-<pid>-<uuid>`) with
//!    `ExclusiveUserDataFolderAccess = true`, `AllowSingleSignOnUsingOSPrimaryAccount = false`,
//!    `AreBrowserExtensionsEnabled = false`, and `IsCustomCrashReportingEnabled = true`,
//!    paired with per-visual `ICoreWebView2Environment10` controller options
//!    setting `IsInPrivateModeEnabled = true` and a unique `ProfileName`.
//!    No cookies, caches, credentials, or web storage persist or cross between
//!    visuals, and the ephemeral folder is cleaned up on teardown (with stale
//!    dead-PID folders swept on host startup).
//! 2. **Browser-level network lockdown:** passes Chromium flags that blackhole
//!    DNS (`--host-resolver-rules="MAP * ~NOTFOUND"`), disable background
//!    networking/sync/component updates, disable non-proxied WebRTC UDP, and
//!    route any stray proxy attempts to a dead loopback port — while never
//!    weakening Chromium's sandbox.
//! 3. **In-memory origin & request interception:** loads the visual on the
//!    synthetic non-routable RFC 2606 origin `https://visual.shaman.invalid/`
//!    (matching `preview_visual`'s Chromium CDP origin so ES modules and
//!    webfonts load over CORS from the `sandbox allow-scripts` opaque document
//!    origin) and intercepts every request (`*`, all resource contexts and
//!    request source kinds) via `WebResourceRequested`, serving only the
//!    immutable HTML document and captured bound assets resolved by
//!    [`VisualResourceResolver`] with [`VISUAL_HTTPS_CSP_HEADER`],
//!    `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, and
//!    `Cache-Control: no-store`. Every other request receives a synthetic
//!    `403 Forbidden` response without touching the network or filesystem.
//! 4. **Strict navigation, popup, permission, download & UI lockdown:**
//!    `NavigationStarting` cancels everything outside
//!    `https://visual.shaman.invalid/index.html` (and same-document `#`
//!    fragments), `FrameNavigationStarting` cancels all subframe navigations,
//!    `NewWindowRequested` blocks popups, `PermissionRequested` denies every
//!    permission, `DownloadStarting` cancels downloads, `ContextMenuRequested`
//!    suppresses browser menus, and `ScriptDialogOpening` suppresses modal JS
//!    dialogs.
//! 5. **Zero privileged bridge:** disables `IsWebMessageEnabled`,
//!    `AreHostObjectsAllowed`, `AreDevToolsEnabled`, `AreDefaultContextMenusEnabled`,
//!    `AreDefaultScriptDialogsEnabled`, `AreBrowserAcceleratorKeysEnabled`,
//!    `IsGeneralAutofillEnabled`, `IsPasswordAutosaveEnabled`,
//!    `IsStatusBarEnabled`, `IsZoomControlEnabled`, `IsPinchZoomEnabled`,
//!    `IsSwipeNavigationEnabled`, `IsBuiltInErrorPageEnabled`, and
//!    `IsReputationCheckingRequired`. Injects only the frozen, unprivileged
//!    `window.shaman = { isPreview: false, appearance, ready() }` and documented
//!    `--shaman-*` CSS custom properties via `AddScriptToExecuteOnDocumentCreated`.
//! 6. **Fail-closed fallback:** if WebView2 Runtime is missing or too old to
//!    support required isolation interfaces (`ICoreWebView2Environment10`,
//!    `IsInPrivateModeEnabled`, `WebResourceRequested`, bootstrap script
//!    registration), mounting fails closed and callers show the stored still.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rune::NativeView;
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use uuid::Uuid;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, COREWEBVIEW2_COLOR,
    COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, COREWEBVIEW2_MOVE_FOCUS_REASON_NEXT,
    COREWEBVIEW2_MOVE_FOCUS_REASON_PREVIOUS, COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC,
    COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_PREFERRED_COLOR_SCHEME,
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL, CreateCoreWebView2EnvironmentWithOptions,
    GetAvailableCoreWebView2BrowserVersionString, ICoreWebView2, ICoreWebView2_3, ICoreWebView2_4,
    ICoreWebView2_11, ICoreWebView2_13, ICoreWebView2_19, ICoreWebView2_22,
    ICoreWebView2Controller, ICoreWebView2Controller2, ICoreWebView2Controller3,
    ICoreWebView2Environment, ICoreWebView2Environment10, ICoreWebView2EnvironmentOptions,
    ICoreWebView2Settings3, ICoreWebView2Settings4, ICoreWebView2Settings5, ICoreWebView2Settings6,
    ICoreWebView2Settings8,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CapturePreviewCompletedHandler, ContextMenuRequestedEventHandler,
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DownloadStartingEventHandler,
    MoveFocusRequestedEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, ScriptDialogOpeningEventHandler,
    TrySuspendCompletedHandler, WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CLASS_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, GetLastError, HINSTANCE,
    HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, IStream, STREAM_SEEK_SET,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetExitCodeProcess, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHCreateMemStream, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GA_ROOT, GW_CHILD, GetAncestor,
    GetClientRect, GetForegroundWindow, GetWindow, GetWindowThreadProcessId, HHOOK, IsChild,
    IsWindow, IsWindowVisible, MSLLHOOKSTRUCT, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE,
    SetWindowsHookExW, ShowWindow, UnhookWindowsHookEx, WH_MOUSE_LL, WM_DPICHANGED_AFTERPARENT,
    WM_ERASEBKGND, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_MOVE, WM_NCDESTROY, WM_SETFOCUS, WM_SIZE,
    WM_WINDOWPOSCHANGED, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_TABSTOP,
    WindowFromPoint,
};
use windows_core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w};

use super::host::{
    VISUAL_HTTPS_CSP_HEADER, VISUAL_HTTPS_DOCUMENT_ORIGIN, VISUAL_HTTPS_DOCUMENT_URL,
    VisualResourceResolver, VisualResourceResponse, allow_navigation_for_url, validate_png_bytes,
};
use super::theme_css::VisualThemeCss;
use crate::os::{
    HostedVisual, VisualHost, VisualHostAvailability, VisualInstanceEvent, VisualMountRequest,
};
use crate::theme::Form;

/// Prefix for Shaman's ephemeral WebView2 user-data folders in `%TEMP%`.
const UDF_DIR_PREFIX: &str = "shaman-visual-wv2-";

/// Win32 `STILL_ACTIVE` exit status code returned by `GetExitCodeProcess`.
const STILL_ACTIVE_EXIT_CODE: u32 = 259;

/// Defense-in-depth Chromium browser arguments applied to the isolated WebView2
/// environment. Never weakens Chromium's sandbox.
const ADDITIONAL_BROWSER_ARGUMENTS: &str = "\
    --disable-background-networking \
    --disable-sync \
    --disable-default-apps \
    --disable-component-update \
    --host-resolver-rules=\"MAP * ~NOTFOUND\" \
    --proxy-server=http://127.0.0.1:0 \
    --proxy-bypass-list=<-loopback> \
    --force-webrtc-ip-handling-policy=disable_non_proxied_udp";

/// NUL-terminated UTF-16 window class name for our per-visual WebView2 host child `HWND`.
const HOST_CLASS_NAME: &[u16] = &[
    b'S' as u16,
    b'h' as u16,
    b'a' as u16,
    b'm' as u16,
    b'a' as u16,
    b'n' as u16,
    b'V' as u16,
    b'i' as u16,
    b's' as u16,
    b'u' as u16,
    b'a' as u16,
    b'l' as u16,
    b'W' as u16,
    b'e' as u16,
    b'b' as u16,
    b'V' as u16,
    b'i' as u16,
    b'e' as u16,
    b'w' as u16,
    b'H' as u16,
    b'o' as u16,
    b's' as u16,
    b't' as u16,
    0,
];

/// Subclass identifier for intercepting `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` on
/// WebView2's direct in-process child window (`Chrome_WidgetWin_0`).
const WEBVIEW_CHILD_WHEEL_SUBCLASS_ID: usize = 0x5348_5748; // "SHWH"

thread_local! {
    /// Thread-local map from our `ShamanVisualWebViewHost` `HWND` (`usize`) to the
    /// live single-threaded [`VisualState`] so `host_wndproc` can synchronize bounds,
    /// position, and keyboard focus safely without storing raw pointers in `GWLP_USERDATA`.
    /// Holds only `Weak` dispatch pointers; ownership stays with the window's `HostedVisual`.
    static HOST_STATES: RefCell<HashMap<usize, Weak<RefCell<VisualState>>>> =
        RefCell::new(HashMap::new());
    /// Scoped `WH_MOUSE_LL` hook installed only while at least one live visual host
    /// exists on this UI thread, translating hardware mouse-wheel events over unfocused
    /// WebView2 child HWNDs (including out-of-process `Chrome_RenderWidgetHostHWND`)
    /// into [`VisualInstanceEvent::WheelDelta`] events on the visual's sink while
    /// keeping hover, clicks, and drag immediate.
    static WHEEL_HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
}

fn ensure_wheel_hook_installed() {
    WHEEL_HOOK.with(|slot| {
        if slot.get().is_some() {
            return;
        }
        // SAFETY: installs a panic-shielded `WH_MOUSE_LL` callback scoped to the lifetime
        // of live visual hosts on this UI thread and removed as soon as the last host drops.
        if let Ok(hook) =
            unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_wheel_proc), None, 0) }
        {
            slot.set(Some(hook));
        }
    });
}

fn remove_wheel_hook_if_idle() {
    let is_empty = HOST_STATES
        .try_with(|map| map.borrow().is_empty())
        .unwrap_or(true);
    if !is_empty {
        return;
    }
    let _ = WHEEL_HOOK.try_with(|slot| {
        if let Some(hook) = slot.take() {
            // SAFETY: unhooks the `HHOOK` previously returned by `SetWindowsHookExW`.
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    });
}

/// Standard Win32 mouse-wheel detent (`WHEEL_DELTA`).
const WIN32_WHEEL_DELTA: f32 = 120.0;

/// Logical scroll points per standard mouse-wheel detent on Windows, matching
/// Rune's default 3-line Windows notch (`3 * 100 / 3 = 100.0` pt).
const WIN32_WHEEL_POINTS_PER_NOTCH: f32 = 100.0;

fn wheel_delta_points(msg: u32, wheel_delta: i16) -> Option<(f32, f32)> {
    if wheel_delta == 0 {
        return None;
    }
    let pts = (f32::from(wheel_delta) / WIN32_WHEEL_DELTA) * WIN32_WHEEL_POINTS_PER_NOTCH;
    match msg {
        WM_MOUSEWHEEL => Some((0.0, pts)),
        WM_MOUSEHWHEEL => Some((-pts, 0.0)),
        _ => None,
    }
}

/// Pushes a logical-point [`VisualInstanceEvent::WheelDelta`] onto the visual's
/// event sink (waking Rune's frame loop) so unfocused inline wheel input scrolls
/// the host Transcript directly without relying on synthetic Win32 mouse messages.
fn push_wheel_delta(state_rc: &Rc<RefCell<VisualState>>, msg: u32, wheel_delta: i16) {
    let Some((dx, dy)) = wheel_delta_points(msg, wheel_delta) else {
        return;
    };
    let sink = {
        let state = state_rc.borrow();
        if !state.alive || state.input_capture {
            return;
        }
        Arc::clone(&state.sink)
    };
    sink.push(VisualInstanceEvent::WheelDelta { dx, dy });
}

unsafe extern "system" fn low_level_wheel_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        if msg == WM_MOUSEWHEEL || msg == WM_MOUSEHWHEEL {
            let intercepted = catch_unwind(AssertUnwindSafe(|| {
                let info = unsafe { (lparam.0 as *const MSLLHOOKSTRUCT).as_ref() }?;
                let pt = info.pt;
                let hit = unsafe { WindowFromPoint(pt) };
                if hit.0.is_null() {
                    return None;
                }
                let fg = unsafe { GetForegroundWindow() };
                if fg.0.is_null() {
                    return None;
                }
                let target_state = HOST_STATES
                    .try_with(|map| {
                        for (&host_raw, weak) in map.borrow().iter() {
                            let Some(state_rc) = weak.upgrade() else {
                                continue;
                            };
                            let (alive, revealed, suspended, input_capture) = {
                                let st = state_rc.borrow();
                                (st.alive, st.revealed, st.suspended, st.input_capture)
                            };
                            if !alive || !revealed || suspended || input_capture {
                                continue;
                            }
                            let host_hwnd = HWND(host_raw as *mut _);
                            if !unsafe { IsWindowVisible(host_hwnd).as_bool() } {
                                continue;
                            }
                            if hit != host_hwnd && !unsafe { IsChild(host_hwnd, hit).as_bool() } {
                                continue;
                            }
                            let root = unsafe { GetAncestor(host_hwnd, GA_ROOT) };
                            if !root.0.is_null() && root != host_hwnd && root == fg {
                                return Some(state_rc);
                            }
                        }
                        None
                    })
                    .ok()
                    .flatten()?;
                let wheel_delta = ((info.mouseData >> 16) & 0xFFFF) as i16;
                push_wheel_delta(&target_state, msg, wheel_delta);
                Some(())
            }));
            if matches!(intercepted, Ok(Some(()))) {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: forwards unhandled events along the Windows hook chain.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn webview_child_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| {
        match msg {
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let host_hwnd = HWND(ref_data as *mut _);
                if let Some(state_rc) = lookup_host_state(host_hwnd)
                    && !state_rc.borrow().input_capture
                {
                    let wheel_delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    push_wheel_delta(&state_rc, msg, wheel_delta);
                    return Some(LRESULT(0));
                }
            }
            WM_NCDESTROY => {
                let host_hwnd = HWND(ref_data as *mut _);
                if let Some(state_rc) = lookup_host_state(host_hwnd) {
                    let mut state = state_rc.borrow_mut();
                    if state.subclassed_child == Some(hwnd) {
                        state.subclassed_child = None;
                    }
                }
                // SAFETY: detaches our subclass before the child HWND is destroyed.
                let _ = unsafe {
                    RemoveWindowSubclass(
                        hwnd,
                        Some(webview_child_subclass_proc),
                        WEBVIEW_CHILD_WHEEL_SUBCLASS_ID,
                    )
                };
            }
            _ => {}
        }
        None
    }));

    match handled {
        Ok(Some(ret)) => ret,
        Ok(None) | Err(_) => {
            // SAFETY: chains unhandled messages to WebView2's original child window procedure.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
    }
}

fn attach_webview_child_wheel_subclass(state_rc: &Rc<RefCell<VisualState>>, host_hwnd: HWND) {
    if host_hwnd.0.is_null() || !unsafe { IsWindow(Some(host_hwnd)).as_bool() } {
        return;
    }
    // SAFETY: inspects the direct child HWND created by `CreateCoreWebView2Controller(host_hwnd)`.
    let Ok(child) = (unsafe { GetWindow(host_hwnd, GW_CHILD) }) else {
        return;
    };
    if child.0.is_null() {
        return;
    }
    let mut child_pid: u32 = 0;
    let _ = unsafe { GetWindowThreadProcessId(child, Some(&mut child_pid)) };
    if child_pid != unsafe { GetCurrentProcessId() } {
        return;
    }
    // SAFETY: `child` belongs to our process/UI thread; `ref_data` carries our `host_hwnd`
    // for safe lookup in `HOST_STATES` (no raw Rust pointer owned by the subclass).
    if unsafe {
        SetWindowSubclass(
            child,
            Some(webview_child_subclass_proc),
            WEBVIEW_CHILD_WHEEL_SUBCLASS_ID,
            host_hwnd.0 as usize,
        )
        .as_bool()
    } {
        state_rc.borrow_mut().subclassed_child = Some(child);
    }
}

fn register_host_hwnd(hwnd: HWND, state: &Rc<RefCell<VisualState>>) {
    if !hwnd.0.is_null() {
        HOST_STATES.with(|map| {
            map.borrow_mut()
                .insert(hwnd.0 as usize, Rc::downgrade(state));
        });
        ensure_wheel_hook_installed();
    }
}

fn unregister_host_hwnd(hwnd: HWND) {
    if !hwnd.0.is_null() {
        let _ = HOST_STATES.try_with(|map| {
            map.borrow_mut().remove(&(hwnd.0 as usize));
        });
        remove_wheel_hook_if_idle();
    }
}

fn lookup_host_state(hwnd: HWND) -> Option<Rc<RefCell<VisualState>>> {
    if hwnd.0.is_null() {
        return None;
    }
    HOST_STATES
        .try_with(|map| map.borrow().get(&(hwnd.0 as usize)).and_then(Weak::upgrade))
        .ok()
        .flatten()
}

fn ensure_host_window_class(hinstance: HMODULE) -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_wndproc),
            hInstance: HINSTANCE(hinstance.0),
            lpszClassName: PCWSTR::from_raw(HOST_CLASS_NAME.as_ptr()),
            ..Default::default()
        };
        // SAFETY: `wc` is fully initialized with a static NUL-terminated UTF-16 class name
        // and a panic-shielded `extern "system"` window procedure.
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom != 0 {
            return true;
        }
        // SAFETY: reads thread-local Win32 error state.
        unsafe { GetLastError() == ERROR_CLASS_ALREADY_EXISTS }
    })
}

unsafe extern "system" fn host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| {
        match msg {
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                if let Some(state_rc) = lookup_host_state(hwnd) {
                    sync_controller_bounds(&state_rc, hwnd);
                }
                return Some(LRESULT(0));
            }
            WM_MOVE | WM_WINDOWPOSCHANGED | WM_DPICHANGED_AFTERPARENT => {
                if let Some(state_rc) = lookup_host_state(hwnd) {
                    sync_controller_position(&state_rc, true);
                    if msg == WM_DPICHANGED_AFTERPARENT {
                        sync_controller_bounds(&state_rc, hwnd);
                    }
                }
            }
            WM_SETFOCUS => {
                if let Some(state_rc) = lookup_host_state(hwnd) {
                    let controller = state_rc.borrow().controller.clone();
                    if let Some(controller) = controller {
                        // SAFETY: UI-thread COM call forwarding keyboard focus into WebView2.
                        let _ = unsafe {
                            controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
                        };
                    }
                }
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                if let Some(state_rc) = lookup_host_state(hwnd)
                    && !state_rc.borrow().input_capture
                {
                    // Prioritize transcript scrolling until deliberate focus gives wheel input
                    // to the visual.
                    let wheel_delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    push_wheel_delta(&state_rc, msg, wheel_delta);
                    return Some(LRESULT(0));
                }
            }
            WM_NCDESTROY => {
                if let Some(state_rc) = lookup_host_state(hwnd) {
                    state_rc.borrow_mut().hwnd_alive = false;
                }
                unregister_host_hwnd(hwnd);
            }
            _ => {}
        }
        None
    }));

    match handled {
        Ok(Some(ret)) => ret,
        Ok(None) | Err(_) => {
            // SAFETY: forwards unhandled messages to Win32's default window procedure.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn host_screen_origin(hwnd: HWND) -> Option<(i32, i32)> {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return None;
    }
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `hwnd` is a live window on the UI thread; `ClientToScreen` maps client `(0, 0)`
    // into screen coordinates so ancestor scroll moves and top-level drags are detected.
    if unsafe { ClientToScreen(hwnd, &mut pt).as_bool() } {
        Some((pt.x, pt.y))
    } else {
        None
    }
}

fn sync_controller_bounds(state_rc: &Rc<RefCell<VisualState>>, hwnd: HWND) {
    let controller = state_rc.borrow().controller.clone();
    let Some(controller) = controller else {
        return;
    };
    let mut rc = RECT::default();
    // SAFETY: `hwnd` is our live child window on the UI thread.
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
        // SAFETY: updates WebView2 composition bounds to fill our host `HWND` client rect.
        let _ = unsafe { controller.SetBounds(rc) };
        sync_controller_position(state_rc, true);
    }
}

/// Checks `host_hwnd`'s current screen-space origin via `ClientToScreen` and calls
/// `ICoreWebView2Controller::NotifyParentWindowPositionChanged` whenever the origin
/// moved (including ancestor scroll moves and top-level window drags) or `force` is set.
fn sync_controller_position(state_rc: &Rc<RefCell<VisualState>>, force: bool) -> bool {
    let (hwnd_alive, host_hwnd, controller, last_origin) = {
        let state = state_rc.borrow();
        (
            state.hwnd_alive,
            state.host_hwnd,
            state.controller.clone(),
            state.last_screen_origin,
        )
    };
    let Some(controller) = controller else {
        return false;
    };
    if !hwnd_alive {
        return false;
    }
    let current_origin = host_screen_origin(host_hwnd);
    let moved = current_origin.is_some() && current_origin != last_origin;
    if !force && !moved {
        return false;
    }
    {
        let mut state = state_rc.borrow_mut();
        state.last_screen_origin = current_origin;
        #[cfg(debug_assertions)]
        {
            state.position_notifications = state.position_notifications.saturating_add(1);
        }
    }
    // SAFETY: notifies WebView2 on the UI thread that its screen-space position changed so
    // `<select>` popups, tooltips, IME candidate windows, and UIA bounds stay aligned.
    let _ = unsafe { controller.NotifyParentWindowPositionChanged() };
    true
}

fn preferred_color_scheme(form: Form) -> COREWEBVIEW2_PREFERRED_COLOR_SCHEME {
    match form {
        Form::Light => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
        Form::Dark => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
    }
}

/// Keeps the per-visual InPrivate WebView2 profile's `PreferredColorScheme` and
/// Blink's `prefers-color-scheme` media feature synchronized with Shaman's active
/// light/dark theme form so `@media (prefers-color-scheme: ...)` follows Shaman's
/// theme even when pinned opposite to the Windows OS setting or running InPrivate.
fn apply_preferred_color_scheme(webview: &ICoreWebView2, theme: &VisualThemeCss) {
    let scheme = preferred_color_scheme(theme.form);
    let media_params = match theme.form {
        Form::Light => w!(r#"{"features":[{"name":"prefers-color-scheme","value":"light"}]}"#),
        Form::Dark => w!(r#"{"features":[{"name":"prefers-color-scheme","value":"dark"}]}"#),
    };
    // SAFETY: UI-thread COM calls updating `PreferredColorScheme` on this visual's private profile
    // and applying Blink's emulated `prefers-color-scheme` media feature (host-side COM call only;
    // `AreDevToolsEnabled` remains `false` for web content).
    unsafe {
        if let Ok(webview13) = webview.cast::<ICoreWebView2_13>()
            && let Ok(profile) = webview13.Profile()
        {
            let _ = profile.SetPreferredColorScheme(scheme);
        }
        let _ = webview.CallDevToolsProtocolMethod(
            w!("Emulation.setEmulatedMedia"),
            media_params,
            None,
        );
    }
}

/// Ensures STA COM is initialized on the current UI thread, failing closed if the
/// thread is already initialized in an incompatible MTA apartment.
fn ensure_sta_com() -> Result<(), String> {
    // SAFETY: `CoInitializeEx` with `COINIT_APARTMENTTHREADED` is safe to invoke on any UI thread.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr == S_OK || hr == S_FALSE {
        Ok(())
    } else if hr == RPC_E_CHANGED_MODE {
        Err("Interactive visuals require a single-threaded Windows UI apartment (STA).".to_owned())
    } else {
        Err(format!(
            "Could not initialize Windows COM for WebView2 (HRESULT 0x{:08x}).",
            hr.0 as u32
        ))
    }
}

/// Probes whether the Microsoft Edge WebView2 Runtime is installed and available.
fn probe_webview2_runtime() -> VisualHostAvailability {
    let mut version_ptr = PWSTR::null();
    // SAFETY: `GetAvailableCoreWebView2BrowserVersionString` takes an optional browser path
    // (`PCWSTR::null()` searches installed Evergreen WebView2 Runtime) and writes a `CoTaskMem`
    // string into `version_ptr`.
    let res =
        unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version_ptr) };
    let version = if !version_ptr.is_null() {
        take_pwstr(version_ptr)
    } else {
        String::new()
    };
    match res {
        Ok(()) if !version.trim().is_empty() => VisualHostAvailability::Available,
        Ok(()) => VisualHostAvailability::Unavailable(
            "Microsoft Edge WebView2 Runtime reported an empty version; showing still preview."
                .to_owned(),
        ),
        Err(err) => VisualHostAvailability::Unavailable(format!(
            "Microsoft Edge WebView2 Runtime is unavailable ({err}); showing still preview."
        )),
    }
}

/// Formats `(Header-Name, Header-Value)` pairs into WebView2's CRLF-delimited
/// response header string, rejecting any embedded CR/LF characters.
fn format_response_headers(headers: &[(String, String)]) -> String {
    let mut out = String::new();
    for (name, value) in headers {
        let clean_name: String = name.chars().filter(|&c| c != '\r' && c != '\n').collect();
        let clean_value: String = value.chars().filter(|&c| c != '\r' && c != '\n').collect();
        if clean_name.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\r\n");
        }
        out.push_str(&clean_name);
        out.push_str(": ");
        out.push_str(&clean_value);
    }
    out
}

/// Verifies browser arguments never disable Chromium's sandbox.
fn is_safe_browser_arguments(args: &str) -> bool {
    const FORBIDDEN: &[&str] = &[
        "--no-sandbox",
        "--disable-gpu-sandbox",
        "--disable-seccomp-filter-sandbox",
        "--disable-web-security",
        "--allow-file-access-from-files",
        "--allow-running-insecure-content",
    ];
    !args.split_whitespace().any(|token| {
        let lower = token.to_ascii_lowercase();
        FORBIDDEN
            .iter()
            .any(|bad| lower == *bad || lower.starts_with(&format!("{bad}=")))
    })
}

/// Builds a unique valid WebView2 `ProfileName` (alphanumeric + hyphen, <= 64 chars)
/// so every mounted visual runs in its own isolated in-private profile.
fn unique_profile_name() -> String {
    format!("visual-{}", Uuid::new_v4().simple())
}

/// Parses the owning process ID from one of Shaman's ephemeral WebView2 UDF folder names.
fn parse_udf_pid(dir_name: &str) -> Option<u32> {
    let rest = dir_name.strip_prefix(UDF_DIR_PREFIX)?;
    let (pid_str, suffix) = rest.split_once('-')?;
    if suffix.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid_str.parse::<u32>().ok()
}

/// Returns `true` when `pid` is still a running Windows process.
fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` is read-only.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        // Treat failure to open an existing process (e.g. access denied) conservatively unless
        // the OS explicitly reports invalid parameter (process no longer exists).
        return unsafe { GetLastError() != ERROR_INVALID_PARAMETER };
    };
    let mut exit_code: u32 = 0;
    // SAFETY: `handle` is a valid process handle closed immediately below.
    let alive = unsafe { GetExitCodeProcess(handle, &mut exit_code).is_ok() }
        && exit_code == STILL_ACTIVE_EXIT_CODE;
    // SAFETY: closes the handle returned by `OpenProcess`.
    unsafe {
        let _ = CloseHandle(handle);
    }
    alive
}

/// Best-effort cleanup of stale ephemeral WebView2 user-data folders left behind
/// by crashed Shaman processes whose PID is no longer running.
fn sweep_stale_udf_dirs(base_temp: &Path) {
    let Ok(entries) = std::fs::read_dir(base_temp) else {
        return;
    };
    let my_pid = unsafe { GetCurrentProcessId() };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(pid) = parse_udf_pid(name_str) else {
            continue;
        };
        if pid != my_pid && !is_process_alive(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Allocates a fresh private ephemeral user-data folder under `%TEMP%`.
fn create_ephemeral_udf_dir() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    sweep_stale_udf_dirs(&base);
    let pid = unsafe { GetCurrentProcessId() };
    let dir = base.join(format!("{UDF_DIR_PREFIX}{pid}-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).map_err(|err| {
        format!(
            "Could not create isolated WebView2 user-data folder {}: {err}",
            dir.display()
        )
    })?;
    Ok(dir)
}

/// Removes an ephemeral WebView2 user-data folder. Because `msedgewebview2.exe`
/// releases file locks asynchronously after `controller.Close()`, retries briefly
/// on a detached background thread if an immediate removal hits a sharing lock.
fn remove_udf_dir_best_effort(dir: PathBuf) {
    if !dir.exists() {
        return;
    }
    if std::fs::remove_dir_all(&dir).is_ok() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("shaman-wv2-cleanup".to_owned())
        .spawn(move || {
            for delay_ms in [50, 100, 200, 400, 800, 1500] {
                std::thread::sleep(Duration::from_millis(delay_ms));
                if !dir.exists() || std::fs::remove_dir_all(&dir).is_ok() {
                    break;
                }
            }
        });
}

/// Classifies a failed `NavigationCompleted` event: cancellations we triggered
/// (blocked external links or superseded loads during `restart`) are ignored;
/// genuine load errors fail closed.
fn is_canceled_navigation_error(
    status: i32,
    nav_id: u64,
    canceled_navigations: &mut HashSet<u64>,
) -> bool {
    let was_canceled_by_us = canceled_navigations.remove(&nav_id);
    was_canceled_by_us || status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0
}

struct SharedEventSink {
    events: Mutex<Vec<VisualInstanceEvent>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl SharedEventSink {
    fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            wake,
        })
    }

    fn push(&self, event: VisualInstanceEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
        (self.wake)();
    }

    fn drain(&self) -> Vec<VisualInstanceEvent> {
        self.events
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }
}

type PendingEnvCallback = Box<dyn FnOnce(Result<ICoreWebView2Environment, String>)>;

enum SharedEnvStatus {
    Idle,
    Creating {
        udf_dir: PathBuf,
        waiters: Vec<PendingEnvCallback>,
    },
    Ready {
        env: ICoreWebView2Environment,
        udf_dir: PathBuf,
    },
}

/// Shared ephemeral WebView2 environment owned by one [`WindowsVisualHost`].
/// Each mounted visual creates its own isolated InPrivate controller with a
/// distinct `ProfileName` on top of this environment, and the ephemeral UDF
/// directory is removed on drop or browser-process reset.
struct SharedEnvironment {
    status: RefCell<SharedEnvStatus>,
}

impl SharedEnvironment {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            status: RefCell::new(SharedEnvStatus::Idle),
        })
    }

    fn invalidate(&self) {
        let prev = std::mem::replace(&mut *self.status.borrow_mut(), SharedEnvStatus::Idle);
        match prev {
            SharedEnvStatus::Ready { env, udf_dir } => {
                drop(env);
                remove_udf_dir_best_effort(udf_dir);
            }
            SharedEnvStatus::Creating { udf_dir, waiters } => {
                for waiter in waiters {
                    waiter(Err(
                        "WebView2 environment was reset before initialization finished.".to_owned(),
                    ));
                }
                remove_udf_dir_best_effort(udf_dir);
            }
            SharedEnvStatus::Idle => {}
        }
    }

    #[cfg(debug_assertions)]
    fn current_udf_dir(&self) -> Option<PathBuf> {
        match &*self.status.borrow() {
            SharedEnvStatus::Creating { udf_dir, .. } | SharedEnvStatus::Ready { udf_dir, .. } => {
                Some(udf_dir.clone())
            }
            SharedEnvStatus::Idle => None,
        }
    }

    fn acquire(
        self: &Rc<Self>,
        on_ready: impl FnOnce(Result<ICoreWebView2Environment, String>) + 'static,
    ) {
        let mut on_ready = Some(Box::new(on_ready) as PendingEnvCallback);
        let ready_env = match &*self.status.borrow() {
            SharedEnvStatus::Ready { env, .. } => Some(env.clone()),
            _ => None,
        };
        if let Some(env) = ready_env {
            if let Some(cb) = on_ready.take() {
                cb(Ok(env));
            }
            return;
        }

        let needs_create = {
            let mut status = self.status.borrow_mut();
            match &mut *status {
                SharedEnvStatus::Creating { waiters, .. } => {
                    if let Some(cb) = on_ready.take() {
                        waiters.push(cb);
                    }
                    false
                }
                SharedEnvStatus::Idle => true,
                SharedEnvStatus::Ready { .. } => unreachable!(),
            }
        };
        if !needs_create {
            return;
        }

        let udf_dir = match create_ephemeral_udf_dir() {
            Ok(dir) => dir,
            Err(err) => {
                if let Some(cb) = on_ready.take() {
                    cb(Err(err));
                }
                return;
            }
        };

        *self.status.borrow_mut() = SharedEnvStatus::Creating {
            udf_dir: udf_dir.clone(),
            waiters: on_ready.into_iter().collect(),
        };

        let options = match build_environment_options() {
            Ok(opts) => opts,
            Err(err) => {
                self.fail_creating(err);
                return;
            }
        };

        let udf_hstring = HSTRING::from(udf_dir.as_os_str());
        let shared_weak = Rc::downgrade(self);
        let handler =
            CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env_opt| {
                let _ = catch_unwind(AssertUnwindSafe(move || {
                    let Some(shared) = shared_weak.upgrade() else {
                        return;
                    };
                    match (hr, env_opt) {
                        (Ok(()), Some(env)) => {
                            let waiters = {
                                let mut status = shared.status.borrow_mut();
                                let prev = std::mem::replace(&mut *status, SharedEnvStatus::Idle);
                                match prev {
                                    SharedEnvStatus::Creating { udf_dir, waiters } => {
                                        *status = SharedEnvStatus::Ready {
                                            env: env.clone(),
                                            udf_dir,
                                        };
                                        waiters
                                    }
                                    other => {
                                        *status = other;
                                        Vec::new()
                                    }
                                }
                            };
                            for waiter in waiters {
                                waiter(Ok(env.clone()));
                            }
                        }
                        (Err(err), _) => {
                            shared.fail_creating(format!(
                                "Could not create isolated WebView2 environment: {err}"
                            ));
                        }
                        (Ok(()), None) => {
                            shared.fail_creating(
                                "WebView2 returned a null environment handle.".to_owned(),
                            );
                        }
                    }
                }));
                Ok(())
            }));

        // SAFETY: UI-thread STA call creating an isolated WebView2 environment with our
        // hardened environment options and ephemeral UDF directory.
        let start_res = unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR::from_raw(udf_hstring.as_ptr()),
                &options,
                &handler,
            )
        };
        if let Err(err) = start_res {
            self.fail_creating(format!(
                "Could not start isolated WebView2 environment creation: {err}"
            ));
        }
    }

    fn fail_creating(&self, err: String) {
        let prev = std::mem::replace(&mut *self.status.borrow_mut(), SharedEnvStatus::Idle);
        if let SharedEnvStatus::Creating { udf_dir, waiters } = prev {
            remove_udf_dir_best_effort(udf_dir);
            for waiter in waiters {
                waiter(Err(err.clone()));
            }
        }
    }
}

impl Drop for SharedEnvironment {
    fn drop(&mut self) {
        self.invalidate();
    }
}

fn build_environment_options() -> Result<ICoreWebView2EnvironmentOptions, String> {
    if !is_safe_browser_arguments(ADDITIONAL_BROWSER_ARGUMENTS) {
        return Err("Refused unsafe WebView2 browser arguments.".to_owned());
    }
    let opts = CoreWebView2EnvironmentOptions::default();
    // SAFETY: configuring our newly constructed environment options object before handing it to COM.
    unsafe {
        opts.set_additional_browser_arguments(ADDITIONAL_BROWSER_ARGUMENTS.to_owned());
        opts.set_allow_single_sign_on_using_os_primary_account(false);
        opts.set_exclusive_user_data_folder_access(true);
        opts.set_is_custom_crash_reporting_enabled(true);
        opts.set_enable_tracking_prevention(true);
        opts.set_are_browser_extensions_enabled(false);
    }
    Ok(opts.into())
}

/// Single-threaded UI-thread state for one mounted Windows WebView2 visual.
struct VisualState {
    alive: bool,
    hwnd_alive: bool,
    host_hwnd: HWND,
    subclassed_child: Option<HWND>,
    slot: NativeView,
    revealed: bool,
    suspended: bool,
    webview_suspended: bool,
    input_capture: bool,
    latest_theme: VisualThemeCss,
    resolver: Arc<VisualResourceResolver>,
    sink: Arc<SharedEventSink>,
    shared_env: Weak<SharedEnvironment>,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    bootstrap_script_id: Option<String>,
    canceled_navigations: HashSet<u64>,
    last_screen_origin: Option<(i32, i32)>,
    #[cfg(debug_assertions)]
    position_notifications: usize,
}

/// Minimum interval between OS memory pressure probes.
const MEMORY_PRESSURE_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Physical memory load threshold (%) at which offscreen cached visuals are evicted.
const MEMORY_PRESSURE_LOAD_THRESHOLD: u32 = 90;

/// Available physical RAM floor (256 MiB) below which offscreen cached visuals are evicted.
const MEMORY_PRESSURE_AVAIL_FLOOR_BYTES: u64 = 256 * 1024 * 1024;

#[repr(C)]
struct Win32MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(buffer: *mut Win32MemoryStatusEx) -> i32;
}

fn is_windows_memory_pressure(memory_load_pct: u32, avail_phys_bytes: u64) -> bool {
    memory_load_pct >= MEMORY_PRESSURE_LOAD_THRESHOLD
        || avail_phys_bytes < MEMORY_PRESSURE_AVAIL_FLOOR_BYTES
}

fn query_windows_memory_pressure() -> bool {
    let mut status = Win32MemoryStatusEx {
        dw_length: size_of::<Win32MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: `status.dw_length` is set to `size_of::<Win32MemoryStatusEx>()` as documented by MSDN.
    let ok = unsafe { GlobalMemoryStatusEx(&raw mut status) };
    ok != 0 && is_windows_memory_pressure(status.dw_memory_load, status.ull_avail_phys)
}

fn push_input_capture_script(webview: &ICoreWebView2, capture: bool) {
    let js_h = HSTRING::from(VisualThemeCss::input_capture_script(capture));
    // SAFETY: UI-thread COM call updating wheel capture gating inside the document.
    unsafe {
        let _ = webview.ExecuteScript(PCWSTR::from_raw(js_h.as_ptr()), None);
    }
}

/// Upper bound on live PNG snapshot bytes read out of a WebView2 `IStream`.
const MAX_CAPTURE_PNG_BYTES: usize = 64 * 1024 * 1024;

fn create_memory_stream(bytes: &[u8]) -> Result<IStream, String> {
    if u32::try_from(bytes.len()).is_err() {
        return Err("Captured visual resource exceeds 32-bit IStream limit.".to_owned());
    }
    let init = if bytes.is_empty() { None } else { Some(bytes) };
    // SAFETY: `SHCreateMemStream` copies `bytes` into a COM-owned `IStream`.
    unsafe { SHCreateMemStream(init) }
        .ok_or_else(|| "SHCreateMemStream failed to allocate response stream.".to_owned())
}

fn read_png_from_stream(stream: &IStream) -> Result<Vec<u8>, String> {
    // SAFETY: `stream` is our COM-owned `IStream` populated by `CapturePreview`.
    unsafe {
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(|err| format!("Could not rewind WebView2 capture stream: {err}"))?;
    }
    let mut out = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let mut read = 0u32;
        // SAFETY: `buf` is a live writable buffer of `buf.len()` bytes.
        let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read)) };
        if hr.is_err() {
            return Err(format!(
                "Could not read WebView2 capture stream (HRESULT 0x{:08x}).",
                hr.0 as u32
            ));
        }
        let n = read as usize;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > MAX_CAPTURE_PNG_BYTES {
            return Err("Captured visual PNG exceeded maximum supported size.".to_owned());
        }
        out.extend_from_slice(&buf[..n]);
    }
    validate_png_bytes(&out)?;
    Ok(out)
}

fn configure_webview_settings(webview: &ICoreWebView2) -> Result<(), String> {
    // SAFETY: UI-thread COM calls hardening every security-relevant WebView2 setting.
    unsafe {
        let settings = webview
            .Settings()
            .map_err(|e| format!("ICoreWebView2::Settings failed: {e}"))?;
        settings
            .SetIsScriptEnabled(true)
            .map_err(|e| format!("SetIsScriptEnabled failed: {e}"))?;
        settings
            .SetIsWebMessageEnabled(false)
            .map_err(|e| format!("SetIsWebMessageEnabled failed: {e}"))?;
        settings
            .SetAreHostObjectsAllowed(false)
            .map_err(|e| format!("SetAreHostObjectsAllowed failed: {e}"))?;
        settings
            .SetAreDevToolsEnabled(false)
            .map_err(|e| format!("SetAreDevToolsEnabled failed: {e}"))?;
        settings
            .SetAreDefaultContextMenusEnabled(false)
            .map_err(|e| format!("SetAreDefaultContextMenusEnabled failed: {e}"))?;
        settings
            .SetAreDefaultScriptDialogsEnabled(false)
            .map_err(|e| format!("SetAreDefaultScriptDialogsEnabled failed: {e}"))?;
        settings
            .SetIsStatusBarEnabled(false)
            .map_err(|e| format!("SetIsStatusBarEnabled failed: {e}"))?;
        settings
            .SetIsZoomControlEnabled(false)
            .map_err(|e| format!("SetIsZoomControlEnabled failed: {e}"))?;
        settings
            .SetIsBuiltInErrorPageEnabled(false)
            .map_err(|e| format!("SetIsBuiltInErrorPageEnabled failed: {e}"))?;

        let settings3: ICoreWebView2Settings3 = settings
            .cast()
            .map_err(|e| format!("ICoreWebView2Settings3 unavailable: {e}"))?;
        settings3
            .SetAreBrowserAcceleratorKeysEnabled(false)
            .map_err(|e| format!("SetAreBrowserAcceleratorKeysEnabled failed: {e}"))?;

        if let Ok(settings4) = settings.cast::<ICoreWebView2Settings4>() {
            let _ = settings4.SetIsGeneralAutofillEnabled(false);
            let _ = settings4.SetIsPasswordAutosaveEnabled(false);
        }
        if let Ok(settings5) = settings.cast::<ICoreWebView2Settings5>() {
            let _ = settings5.SetIsPinchZoomEnabled(false);
        }
        if let Ok(settings6) = settings.cast::<ICoreWebView2Settings6>() {
            let _ = settings6.SetIsSwipeNavigationEnabled(false);
        }
        if let Ok(settings8) = settings.cast::<ICoreWebView2Settings8>() {
            let _ = settings8.SetIsReputationCheckingRequired(false);
        }
    }
    Ok(())
}

fn install_isolation_handlers(
    state_rc: &Rc<RefCell<VisualState>>,
    env: &ICoreWebView2Environment,
    controller: &ICoreWebView2Controller,
    webview: &ICoreWebView2,
) -> Result<(), String> {
    let resolver = Arc::clone(&state_rc.borrow().resolver);
    let env_for_resources = env.clone();

    // SAFETY: UI-thread COM calls registering fail-closed resource, navigation, popup,
    // permission, dialog, download, context-menu, focus, and crash handlers BEFORE
    // any document is navigated.
    unsafe {
        // Intercept EVERY URI across ALL resource contexts (and request source kinds when
        // supported on WebView2 >= 1.0.2478).
        if let Ok(webview22) = webview.cast::<ICoreWebView2_22>() {
            webview22
                .AddWebResourceRequestedFilterWithRequestSourceKinds(
                    w!("*"),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                )
                .map_err(|e| {
                    format!("AddWebResourceRequestedFilterWithRequestSourceKinds failed: {e}")
                })?;
        } else {
            webview
                .AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)
                .map_err(|e| format!("AddWebResourceRequestedFilter failed: {e}"))?;
        }

        let mut token = 0i64;
        let resource_handler =
            WebResourceRequestedEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let Some(args) = args_opt else {
                        return;
                    };
                    let uri = args
                        .Request()
                        .ok()
                        .and_then(|req| {
                            let mut pwstr = PWSTR::null();
                            req.Uri(&mut pwstr).ok()?;
                            Some(take_pwstr(pwstr))
                        })
                        .unwrap_or_default();

                    let response = match resolver.resolve(&uri) {
                        VisualResourceResponse::Serve { bytes, headers, .. } => {
                            let header_str = format_response_headers(&headers);
                            let header_h = HSTRING::from(header_str);
                            create_memory_stream(&bytes).ok().and_then(|stream| {
                                env_for_resources
                                    .CreateWebResourceResponse(
                                        &stream,
                                        200,
                                        w!("OK"),
                                        PCWSTR::from_raw(header_h.as_ptr()),
                                    )
                                    .ok()
                            })
                        }
                        VisualResourceResponse::Blocked(_) => None,
                    };

                    let final_response = response.or_else(|| {
                        env_for_resources
                            .CreateWebResourceResponse(
                                None,
                                403,
                                w!("Forbidden"),
                                w!("Content-Type: text/plain\r\nCache-Control: no-store"),
                            )
                            .ok()
                    });
                    if let Some(resp) = final_response {
                        let _ = args.SetResponse(&resp);
                    }
                }));
                Ok(())
            }));
        webview
            .add_WebResourceRequested(&resource_handler, &mut token)
            .map_err(|e| format!("add_WebResourceRequested failed: {e}"))?;

        // Strict main-frame navigation allowlist: only `VISUAL_HTTPS_DOCUMENT_URL` (and its `#` fragments).
        let nav_state = Rc::downgrade(state_rc);
        let nav_starting_handler =
            NavigationStartingEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let Some(args) = args_opt else {
                        return;
                    };
                    let mut uri_ptr = PWSTR::null();
                    let uri = if args.Uri(&mut uri_ptr).is_ok() {
                        take_pwstr(uri_ptr)
                    } else {
                        String::new()
                    };
                    if !allow_navigation_for_url(&uri, VISUAL_HTTPS_DOCUMENT_URL, true) {
                        let _ = args.SetCancel(true);
                        let mut nav_id = 0u64;
                        if args.NavigationId(&mut nav_id).is_ok()
                            && let Some(state) = nav_state.upgrade()
                        {
                            state.borrow_mut().canceled_navigations.insert(nav_id);
                        }
                    }
                }));
                Ok(())
            }));
        webview
            .add_NavigationStarting(&nav_starting_handler, &mut token)
            .map_err(|e| format!("add_NavigationStarting failed: {e}"))?;

        // Unconditionally deny all subframe navigations.
        let frame_nav_handler =
            NavigationStartingEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    if let Some(args) = args_opt {
                        let _ = args.SetCancel(true);
                    }
                }));
                Ok(())
            }));
        webview
            .add_FrameNavigationStarting(&frame_nav_handler, &mut token)
            .map_err(|e| format!("add_FrameNavigationStarting failed: {e}"))?;

        // Report initial load / restart completion or genuine navigation failure.
        let completed_state = Rc::downgrade(state_rc);
        let nav_completed_handler =
            NavigationCompletedEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let Some(state_rc) = completed_state.upgrade() else {
                        return;
                    };
                    let mut state = state_rc.borrow_mut();
                    if !state.alive {
                        return;
                    }
                    let Some(args) = args_opt else {
                        state.sink.push(VisualInstanceEvent::Failed(
                            "WebView2 navigation completed without status.".to_owned(),
                        ));
                        return;
                    };
                    let mut is_success = BOOL(0);
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED;
                    let mut nav_id = 0u64;
                    let _ = args.IsSuccess(&mut is_success);
                    let _ = args.WebErrorStatus(&mut status);
                    let _ = args.NavigationId(&mut nav_id);

                    if is_success.as_bool() {
                        state.canceled_navigations.remove(&nav_id);
                        let capture = state.input_capture;
                        let wv = state.webview.clone();
                        let sink = Arc::clone(&state.sink);
                        drop(state);
                        if let Some(wv) = wv {
                            push_input_capture_script(&wv, capture);
                        }
                        sink.push(VisualInstanceEvent::Ready);
                    } else if !is_canceled_navigation_error(
                        status.0,
                        nav_id,
                        &mut state.canceled_navigations,
                    ) {
                        state.sink.push(VisualInstanceEvent::Failed(format!(
                            "WebView2 navigation failed (status {}).",
                            status.0
                        )));
                    }
                }));
                Ok(())
            }));
        webview
            .add_NavigationCompleted(&nav_completed_handler, &mut token)
            .map_err(|e| format!("add_NavigationCompleted failed: {e}"))?;

        // Block all popups (`window.open`, `target="_blank"`).
        let new_window_handler =
            NewWindowRequestedEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    if let Some(args) = args_opt {
                        let _ = args.SetHandled(true);
                    }
                }));
                Ok(())
            }));
        webview
            .add_NewWindowRequested(&new_window_handler, &mut token)
            .map_err(|e| format!("add_NewWindowRequested failed: {e}"))?;

        // Suppress modal JS dialogs (`alert`, `confirm`, `prompt`, `beforeunload`).
        let dialog_handler =
            ScriptDialogOpeningEventHandler::create(Box::new(move |_sender, _args_opt| Ok(())));
        webview
            .add_ScriptDialogOpening(&dialog_handler, &mut token)
            .map_err(|e| format!("add_ScriptDialogOpening failed: {e}"))?;

        // Deny every browser permission request (camera, mic, geolocation, clipboard, notifications).
        let permission_handler =
            PermissionRequestedEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    if let Some(args) = args_opt {
                        let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
                    }
                }));
                Ok(())
            }));
        webview
            .add_PermissionRequested(&permission_handler, &mut token)
            .map_err(|e| format!("add_PermissionRequested failed: {e}"))?;

        // Block file downloads.
        if let Ok(webview4) = webview.cast::<ICoreWebView2_4>() {
            let download_handler =
                DownloadStartingEventHandler::create(Box::new(move |_sender, args_opt| {
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        if let Some(args) = args_opt {
                            let _ = args.SetCancel(true);
                            let _ = args.SetHandled(true);
                        }
                    }));
                    Ok(())
                }));
            let _ = webview4.add_DownloadStarting(&download_handler, &mut token);
        }

        // Suppress browser context menus.
        if let Ok(webview11) = webview.cast::<ICoreWebView2_11>() {
            let ctx_handler =
                ContextMenuRequestedEventHandler::create(Box::new(move |_sender, args_opt| {
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        if let Some(args) = args_opt {
                            let _ = args.SetHandled(true);
                        }
                    }));
                    Ok(())
                }));
            let _ = webview11.add_ContextMenuRequested(&ctx_handler, &mut token);
        }

        // Fail closed on renderer or browser process crash.
        let crash_state = Rc::downgrade(state_rc);
        let process_failed_handler =
            ProcessFailedEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let Some(state_rc) = crash_state.upgrade() else {
                        return;
                    };
                    let (alive, sink, shared_env) = {
                        let state = state_rc.borrow();
                        (
                            state.alive,
                            Arc::clone(&state.sink),
                            state.shared_env.clone(),
                        )
                    };
                    if !alive {
                        return;
                    }
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
                    if let Some(args) = args_opt {
                        let _ = args.ProcessFailedKind(&mut kind);
                    }
                    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                        && let Some(env_holder) = shared_env.upgrade()
                    {
                        env_holder.invalidate();
                    }
                    sink.push(VisualInstanceEvent::Failed(
                        "Visual WebView2 process terminated.".to_owned(),
                    ));
                }));
                Ok(())
            }));
        webview
            .add_ProcessFailed(&process_failed_handler, &mut token)
            .map_err(|e| format!("add_ProcessFailed failed: {e}"))?;

        // Forward Tab / Shift+Tab exit back into Rune's keyboard focus order.
        let focus_state = Rc::downgrade(state_rc);
        let move_focus_handler =
            MoveFocusRequestedEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let Some(args) = args_opt else {
                        return;
                    };
                    let mut reason = COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC;
                    if args.Reason(&mut reason).is_err() {
                        return;
                    }
                    if reason != COREWEBVIEW2_MOVE_FOCUS_REASON_NEXT
                        && reason != COREWEBVIEW2_MOVE_FOCUS_REASON_PREVIOUS
                    {
                        return;
                    }
                    let backward = reason == COREWEBVIEW2_MOVE_FOCUS_REASON_PREVIOUS;
                    let _ = args.SetHandled(true);
                    if let Some(state_rc) = focus_state.upgrade() {
                        let state = state_rc.borrow();
                        if state.alive {
                            state.slot.tabbed_out(backward);
                        }
                    }
                }));
                Ok(())
            }));
        controller
            .add_MoveFocusRequested(&move_focus_handler, &mut token)
            .map_err(|e| format!("add_MoveFocusRequested failed: {e}"))?;

        // Intercept bare Escape inside the focused WebView2 so Escape releases inline focus
        // or dismisses the expanded viewer cleanly.
        let esc_state = Rc::downgrade(state_rc);
        let accel_handler =
            AcceleratorKeyPressedEventHandler::create(Box::new(move |_sender, args_opt| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let Some(args) = args_opt else {
                        return;
                    };
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
                    let mut vk = 0u32;
                    if args.KeyEventKind(&mut kind).is_err() || args.VirtualKey(&mut vk).is_err() {
                        return;
                    }
                    if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN || vk != u32::from(VK_ESCAPE.0)
                    {
                        return;
                    }
                    let ctrl = (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0;
                    let alt = (GetKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0;
                    let shift = (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0;
                    if ctrl || alt || shift {
                        return;
                    }
                    let _ = args.SetHandled(true);
                    if let Some(state_rc) = esc_state.upgrade() {
                        let state = state_rc.borrow();
                        if state.alive {
                            state.sink.push(VisualInstanceEvent::EscapePressed);
                        }
                    }
                }));
                Ok(())
            }));
        controller
            .add_AcceleratorKeyPressed(&accel_handler, &mut token)
            .map_err(|e| format!("add_AcceleratorKeyPressed failed: {e}"))?;
    }

    Ok(())
}

/// Replaces the document-start bootstrap script (`AddScriptToExecuteOnDocumentCreated`),
/// optionally navigating to [`VISUAL_HTTPS_DOCUMENT_URL`] once registration succeeds.
fn install_bootstrap_script(
    state_rc: &Rc<RefCell<VisualState>>,
    webview: &ICoreWebView2,
    theme: &VisualThemeCss,
    navigate_after: bool,
) {
    let old_id = state_rc.borrow_mut().bootstrap_script_id.take();
    if let Some(old_id) = old_id {
        let old_h = HSTRING::from(old_id);
        // SAFETY: UI-thread COM call removing the previous bootstrap script ID.
        unsafe {
            let _ =
                webview.RemoveScriptToExecuteOnDocumentCreated(PCWSTR::from_raw(old_h.as_ptr()));
        }
    }

    let script_h = HSTRING::from(theme.bootstrap_script());
    let state_weak = Rc::downgrade(state_rc);
    let webview_clone = webview.clone();
    let handler = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
        move |hr, script_id| {
            let _ = catch_unwind(AssertUnwindSafe(move || {
                let Some(state_rc) = state_weak.upgrade() else {
                    return;
                };
                if !state_rc.borrow().alive {
                    return;
                }
                match hr {
                    Ok(()) => {
                        state_rc.borrow_mut().bootstrap_script_id = Some(script_id);
                        if navigate_after {
                            let url_h = HSTRING::from(VISUAL_HTTPS_DOCUMENT_URL);
                            // SAFETY: navigates strictly to our synthetic visual document URL.
                            if let Err(err) =
                                unsafe { webview_clone.Navigate(PCWSTR::from_raw(url_h.as_ptr())) }
                            {
                                state_rc
                                    .borrow()
                                    .sink
                                    .push(VisualInstanceEvent::Failed(format!(
                                        "Could not navigate isolated visual document: {err}"
                                    )));
                            }
                        }
                    }
                    Err(err) => {
                        state_rc
                            .borrow()
                            .sink
                            .push(VisualInstanceEvent::Failed(format!(
                                "Could not install visual bootstrap script: {err}"
                            )));
                    }
                }
            }));
            Ok(())
        },
    ));

    // SAFETY: UI-thread COM call installing our unprivileged document-start bootstrap script.
    if let Err(err) = unsafe {
        webview.AddScriptToExecuteOnDocumentCreated(PCWSTR::from_raw(script_h.as_ptr()), &handler)
    } {
        state_rc
            .borrow()
            .sink
            .push(VisualInstanceEvent::Failed(format!(
                "Could not register visual bootstrap script: {err}"
            )));
    }
}

fn finish_controller_setup(
    state_rc: &Rc<RefCell<VisualState>>,
    env: &ICoreWebView2Environment,
    controller: ICoreWebView2Controller,
) {
    if !state_rc.borrow().alive {
        // SAFETY: visual was dropped before controller creation completed; close immediately.
        unsafe {
            let _ = controller.Close();
        }
        return;
    }

    let setup_result: Result<ICoreWebView2, String> = (|| {
        // SAFETY: UI-thread COM calls configuring controller visibility, transparency,
        // scaling, bounds, settings, and isolation event handlers.
        unsafe {
            if let Ok(controller2) = controller.cast::<ICoreWebView2Controller2>() {
                let _ = controller2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                    A: 0,
                    R: 0,
                    G: 0,
                    B: 0,
                });
            }
            if let Ok(controller3) = controller.cast::<ICoreWebView2Controller3>() {
                let _ = controller3.SetShouldDetectMonitorScaleChanges(true);
            }
            let revealed = state_rc.borrow().revealed;
            controller
                .SetIsVisible(revealed)
                .map_err(|e| format!("SetIsVisible failed: {e}"))?;
            let host_hwnd = state_rc.borrow().host_hwnd;
            let mut rc = RECT::default();
            if GetClientRect(host_hwnd, &mut rc).is_ok() {
                let _ = controller.SetBounds(rc);
            }
            let webview = controller
                .CoreWebView2()
                .map_err(|e| format!("CoreWebView2() failed: {e}"))?;
            configure_webview_settings(&webview)?;
            install_isolation_handlers(state_rc, env, &controller, &webview)?;
            Ok(webview)
        }
    })();

    let webview = match setup_result {
        Ok(wv) => wv,
        Err(reason) => {
            // SAFETY: fail closed — close controller without ever navigating.
            unsafe {
                let _ = controller.Close();
            }
            state_rc
                .borrow()
                .sink
                .push(VisualInstanceEvent::Failed(reason));
            return;
        }
    };

    let (theme, revealed, suspended, host_hwnd) = {
        let mut state = state_rc.borrow_mut();
        state.controller = Some(controller);
        state.webview = Some(webview.clone());
        (
            state.latest_theme.clone(),
            state.revealed,
            state.suspended,
            state.host_hwnd,
        )
    };

    if revealed && !suspended {
        apply_host_visibility(state_rc, host_hwnd, true);
    } else {
        sync_controller_position(state_rc, true);
    }
    attach_webview_child_wheel_subclass(state_rc, host_hwnd);

    // Align the per-visual InPrivate profile's `PreferredColorScheme` with Shaman's active form
    // before initial document navigation, then install the document-start bootstrap script.
    apply_preferred_color_scheme(&webview, &theme);
    install_bootstrap_script(state_rc, &webview, &theme, true);
}

fn apply_host_visibility(state_rc: &Rc<RefCell<VisualState>>, host_hwnd: HWND, revealed: bool) {
    let (hwnd_alive, controller) = {
        let state = state_rc.borrow();
        (state.hwnd_alive, state.controller.clone())
    };
    if hwnd_alive && !host_hwnd.0.is_null() && unsafe { IsWindow(Some(host_hwnd)).as_bool() } {
        let cmd = if revealed { SW_SHOWNOACTIVATE } else { SW_HIDE };
        // SAFETY: toggling visibility of our owned child `HWND` on the UI thread without stealing focus.
        unsafe {
            let _ = ShowWindow(host_hwnd, cmd);
        }
    }
    if let Some(controller) = controller {
        if revealed {
            sync_controller_bounds(state_rc, host_hwnd);
        }
        // SAFETY: toggling WebView2 controller visibility on the UI thread.
        unsafe {
            let _ = controller.SetIsVisible(revealed);
        }
    }
}

/// Live isolated WebView2 instance attached to one Rune [`NativeView`] container.
struct WindowsHostedVisual {
    state: Rc<RefCell<VisualState>>,
    sink: Arc<SharedEventSink>,
}

impl HostedVisual for WindowsHostedVisual {
    fn poll_events(&mut self) -> Vec<VisualInstanceEvent> {
        // Detect ancestor scroll moves and top-level window drags that do not send `WM_MOVE`
        // directly to `host_hwnd`, keeping WebView2 popups, IME, tooltips, and UIA aligned.
        sync_controller_position(&self.state, false);
        self.sink.drain()
    }

    fn set_revealed(&mut self, revealed: bool) {
        let (host_hwnd, effective) = {
            let mut state = self.state.borrow_mut();
            state.revealed = revealed;
            (state.host_hwnd, revealed && !state.suspended)
        };
        apply_host_visibility(&self.state, host_hwnd, effective);
    }

    fn set_suspended(&mut self, suspended: bool) {
        let (host_hwnd, webview, should_reveal) = {
            let mut state = self.state.borrow_mut();
            if state.suspended == suspended {
                return;
            }
            state.suspended = suspended;
            (
                state.host_hwnd,
                state.webview.clone(),
                state.revealed && !suspended,
            )
        };

        if suspended {
            // WebView2 requires `IsVisible == false` before `TrySuspend` can succeed.
            apply_host_visibility(&self.state, host_hwnd, false);
            if let Some(webview) = webview {
                // SAFETY: UI-thread COM calls lowering memory usage and requesting suspension.
                unsafe {
                    if let Ok(webview19) = webview.cast::<ICoreWebView2_19>() {
                        let _ = webview19
                            .SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
                    }
                    if let Ok(webview3) = webview.cast::<ICoreWebView2_3>() {
                        let state_weak = Rc::downgrade(&self.state);
                        let wv3_for_cb = webview3.clone();
                        let handler = TrySuspendCompletedHandler::create(Box::new(
                            move |hr, is_successful| {
                                let _ = catch_unwind(AssertUnwindSafe(|| {
                                    let Some(state_rc) = state_weak.upgrade() else {
                                        return;
                                    };
                                    let mut state = state_rc.borrow_mut();
                                    if !state.alive {
                                        return;
                                    }
                                    if hr.is_ok() && is_successful {
                                        if state.suspended {
                                            state.webview_suspended = true;
                                        } else {
                                            // Visual resumed while `TrySuspend` was in flight:
                                            // immediately resume WebView2 so it never stalls.
                                            state.webview_suspended = false;
                                            let _ = wv3_for_cb.Resume();
                                        }
                                    }
                                }));
                                Ok(())
                            },
                        ));
                        let _ = webview3.TrySuspend(&handler);
                    }
                }
            }
        } else {
            if let Some(webview) = webview {
                // SAFETY: UI-thread COM calls restoring normal memory level and resuming WebView2.
                unsafe {
                    if let Ok(webview19) = webview.cast::<ICoreWebView2_19>() {
                        let _ = webview19.SetMemoryUsageTargetLevel(
                            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
                        );
                    }
                    if let Ok(webview3) = webview.cast::<ICoreWebView2_3>() {
                        let _ = webview3.Resume();
                    }
                }
            }
            self.state.borrow_mut().webview_suspended = false;
            if should_reveal {
                apply_host_visibility(&self.state, host_hwnd, true);
            }
        }
    }

    fn set_input_capture(&mut self, capture: bool) {
        let webview = {
            let mut state = self.state.borrow_mut();
            if state.input_capture == capture {
                return;
            }
            state.input_capture = capture;
            state.webview.clone()
        };
        if let Some(webview) = webview {
            push_input_capture_script(&webview, capture);
        }
    }

    fn apply_theme(&mut self, theme: &VisualThemeCss) {
        let webview = {
            let mut state = self.state.borrow_mut();
            state.latest_theme = theme.clone();
            state.webview.clone()
        };
        if let Some(webview) = webview {
            // Update `PreferredColorScheme` on the visual's InPrivate profile so
            // `@media (prefers-color-scheme: ...)` tracks Shaman's active form, update the
            // document-created bootstrap for any future restart, and push live CSS vars into
            // the running document without reloading or discarding DOM state.
            apply_preferred_color_scheme(&webview, theme);
            install_bootstrap_script(&self.state, &webview, theme, false);
            let live_js = HSTRING::from(theme.live_update_script());
            // SAFETY: UI-thread COM call evaluating live `--shaman-*` CSS custom property update.
            unsafe {
                let _ = webview.ExecuteScript(PCWSTR::from_raw(live_js.as_ptr()), None);
            }
        }
    }

    fn restart(&mut self, theme: &VisualThemeCss) {
        self.set_revealed(false);
        let webview = {
            let mut state = self.state.borrow_mut();
            state.latest_theme = theme.clone();
            state.webview.clone()
        };
        if let Some(webview) = webview {
            apply_preferred_color_scheme(&webview, theme);
            install_bootstrap_script(&self.state, &webview, theme, true);
        }
    }

    fn capture_png(&mut self, request_id: u64) -> Result<(), String> {
        let (webview, alive, revealed, suspended) = {
            let state = self.state.borrow();
            (
                state.webview.clone(),
                state.alive,
                state.revealed,
                state.suspended || state.webview_suspended,
            )
        };
        if !alive || suspended || !revealed {
            return Err("The live visual is not currently visible to capture.".to_owned());
        }
        let Some(webview) = webview else {
            return Err("WebView2 is not ready to capture yet.".to_owned());
        };
        // SAFETY: allocates an empty COM-owned memory `IStream` for `CapturePreview`.
        let stream = unsafe { SHCreateMemStream(None) }
            .ok_or_else(|| "SHCreateMemStream failed to allocate capture stream.".to_owned())?;
        let stream_for_cb = stream.clone();
        let state_weak = Rc::downgrade(&self.state);
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |hr| {
            let _ = catch_unwind(AssertUnwindSafe(move || {
                let Some(state_rc) = state_weak.upgrade() else {
                    return;
                };
                let (alive, sink) = {
                    let state = state_rc.borrow();
                    (state.alive, Arc::clone(&state.sink))
                };
                if !alive {
                    return;
                }
                let result = match hr {
                    Ok(()) => read_png_from_stream(&stream_for_cb),
                    Err(err) => Err(format!("WebView2 live capture failed: {err}")),
                };
                sink.push(VisualInstanceEvent::Captured { request_id, result });
            }));
            Ok(())
        }));
        // SAFETY: UI-thread COM call capturing the current rendered WebView2 viewport as PNG.
        unsafe {
            webview
                .CapturePreview(
                    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                    &stream,
                    &handler,
                )
                .map_err(|err| format!("Could not start WebView2 live capture: {err}"))
        }
    }
}

impl Drop for WindowsHostedVisual {
    fn drop(&mut self) {
        let (controller, host_hwnd, subclassed_child, hwnd_alive) = {
            let mut state = self.state.borrow_mut();
            state.alive = false;
            state.webview = None;
            (
                state.controller.take(),
                state.host_hwnd,
                state.subclassed_child.take(),
                state.hwnd_alive,
            )
        };
        if let Some(child) = subclassed_child
            && !child.0.is_null()
            && unsafe { IsWindow(Some(child)).as_bool() }
        {
            // SAFETY: removes our wheel-forwarding subclass before closing the controller.
            let _ = unsafe {
                RemoveWindowSubclass(
                    child,
                    Some(webview_child_subclass_proc),
                    WEBVIEW_CHILD_WHEEL_SUBCLASS_ID,
                )
            };
        }
        if let Some(controller) = controller {
            // SAFETY: closes the WebView2 controller and releases its in-private profile on the UI thread.
            unsafe {
                let _ = controller.Close();
            }
        }
        unregister_host_hwnd(host_hwnd);
        if hwnd_alive && !host_hwnd.0.is_null() && unsafe { IsWindow(Some(host_hwnd)).as_bool() } {
            // SAFETY: destroys our child `ShamanVisualWebViewHost` window on the UI thread.
            unsafe {
                let _ = DestroyWindow(host_hwnd);
            }
        }
    }
}

/// Windows [`VisualHost`] backed by isolated WebView2 instances embedded inside
/// Rune's [`NativeView`] slots.
pub(crate) struct WindowsVisualHost {
    availability: VisualHostAvailability,
    shared_env: Rc<SharedEnvironment>,
    last_memory_check: Option<Instant>,
}

impl WindowsVisualHost {
    pub(crate) fn new() -> Self {
        Self {
            availability: probe_webview2_runtime(),
            shared_env: SharedEnvironment::new(),
            last_memory_check: None,
        }
    }

    #[cfg(test)]
    fn new_with_availability(availability: VisualHostAvailability) -> Self {
        Self {
            availability,
            shared_env: SharedEnvironment::new(),
            last_memory_check: None,
        }
    }

    fn mount_inner(
        &mut self,
        slot: &NativeView,
        request: VisualMountRequest,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<WindowsHostedVisual, String> {
        if let VisualHostAvailability::Unavailable(reason) = &self.availability {
            return Err(reason.clone());
        }

        ensure_sta_com()?;

        let container_hwnd = match slot.window_handle() {
            Ok(handle) => match handle.as_raw() {
                RawWindowHandle::Win32(win32) => HWND(win32.hwnd.get() as *mut c_void),
                _ => {
                    return Err(
                        "Windows visual host requires a Win32 native view handle.".to_owned()
                    );
                }
            },
            Err(_) => {
                return Err(
                    "Native view container is unavailable for interactive visual.".to_owned(),
                );
            }
        };

        // SAFETY: read-only Win32 validation that `container_hwnd` is live and belongs to this UI thread.
        unsafe {
            if !IsWindow(Some(container_hwnd)).as_bool() {
                return Err("Native view container HWND is no longer valid.".to_owned());
            }
            let owner_tid = GetWindowThreadProcessId(container_hwnd, None);
            if owner_tid != GetCurrentThreadId() {
                return Err(
                    "Interactive visuals must mount on the Windows UI thread owning the container."
                        .to_owned(),
                );
            }
        }

        // SAFETY: `GetModuleHandleW(None)` returns the current executable module handle.
        let hinstance = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        if !ensure_host_window_class(hinstance) {
            return Err("Could not register Win32 window class for WebView2 host.".to_owned());
        }

        let (initial_w, initial_h) = {
            let mut rc = RECT::default();
            // SAFETY: `container_hwnd` is a live thread-owned window validated above.
            let has_rect = unsafe { GetClientRect(container_hwnd, &mut rc).is_ok() };
            let cw = rc.right.saturating_sub(rc.left);
            let ch = rc.bottom.saturating_sub(rc.top);
            if has_rect && cw > 0 && ch > 0 {
                (cw, ch)
            } else {
                (
                    request.initial_size[0].max(240.0).round() as i32,
                    request.initial_size[1].max(120.0).round() as i32,
                )
            }
        };

        // Create our dedicated child host HWND inside Rune's `container_hwnd`, initially hidden
        // (omitting `WS_VISIBLE`) so the stored still stays visible until `NavigationCompleted`
        // emits `Ready` and `set_revealed(true)` reveals it.
        // SAFETY: `HOST_CLASS_NAME` is registered above and `container_hwnd` is a live thread-owned window.
        let title_h = HSTRING::from(&request.title);
        let host_hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR::from_raw(HOST_CLASS_NAME.as_ptr()),
                PCWSTR::from_raw(title_h.as_ptr()),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_TABSTOP,
                0,
                0,
                initial_w,
                initial_h,
                Some(container_hwnd),
                None,
                Some(HINSTANCE(hinstance.0)),
                None,
            )
        }
        .map_err(|e| format!("Could not create WebView2 host child HWND: {e}"))?;

        let sink = SharedEventSink::new(wake);
        let resolver = Arc::new(VisualResourceResolver::with_origin(
            &request.bundle,
            VISUAL_HTTPS_DOCUMENT_ORIGIN,
            VISUAL_HTTPS_CSP_HEADER,
        ));

        let state_rc = Rc::new(RefCell::new(VisualState {
            alive: true,
            hwnd_alive: true,
            host_hwnd,
            subclassed_child: None,
            slot: slot.clone(),
            revealed: false,
            suspended: false,
            webview_suspended: false,
            input_capture: false,
            latest_theme: request.theme,
            resolver,
            sink: Arc::clone(&sink),
            shared_env: Rc::downgrade(&self.shared_env),
            controller: None,
            webview: None,
            bootstrap_script_id: None,
            canceled_navigations: HashSet::new(),
            last_screen_origin: None,
            #[cfg(debug_assertions)]
            position_notifications: 0,
        }));
        register_host_hwnd(host_hwnd, &state_rc);

        // Kick off asynchronous environment acquisition -> per-visual isolated InPrivate
        // controller creation on the Win32 UI message loop.
        let state_weak = Rc::downgrade(&state_rc);
        self.shared_env.acquire(move |env_res| {
            let Some(state_rc) = state_weak.upgrade() else {
                return;
            };
            if !state_rc.borrow().alive {
                return;
            }
            let env = match env_res {
                Ok(env) => env,
                Err(err) => {
                    state_rc.borrow().sink.push(VisualInstanceEvent::Failed(err));
                    return;
                }
            };

            // Fail closed unless `ICoreWebView2Environment10` supports in-private controller options.
            let env10: ICoreWebView2Environment10 = match env.cast() {
                Ok(e10) => e10,
                Err(err) => {
                    state_rc.borrow().sink.push(VisualInstanceEvent::Failed(format!(
                        "WebView2 runtime does not support isolated in-private profiles (ICoreWebView2Environment10): {err}"
                    )));
                    return;
                }
            };

            let controller_options = match unsafe { env10.CreateCoreWebView2ControllerOptions() } {
                Ok(opts) => opts,
                Err(err) => {
                    state_rc.borrow().sink.push(VisualInstanceEvent::Failed(format!(
                        "Could not allocate WebView2 controller options: {err}"
                    )));
                    return;
                }
            };

            let profile_h = HSTRING::from(unique_profile_name());
            // SAFETY: configuring our newly created controller options for strict per-visual
            // InPrivate isolation.
            let opts_res = unsafe {
                controller_options
                    .SetIsInPrivateModeEnabled(true)
                    .and_then(|()| {
                        controller_options.SetProfileName(PCWSTR::from_raw(profile_h.as_ptr()))
                    })
            };
            if let Err(err) = opts_res {
                state_rc.borrow().sink.push(VisualInstanceEvent::Failed(format!(
                    "Could not enable WebView2 in-private isolation: {err}"
                )));
                return;
            }

            let host_hwnd = state_rc.borrow().host_hwnd;
            let state_for_ctrl = Rc::downgrade(&state_rc);
            let env_for_ctrl = env.clone();
            let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |hr, ctrl_opt| {
                    let _ = catch_unwind(AssertUnwindSafe(move || {
                        let Some(state_rc) = state_for_ctrl.upgrade() else {
                            if let Some(ctrl) = ctrl_opt {
                                // SAFETY: visual dropped while controller was creating; close it.
                                unsafe {
                                    let _ = ctrl.Close();
                                }
                            }
                            return;
                        };
                        match (hr, ctrl_opt) {
                            (Ok(()), Some(controller)) => {
                                finish_controller_setup(&state_rc, &env_for_ctrl, controller);
                            }
                            (Err(err), _) => {
                                state_rc.borrow().sink.push(VisualInstanceEvent::Failed(format!(
                                    "Could not create isolated WebView2 controller: {err}"
                                )));
                            }
                            (Ok(()), None) => {
                                state_rc.borrow().sink.push(VisualInstanceEvent::Failed(
                                    "WebView2 returned a null controller handle.".to_owned(),
                                ));
                            }
                        }
                    }));
                    Ok(())
                },
            ));

            // SAFETY: UI-thread COM call attaching the isolated InPrivate WebView2 controller
            // into our child `host_hwnd`.
            if let Err(err) = unsafe {
                env10.CreateCoreWebView2ControllerWithOptions(
                    host_hwnd,
                    &controller_options,
                    &ctrl_handler,
                )
            } {
                state_rc.borrow().sink.push(VisualInstanceEvent::Failed(format!(
                    "Could not start isolated WebView2 controller creation: {err}"
                )));
            }
        });

        Ok(WindowsHostedVisual {
            state: state_rc,
            sink,
        })
    }
}

impl VisualHost for WindowsVisualHost {
    fn availability(&self) -> VisualHostAvailability {
        self.availability.clone()
    }

    fn supports_live_capture(&self) -> bool {
        self.availability == VisualHostAvailability::Available
    }

    fn ready_to_mount(&self, slot: &NativeView) -> bool {
        self.availability == VisualHostAvailability::Available && slot.in_window()
    }

    fn mount(
        &mut self,
        slot: &NativeView,
        request: VisualMountRequest,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String> {
        self.mount_inner(slot, request, wake)
            .map(|hosted| Box::new(hosted) as Box<dyn HostedVisual>)
    }

    fn poll_memory_pressure(&mut self) -> bool {
        let now = Instant::now();
        if let Some(prev) = self.last_memory_check
            && now.duration_since(prev) < MEMORY_PRESSURE_POLL_INTERVAL
        {
            return false;
        }
        self.last_memory_check = Some(now);
        query_windows_memory_pressure()
    }
}

// ---------------------------------------------------------------------------
// Native Windows WebView2 verification harness (debug builds only)
// ---------------------------------------------------------------------------

#[cfg(debug_assertions)]
fn pump_win32_messages(duration: Duration) {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };

    let deadline = Instant::now() + duration;
    let mut msg = MSG::default();
    loop {
        let mut processed = false;
        // SAFETY: pumps messages belonging to the current UI thread without blocking forever.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            processed = true;
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        if !processed {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(debug_assertions)]
fn eval_js_string(webview: &ICoreWebView2, script: &str) -> Result<String, String> {
    use webview2_com::ExecuteScriptCompletedHandler;

    let done: Arc<Mutex<Option<Result<String, String>>>> = Arc::new(Mutex::new(None));
    let done_c = Arc::clone(&done);
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |hr, json_result| {
        let outcome = match hr {
            Ok(()) => Ok(json_result),
            Err(err) => Err(format!("ExecuteScript failed: {err}")),
        };
        if let Ok(mut guard) = done_c.lock() {
            *guard = Some(outcome);
        }
        Ok(())
    }));
    let js_h = HSTRING::from(script);
    // SAFETY: UI-thread COM call evaluating `script` inside WebView2.
    unsafe {
        webview
            .ExecuteScript(PCWSTR::from_raw(js_h.as_ptr()), &handler)
            .map_err(|e| format!("ExecuteScript call failed: {e}"))?;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(raw_res) = done.lock().map_err(|e| e.to_string())?.take() {
            let json_text = raw_res?;
            // WebView2's `ExecuteScript` returns JSON-encoded values (e.g. `"640x360"`, `"1"`, `null`).
            return Ok(unquote_js_json_result(&json_text));
        }
        pump_win32_messages(Duration::from_millis(15));
    }
    Err("timed out waiting for ExecuteScript".to_owned())
}

#[cfg(debug_assertions)]
fn unquote_js_json_result(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "null" {
        return String::new();
    }
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        let mut out = String::with_capacity(trimmed.len() - 2);
        let mut chars = trimmed[1..trimmed.len() - 1].chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).collect();
                        if let Ok(code) = u32::from_str_radix(&hex, 16)
                            && let Some(decoded) = char::from_u32(code)
                        {
                            out.push(decoded);
                        }
                    }
                    Some(other) => out.push(other),
                    None => break,
                }
            } else {
                out.push(ch);
            }
        }
        return out;
    }
    trimmed.to_owned()
}

#[cfg(debug_assertions)]
fn wait_for_ready(hosted: &mut WindowsHostedVisual, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for ev in hosted.poll_events() {
            match ev {
                VisualInstanceEvent::Ready => return Ok(()),
                VisualInstanceEvent::Failed(err) => {
                    return Err(format!("Windows WebView2 failed: {err}"));
                }
                VisualInstanceEvent::EscapePressed
                | VisualInstanceEvent::WheelDelta { .. }
                | VisualInstanceEvent::Captured { .. } => {}
            }
        }
        pump_win32_messages(Duration::from_millis(25));
    }
    Err("Windows WebView2 did not emit Ready before deadline".to_owned())
}

#[cfg(debug_assertions)]
fn check_eq(label: &str, actual: &str, expected: &str) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label}: expected {expected:?}, got {actual:?}"))
    }
}

/// UI-thread native Windows WebView2 verification called by the `harness = false`
/// integration test `tests/windows_visual_webview.rs`.
///
/// Exercises real WebView2 mounting inside a real Win32 window and Rune
/// `NativeView` clip + container hierarchy, captured PNG/JS/ES-module/CSS asset
/// delivery through `WebResourceRequested`, interactive DOM interaction,
/// focus handoff (`WM_SETFOCUS` -> `MoveFocus`), resizing & DPI scaling,
/// ancestor clipping without reflow, overlay/modal visibility toggling without
/// losing DOM state, live `--shaman-*` CSS variable updates without reloading
/// or injecting `color-scheme`, denial of external/Broker/filesystem requests,
/// navigation/popup/storage/host-bridge blocking, `restart`, and ephemeral
/// user-data folder cleanup.
#[cfg(debug_assertions)]
pub(crate) fn verify_webview2_on_ui_thread(captured_png: &[u8]) -> Result<(), String> {
    use shaman_client_model::visuals::{VisualCapturedAsset, VisualDocumentBundle};
    use shaman_protocol::{Outlook, SessionId, SessionReference, VisualId};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetActiveWindow, GetFocus, SetActiveWindow, SetFocus,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetParent, SW_SHOW, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetParent,
        SetWindowPos, WS_OVERLAPPEDWINDOW,
    };

    use crate::theme::{self, Form, Theme};
    use crate::visuals::VisualKey;

    ensure_sta_com()?;
    // SAFETY: best-effort Per-Monitor V2 DPI awareness matching `shaman-desktop`'s manifest.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let mut host = WindowsVisualHost::new();
    if host.availability() != VisualHostAvailability::Available {
        return Err(format!(
            "WindowsVisualHost was not available: {:?}",
            host.availability()
        ));
    }

    // Create a real top-level Win32 host window to parent Rune's `NativeView` clip + container
    // hierarchy so WebView2 renders, sizes, clips, scales, and focuses natively.
    // SAFETY: `GetModuleHandleW(None)` returns this executable's module handle.
    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    const TEST_WIN_CLASS: &[u16] = &[
        b'S' as u16,
        b'h' as u16,
        b'a' as u16,
        b'm' as u16,
        b'a' as u16,
        b'n' as u16,
        b'W' as u16,
        b'v' as u16,
        b'2' as u16,
        b'T' as u16,
        b'e' as u16,
        b's' as u16,
        b't' as u16,
        0,
    ];
    unsafe extern "system" fn test_window_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: plain default window procedure for our verification top-level window.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(test_window_wndproc),
        hInstance: HINSTANCE(hinstance.0),
        lpszClassName: PCWSTR::from_raw(TEST_WIN_CLASS.as_ptr()),
        ..Default::default()
    };
    // SAFETY: registers a plain default Win32 window class for this verification run.
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    struct OwnedWindow(HWND);
    impl Drop for OwnedWindow {
        fn drop(&mut self) {
            if !self.0.0.is_null() && unsafe { IsWindow(Some(self.0)).as_bool() } {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    // SAFETY: creates a real top-level Win32 window on this UI thread (destroyed by `OwnedWindow`).
    let top_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR::from_raw(TEST_WIN_CLASS.as_ptr()),
            w!("Shaman WebView2 Verification"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            -2000,
            -2000,
            900,
            700,
            None,
            None,
            Some(HINSTANCE(hinstance.0)),
            None,
        )
    }
    .map_err(|e| format!("Could not create test Win32 window: {e}"))?;
    let _top_guard = OwnedWindow(top_hwnd);

    // SAFETY: show the offscreen top-level window so Win32 focus and WebView2 rendering work.
    unsafe {
        let _ = ShowWindow(top_hwnd, SW_SHOW);
    }

    // Determine window DPI scale so physical-pixel sizing produces exact CSS pixel dimensions.
    let dpi = unsafe { GetDpiForWindow(top_hwnd) };
    let scale = if dpi > 0 { f64::from(dpi) / 96.0 } else { 1.0 };
    let phys = |css_px: f64| (css_px * scale).round() as i32;

    let slot = NativeView::new();
    let container_hwnd = match slot
        .window_handle()
        .map_err(|err| format!("expected Win32 container handle: {err:?}"))?
        .as_raw()
    {
        RawWindowHandle::Win32(win32) => HWND(win32.hwnd.get() as *mut c_void),
        other => return Err(format!("expected Win32 handle, got {other:?}")),
    };
    // Rune's `NativeView` wraps `container_hwnd` inside `clip_hwnd`. Reparent `clip_hwnd` into
    // `top_hwnd` and size both to 640x360 logical pixels (mirroring Rune's `NativeViews::sync`).
    // SAFETY: `container_hwnd` is a live Rune child `HWND` on this thread whose parent is `clip_hwnd`.
    let clip_hwnd = unsafe { GetParent(container_hwnd) }
        .map_err(|e| format!("Could not read Rune clip_hwnd parent: {e}"))?;
    unsafe {
        let _ = SetParent(clip_hwnd, Some(top_hwnd));
        let _ = SetWindowPos(
            clip_hwnd,
            None,
            0,
            0,
            phys(640.0),
            phys(360.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = ShowWindow(clip_hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            container_hwnd,
            None,
            0,
            0,
            phys(640.0),
            phys(360.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }

    let html = br#"<!doctype html>
<html>
<head>
  <link rel="stylesheet" href="assets/style.css">
</head>
<body>
  <button id="inc" onclick="this.textContent = String(Number(this.textContent) + 1)">0</button>
  <button id="focus-btn" onfocus="window.__btnFocused = true">Focus target</button>
  <img id="local-img" src="assets/pixel.png">
  <img id="ext-img" src="https://example.com/blocked.png" onerror="window.__extImgBlocked = true">
  <a id="ext-link" href="https://example.com/escape">Escape</a>
  <script src="assets/helper.js"></script>
  <script type="module" src="assets/mod.mjs"></script>
  <script>
    window.__initialSize = window.innerWidth + 'x' + window.innerHeight;
    window.__themeEvents = 0;
    window.addEventListener('shaman-theme-change', () => { window.__themeEvents += 1; });

    window.__extFetchBlocked = false;
    fetch('https://example.com/exfil').then(
      () => { window.__extFetchBlocked = false; },
      () => { window.__extFetchBlocked = true; }
    );

    window.__brokerFetchBlocked = false;
    fetch('http://127.0.0.1:41234/v1/health').then(
      () => { window.__brokerFetchBlocked = false; },
      () => { window.__brokerFetchBlocked = true; }
    );

    window.__fileFetchBlocked = false;
    fetch('file:///C:/Windows/win.ini').then(
      () => { window.__fileFetchBlocked = false; },
      () => { window.__fileFetchBlocked = true; }
    );

    window.__storageBlocked = false;
    try {
      window.localStorage.setItem('k', 'v');
    } catch (_) {
      window.__storageBlocked = true;
    }
    window.__cookieBlocked = false;
    try {
      document.cookie = 'shaman_probe=1';
      window.__cookieBlocked = (document.cookie === '');
    } catch (_) {
      window.__cookieBlocked = true;
    }

    window.__popupBlocked = (window.open('https://example.com/popup') === null);

    // State exercised across expand/collapse resize, offscreen suspend/resume,
    // restart, eviction, and second-window isolation (#1231).
    window.__filter = 'all';
    window.__camera = { zoom: 1, panX: 0 };
    window.__wheelCount = 0;
    window.addEventListener('wheel', () => { window.__wheelCount += 1; });
  </script>
</body>
</html>"#;

    let bundle = VisualDocumentBundle {
        html: Arc::from(html.to_vec()),
        assets: Arc::from(vec![
            VisualCapturedAsset {
                key: "assets/pixel.png".to_owned(),
                content_hash: "pixel".to_owned(),
                mime_type: "image/png".to_owned(),
                bytes: Arc::from(captured_png.to_vec()),
            },
            VisualCapturedAsset {
                key: "assets/helper.js".to_owned(),
                content_hash: "helper".to_owned(),
                mime_type: "application/javascript".to_owned(),
                bytes: Arc::from(b"window.__helperLoaded = true;".to_vec()),
            },
            VisualCapturedAsset {
                key: "assets/mod.mjs".to_owned(),
                content_hash: "mod".to_owned(),
                mime_type: "application/javascript".to_owned(),
                bytes: Arc::from(b"window.__moduleLoaded = true;".to_vec()),
            },
            VisualCapturedAsset {
                key: "assets/style.css".to_owned(),
                content_hash: "style".to_owned(),
                mime_type: "text/css".to_owned(),
                bytes: Arc::from(b"body { background: var(--shaman-bg); }".to_vec()),
            },
        ]),
    };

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

    let visual_id = VisualId::parse("vis_0123456789abcdef0123456789abcdef")
        .ok_or_else(|| "parse visual id".to_owned())?;
    let request = VisualMountRequest {
        key: VisualKey {
            session: SessionReference::new(Outlook::Local, SessionId::new()),
            visual_id,
        },
        title: "Native Windows chart".to_owned(),
        bundle: bundle.clone(),
        theme: light_theme.clone(),
        initial_size: [640.0, 360.0],
    };
    let request_key = request.key.clone();

    let mut hosted = host.mount_inner(&slot, request, Arc::new(|| {}))?;
    wait_for_ready(&mut hosted, Duration::from_secs(20))?;
    hosted.set_revealed(true);

    let udf_dir = host
        .shared_env
        .current_udf_dir()
        .ok_or_else(|| "expected ephemeral UDF dir while mounted".to_owned())?;
    if !udf_dir.is_dir() {
        return Err(format!("expected UDF dir to exist: {}", udf_dir.display()));
    }

    let webview = hosted
        .state
        .borrow()
        .webview
        .clone()
        .ok_or_else(|| "expected live ICoreWebView2 after Ready".to_owned())?;
    let controller = hosted
        .state
        .borrow()
        .controller
        .clone()
        .ok_or_else(|| "expected live ICoreWebView2Controller after Ready".to_owned())?;
    let host_hwnd = hosted.state.borrow().host_hwnd;

    // Let async fetch rejections, ES module execution, and image onerror settle.
    pump_win32_messages(Duration::from_millis(350));

    // 1. Measured sizing & captured assets (PNG, classic script, ES module, CSS).
    check_eq(
        "initial measured dimensions",
        &eval_js_string(&webview, "window.__initialSize")?,
        "640x360",
    )?;
    check_eq(
        "captured local image loaded",
        &eval_js_string(
            &webview,
            "String(document.getElementById('local-img').naturalWidth)",
        )?,
        "4",
    )?;
    check_eq(
        "captured classic script loaded",
        &eval_js_string(&webview, "String(window.__helperLoaded === true)")?,
        "true",
    )?;
    check_eq(
        "captured ES module loaded",
        &eval_js_string(&webview, "String(window.__moduleLoaded === true)")?,
        "true",
    )?;

    // 2. Interactive DOM click.
    check_eq(
        "interactive DOM click",
        &eval_js_string(
            &webview,
            "document.getElementById('inc').click(); document.getElementById('inc').textContent",
        )?,
        "1",
    )?;

    // 3. Strict isolation: external fetch, loopback Broker fetch, file:// fetch, external img,
    //    popups, storage, frozen window.shaman, and absent WebView2 host bridges.
    check_eq(
        "external fetch blocked",
        &eval_js_string(&webview, "String(window.__extFetchBlocked === true)")?,
        "true",
    )?;
    check_eq(
        "loopback Broker fetch blocked",
        &eval_js_string(&webview, "String(window.__brokerFetchBlocked === true)")?,
        "true",
    )?;
    check_eq(
        "file:// fetch blocked",
        &eval_js_string(&webview, "String(window.__fileFetchBlocked === true)")?,
        "true",
    )?;
    check_eq(
        "external image blocked",
        &eval_js_string(&webview, "String(window.__extImgBlocked === true)")?,
        "true",
    )?;
    check_eq(
        "popup window.open blocked",
        &eval_js_string(&webview, "String(window.__popupBlocked === true)")?,
        "true",
    )?;
    check_eq(
        "opaque-origin localStorage blocked",
        &eval_js_string(&webview, "String(window.__storageBlocked === true)")?,
        "true",
    )?;
    check_eq(
        "opaque-origin document.cookie blocked",
        &eval_js_string(&webview, "String(window.__cookieBlocked === true)")?,
        "true",
    )?;
    // Verify the WebView2 runtime genuinely created an InPrivate profile.
    if let Ok(webview13) = webview.cast::<ICoreWebView2_13>()
        && let Ok(profile) = unsafe { webview13.Profile() }
    {
        let mut in_private = BOOL(0);
        unsafe {
            profile
                .IsInPrivateModeEnabled(&mut in_private)
                .map_err(|e| format!("IsInPrivateModeEnabled check failed: {e}"))?;
        }
        if !in_private.as_bool() {
            return Err("expected WebView2 profile IsInPrivateModeEnabled == true".to_owned());
        }
    }
    // Confirm WebView2 exposes zero host objects and COM settings explicitly keep web messages,
    // host objects, DevTools, default context menus, script dialogs, and browser accelerator keys
    // disabled.
    check_eq(
        "zero WebView2 host objects exposed",
        &eval_js_string(
            &webview,
            "(() => { const ho = window.chrome && window.chrome.webview && window.chrome.webview.hostObjects; return ho ? Object.keys(ho).join(',') : ''; })()",
        )?,
        "",
    )?;
    unsafe {
        let settings = webview
            .Settings()
            .map_err(|e| format!("Settings() check failed: {e}"))?;
        let mut flag = BOOL(1);
        settings
            .IsWebMessageEnabled(&mut flag)
            .map_err(|e| format!("IsWebMessageEnabled check failed: {e}"))?;
        if flag.as_bool() {
            return Err("expected IsWebMessageEnabled == false".to_owned());
        }
        flag = BOOL(1);
        settings
            .AreHostObjectsAllowed(&mut flag)
            .map_err(|e| format!("AreHostObjectsAllowed check failed: {e}"))?;
        if flag.as_bool() {
            return Err("expected AreHostObjectsAllowed == false".to_owned());
        }
        flag = BOOL(1);
        settings
            .AreDevToolsEnabled(&mut flag)
            .map_err(|e| format!("AreDevToolsEnabled check failed: {e}"))?;
        if flag.as_bool() {
            return Err("expected AreDevToolsEnabled == false".to_owned());
        }
        flag = BOOL(1);
        settings
            .AreDefaultContextMenusEnabled(&mut flag)
            .map_err(|e| format!("AreDefaultContextMenusEnabled check failed: {e}"))?;
        if flag.as_bool() {
            return Err("expected AreDefaultContextMenusEnabled == false".to_owned());
        }
        flag = BOOL(1);
        settings
            .AreDefaultScriptDialogsEnabled(&mut flag)
            .map_err(|e| format!("AreDefaultScriptDialogsEnabled check failed: {e}"))?;
        if flag.as_bool() {
            return Err("expected AreDefaultScriptDialogsEnabled == false".to_owned());
        }
        let settings3: ICoreWebView2Settings3 = settings
            .cast()
            .map_err(|e| format!("Settings3 check failed: {e}"))?;
        flag = BOOL(1);
        settings3
            .AreBrowserAcceleratorKeysEnabled(&mut flag)
            .map_err(|e| format!("AreBrowserAcceleratorKeysEnabled check failed: {e}"))?;
        if flag.as_bool() {
            return Err("expected AreBrowserAcceleratorKeysEnabled == false".to_owned());
        }
    }
    check_eq(
        "window.shaman frozen and unprivileged",
        &eval_js_string(
            &webview,
            "String(Object.isFrozen(window.shaman) && window.shaman.isPreview === false)",
        )?,
        "true",
    )?;

    // 4. Initial theme CSS custom properties & `prefers-color-scheme` (no forced inline color-scheme).
    check_eq(
        "initial appearance",
        &eval_js_string(&webview, "window.shaman.appearance")?,
        "light",
    )?;
    check_eq(
        "initial prefers-color-scheme matches light",
        &eval_js_string(
            &webview,
            "String(window.matchMedia('(prefers-color-scheme: dark)').matches)",
        )?,
        "false",
    )?;
    check_eq(
        "does not inject inline color-scheme",
        &eval_js_string(&webview, "document.documentElement.style.colorScheme")?,
        "",
    )?;
    let light_bg = eval_js_string(
        &webview,
        "getComputedStyle(document.documentElement).getPropertyValue('--shaman-bg').trim()",
    )?;
    let expected_light_bg = light_theme
        .get("--shaman-bg")
        .ok_or_else(|| "missing --shaman-bg in light theme".to_owned())?;
    check_eq("light --shaman-bg", &light_bg, expected_light_bg)?;

    // 5. Live theme CSS update preserves DOM state (`#inc == 1`) and dispatches `shaman-theme-change`.
    hosted.apply_theme(&dark_theme);
    pump_win32_messages(Duration::from_millis(150));
    let dark_bg = eval_js_string(
        &webview,
        "getComputedStyle(document.documentElement).getPropertyValue('--shaman-bg').trim()",
    )?;
    let expected_dark_bg = dark_theme
        .get("--shaman-bg")
        .ok_or_else(|| "missing --shaman-bg in dark theme".to_owned())?;
    check_eq("dark --shaman-bg", &dark_bg, expected_dark_bg)?;
    if light_bg == dark_bg {
        return Err(format!(
            "expected dark --shaman-bg to differ from light ({light_bg})"
        ));
    }
    check_eq(
        "DOM state preserved across live theme update",
        &eval_js_string(&webview, "document.getElementById('inc').textContent")?,
        "1",
    )?;
    check_eq(
        "updated appearance",
        &eval_js_string(&webview, "window.shaman.appearance")?,
        "dark",
    )?;
    check_eq(
        "updated prefers-color-scheme matches dark",
        &eval_js_string(
            &webview,
            "String(window.matchMedia('(prefers-color-scheme: dark)').matches)",
        )?,
        "true",
    )?;
    check_eq(
        "shaman-theme-change event fired",
        &eval_js_string(&webview, "String(window.__themeEvents)")?,
        "1",
    )?;
    check_eq(
        "live update does not inject inline color-scheme",
        &eval_js_string(&webview, "document.documentElement.style.colorScheme")?,
        "",
    )?;

    // 6. Resize & DPI scaling: resizing `container_hwnd` propagates via Rune's `WM_SIZE` ->
    //    `host_wndproc` -> `controller.SetBounds`, updating WebView2's CSS viewport.
    unsafe {
        let _ = SetWindowPos(
            clip_hwnd,
            None,
            0,
            0,
            phys(500.0),
            phys(300.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = SetWindowPos(
            container_hwnd,
            None,
            0,
            0,
            phys(500.0),
            phys(300.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    pump_win32_messages(Duration::from_millis(200));
    check_eq(
        "resized viewport dimensions",
        &eval_js_string(&webview, "window.innerWidth + 'x' + window.innerHeight")?,
        "500x300",
    )?;

    // Explicit rasterization scaling check via `ICoreWebView2Controller3`.
    if let Ok(controller3) = controller.cast::<ICoreWebView2Controller3>() {
        unsafe {
            let _ = controller3.SetShouldDetectMonitorScaleChanges(false);
            controller3
                .SetRasterizationScale(2.0)
                .map_err(|e| format!("SetRasterizationScale(2.0) failed: {e}"))?;
        }
        pump_win32_messages(Duration::from_millis(150));
        check_eq(
            "rasterization scale reflected in devicePixelRatio",
            &eval_js_string(&webview, "String(window.devicePixelRatio)")?,
            "2",
        )?;
        unsafe {
            let _ = controller3.SetRasterizationScale(scale);
            let _ = controller3.SetShouldDetectMonitorScaleChanges(true);
        }
        pump_win32_messages(Duration::from_millis(150));
    }

    // 7. Clipping: shrinking outer `clip_hwnd` (like scrolling partially past a viewport edge)
    //    clips visually WITHOUT resizing `container_hwnd` or WebView2's layout viewport.
    unsafe {
        let _ = SetWindowPos(
            clip_hwnd,
            None,
            0,
            0,
            phys(500.0),
            phys(160.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    pump_win32_messages(Duration::from_millis(150));
    check_eq(
        "clipping preserves unclipped inner WebView2 viewport",
        &eval_js_string(&webview, "window.innerWidth + 'x' + window.innerHeight")?,
        "500x300",
    )?;
    // Restore clip bounds.
    unsafe {
        let _ = SetWindowPos(
            clip_hwnd,
            None,
            0,
            0,
            phys(500.0),
            phys(300.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    pump_win32_messages(Duration::from_millis(100));

    // 7b. Ancestor / top-level window movement: dragging `top_hwnd` and scrolling `clip_hwnd`
    //     shift `host_hwnd`'s screen origin without sending `WM_MOVE` to `host_hwnd` itself;
    //     `poll_events()` detects the screen-origin delta via `ClientToScreen` and calls
    //     `NotifyParentWindowPositionChanged`, and stays quiet on subsequent stationary polls.
    let _ = hosted.poll_events();
    let (before_notifs, before_origin) = {
        let st = hosted.state.borrow();
        (st.position_notifications, st.last_screen_origin)
    };
    let before_origin =
        before_origin.ok_or_else(|| "expected recorded screen origin before move".to_owned())?;
    unsafe {
        let _ = SetWindowPos(
            top_hwnd,
            None,
            -1940,
            -1960,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = SetWindowPos(
            clip_hwnd,
            None,
            20,
            35,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    pump_win32_messages(Duration::from_millis(50));
    let _ = hosted.poll_events();
    let (after_notifs, after_origin) = {
        let st = hosted.state.borrow();
        (st.position_notifications, st.last_screen_origin)
    };
    let after_origin =
        after_origin.ok_or_else(|| "expected recorded screen origin after move".to_owned())?;
    if after_notifs <= before_notifs {
        return Err(format!(
            "expected NotifyParentWindowPositionChanged on ancestor/top-level move (before={before_notifs}, after={after_notifs})"
        ));
    }
    if after_origin != (before_origin.0 + 80, before_origin.1 + 75) {
        return Err(format!(
            "expected screen origin shift by (+80, +75), before={before_origin:?}, after={after_origin:?}"
        ));
    }
    // Stationary poll must not spam redundant notifications.
    let _ = hosted.poll_events();
    let stationary_notifs = hosted.state.borrow().position_notifications;
    if stationary_notifs != after_notifs {
        return Err(format!(
            "expected no position notification when stationary (after={after_notifs}, stationary={stationary_notifs})"
        ));
    }

    // 8. Overlays: hiding under a modal (`set_revealed(false)` + hiding `clip_hwnd`) hides the
    //    controller cleanly while preserving live DOM state (`#inc == 1`) when revealed again.
    hosted.set_revealed(false);
    unsafe {
        let _ = ShowWindow(clip_hwnd, SW_HIDE);
    }
    pump_win32_messages(Duration::from_millis(100));
    let mut visible_hidden = BOOL(1);
    unsafe {
        controller
            .IsVisible(&mut visible_hidden)
            .map_err(|e| format!("IsVisible failed while hidden: {e}"))?;
    }
    if visible_hidden.as_bool() {
        return Err("expected WebView2 controller IsVisible == false while occluded".to_owned());
    }
    unsafe {
        let _ = ShowWindow(clip_hwnd, SW_SHOWNOACTIVATE);
    }
    hosted.set_revealed(true);
    pump_win32_messages(Duration::from_millis(100));
    let mut visible_shown = BOOL(0);
    unsafe {
        controller
            .IsVisible(&mut visible_shown)
            .map_err(|e| format!("IsVisible failed after reveal: {e}"))?;
    }
    if !visible_shown.as_bool() {
        return Err("expected WebView2 controller IsVisible == true after reveal".to_owned());
    }
    check_eq(
        "DOM state preserved across overlay occlusion",
        &eval_js_string(&webview, "document.getElementById('inc').textContent")?,
        "1",
    )?;

    // 9. Focus & accessible input: `SetFocus(host_hwnd)` forwards into WebView2 (`MoveFocus`),
    //    leaving Win32 focus inside `host_hwnd`'s subtree when the window is active and allowing
    //    DOM focus inside WebView2.
    unsafe {
        let _ = SetActiveWindow(top_hwnd);
        let _ = SetFocus(Some(host_hwnd));
    }
    pump_win32_messages(Duration::from_millis(150));
    let active_hwnd = unsafe { GetActiveWindow() };
    if active_hwnd == top_hwnd {
        let focused_hwnd = unsafe { GetFocus() };
        let focus_in_host = !focused_hwnd.0.is_null()
            && (focused_hwnd == host_hwnd
                || unsafe {
                    windows::Win32::UI::WindowsAndMessaging::IsChild(host_hwnd, focused_hwnd)
                        .as_bool()
                });
        if !focus_in_host {
            return Err(format!(
                "expected Win32 focus inside host_hwnd subtree after SetFocus, got {focused_hwnd:?}"
            ));
        }
    } else {
        // On non-interactive CI desktops where Windows withholds foreground activation, still
        // exercise `MoveFocus` directly on the controller so the COM focus path is verified.
        unsafe {
            controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
                .map_err(|e| format!("MoveFocus(PROGRAMMATIC) failed: {e}"))?;
        }
    }
    check_eq(
        "DOM focus inside WebView2 works",
        &eval_js_string(
            &webview,
            "document.getElementById('focus-btn').focus(); String(window.__btnFocused === true && document.activeElement.id === 'focus-btn')",
        )?,
        "true",
    )?;

    // 10. External navigation click is cancelled and leaves `location.href` on `VISUAL_HTTPS_DOCUMENT_URL`.
    let _ = eval_js_string(
        &webview,
        "document.getElementById('ext-link').click(); 'clicked'",
    )?;
    pump_win32_messages(Duration::from_millis(250));
    check_eq(
        "external navigation blocked",
        &eval_js_string(&webview, "location.href")?,
        VISUAL_HTTPS_DOCUMENT_URL,
    )?;
    // Verify cancelling the external link did NOT emit a spurious failure event.
    for ev in hosted.poll_events() {
        if let VisualInstanceEvent::Failed(err) = ev {
            return Err(format!(
                "blocked external navigation must not emit Failed event, got: {err}"
            ));
        }
    }

    // 10b. Native Win32 + JS wheel routing (#1231):
    //      - While unfocused (`input_capture=false`), dispatching two `WM_MOUSEWHEEL` notches at
    //        the exact same screen point to WebView2's child HWND emits two
    //        `VisualInstanceEvent::WheelDelta` events on the sink (so Rune scrolls the Transcript
    //        directly on every notch without winit pointer-dedup issues), AND blocks page wheel
    //        handlers (`__wheelCount == 0`).
    //      - Once deliberately focused (`input_capture=true`), `WM_MOUSEWHEEL` on WebView2's
    //        child HWND emits zero `WheelDelta` events on the sink, and JS wheel events reach
    //        the visual.
    let webview_child = unsafe { GetWindow(host_hwnd, GW_CHILD) }
        .map_err(|e| format!("expected WebView2 child HWND under host_hwnd: {e}"))?;
    if webview_child.0.is_null() {
        return Err("WebView2 child HWND was null".to_owned());
    }
    let mut wheel_screen_pt = POINT { x: 80, y: 60 };
    if !unsafe { ClientToScreen(host_hwnd, &mut wheel_screen_pt).as_bool() } {
        return Err("ClientToScreen(host_hwnd) failed for wheel point".to_owned());
    }
    let wheel_wparam = WPARAM(((-120i16) as u16 as usize) << 16);
    let wheel_lparam = LPARAM(
        (((wheel_screen_pt.y as i16 as u16) as isize) << 16)
            | ((wheel_screen_pt.x as i16 as u16) as isize),
    );
    let drain_wheel_deltas = |hosted: &mut WindowsHostedVisual| -> Vec<(f32, f32)> {
        hosted
            .poll_events()
            .into_iter()
            .filter_map(|ev| match ev {
                VisualInstanceEvent::WheelDelta { dx, dy } => Some((dx, dy)),
                _ => None,
            })
            .collect()
    };

    let _ = hosted.poll_events();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            webview_child,
            WM_MOUSEWHEEL,
            Some(wheel_wparam),
            Some(wheel_lparam),
        );
        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            webview_child,
            WM_MOUSEWHEEL,
            Some(wheel_wparam),
            Some(wheel_lparam),
        );
    }
    pump_win32_messages(Duration::from_millis(80));
    let deltas_unfocused = drain_wheel_deltas(&mut hosted);
    if deltas_unfocused != vec![(0.0, -100.0), (0.0, -100.0)] {
        return Err(format!(
            "expected two WheelDelta(0.0, -100.0) events at same point while unfocused, got {deltas_unfocused:?}"
        ));
    }
    check_eq(
        "wheel blocked in JS while unfocused (input_capture=false)",
        &eval_js_string(
            &webview,
            "window.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, cancelable: true })); String(window.__wheelCount)",
        )?,
        "0",
    )?;
    hosted.set_input_capture(true);
    pump_win32_messages(Duration::from_millis(120));
    let _ = hosted.poll_events();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            webview_child,
            WM_MOUSEWHEEL,
            Some(wheel_wparam),
            Some(wheel_lparam),
        );
        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            webview_child,
            WM_MOUSEWHEEL,
            Some(wheel_wparam),
            Some(wheel_lparam),
        );
    }
    pump_win32_messages(Duration::from_millis(80));
    let deltas_focused = drain_wheel_deltas(&mut hosted);
    if !deltas_focused.is_empty() {
        return Err(format!(
            "expected zero WheelDelta events on sink while focused, got {deltas_focused:?}"
        ));
    }
    check_eq(
        "wheel delivered in JS once focused (input_capture=true)",
        &eval_js_string(
            &webview,
            "window.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, cancelable: true })); String(window.__wheelCount)",
        )?,
        "1",
    )?;
    hosted.set_input_capture(false);
    pump_win32_messages(Duration::from_millis(120));
    let _ = hosted.poll_events();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            webview_child,
            WM_MOUSEWHEEL,
            Some(wheel_wparam),
            Some(wheel_lparam),
        );
        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            webview_child,
            WM_MOUSEWHEEL,
            Some(wheel_wparam),
            Some(wheel_lparam),
        );
    }
    pump_win32_messages(Duration::from_millis(80));
    let deltas_released = drain_wheel_deltas(&mut hosted);
    if deltas_released != vec![(0.0, -100.0), (0.0, -100.0)] {
        return Err(format!(
            "expected two WheelDelta(0.0, -100.0) events after focus release, got {deltas_released:?}"
        ));
    }
    check_eq(
        "wheel blocked again in JS after focus release",
        &eval_js_string(
            &webview,
            "window.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, cancelable: true })); String(window.__wheelCount)",
        )?,
        "1",
    )?;

    // 10c. Expansion & collapse resize the SAME live WebView2 preserving JS interaction state
    //      (counter, filter, camera zoom & pan) without reloading (#1231).
    check_eq(
        "mutate interactive JS state before expand",
        &eval_js_string(
            &webview,
            "document.getElementById('inc').click(); window.__filter = 'p95'; window.__camera = { zoom: 1.75, panX: 42 }; document.getElementById('inc').textContent + '|' + window.__filter + '|' + window.__camera.zoom + '|' + window.__camera.panX",
        )?,
        "2|p95|1.75|42",
    )?;
    hosted.set_input_capture(true);
    unsafe {
        let _ = SetWindowPos(
            clip_hwnd,
            None,
            0,
            0,
            phys(860.0),
            phys(560.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = SetWindowPos(
            container_hwnd,
            None,
            0,
            0,
            phys(860.0),
            phys(560.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    pump_win32_messages(Duration::from_millis(200));
    check_eq(
        "expanded viewport dimensions",
        &eval_js_string(&webview, "window.innerWidth + 'x' + window.innerHeight")?,
        "860x560",
    )?;
    check_eq(
        "JS state preserved through expansion",
        &eval_js_string(
            &webview,
            "document.getElementById('inc').textContent + '|' + window.__filter + '|' + window.__camera.zoom + '|' + window.__camera.panX",
        )?,
        "2|p95|1.75|42",
    )?;
    // Collapse back to inline size.
    hosted.set_input_capture(false);
    unsafe {
        let _ = SetWindowPos(
            clip_hwnd,
            None,
            0,
            0,
            phys(500.0),
            phys(300.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = SetWindowPos(
            container_hwnd,
            None,
            0,
            0,
            phys(500.0),
            phys(300.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    pump_win32_messages(Duration::from_millis(200));
    check_eq(
        "collapsed viewport dimensions",
        &eval_js_string(&webview, "window.innerWidth + 'x' + window.innerHeight")?,
        "500x300",
    )?;
    check_eq(
        "JS state preserved through collapse",
        &eval_js_string(
            &webview,
            "document.getElementById('inc').textContent + '|' + window.__filter + '|' + window.__camera.zoom + '|' + window.__camera.panX",
        )?,
        "2|p95|1.75|42",
    )?;

    // 10d. Offscreen suspend (`ICoreWebView2_3::TrySuspend`) and resume (`Resume`) preserve
    //      live JS state intact (#1231).
    hosted.set_revealed(false);
    hosted.set_suspended(true);
    unsafe {
        let _ = ShowWindow(clip_hwnd, SW_HIDE);
    }
    let suspend_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < suspend_deadline {
        pump_win32_messages(Duration::from_millis(40));
        if let Ok(webview3) = webview.cast::<ICoreWebView2_3>() {
            let mut is_suspended = BOOL(0);
            if unsafe { webview3.IsSuspended(&mut is_suspended) }.is_ok() && is_suspended.as_bool()
            {
                break;
            }
        } else {
            break;
        }
    }
    hosted.set_suspended(false);
    unsafe {
        let _ = ShowWindow(clip_hwnd, SW_SHOWNOACTIVATE);
    }
    hosted.set_revealed(true);
    pump_win32_messages(Duration::from_millis(200));
    check_eq(
        "JS state preserved across offscreen suspend and resume",
        &eval_js_string(
            &webview,
            "document.getElementById('inc').textContent + '|' + window.__filter + '|' + window.__camera.zoom + '|' + window.__camera.panX",
        )?,
        "2|p95|1.75|42",
    )?;

    // 10e. Second independent window mounting the exact same visual starts at the published
    //      initial state without sharing JS state with Window 1 (#1231).
    let mut host2 = WindowsVisualHost::new();
    let slot2 = NativeView::new();
    let container2_hwnd = match slot2
        .window_handle()
        .map_err(|err| format!("expected Win32 container handle for window 2: {err:?}"))?
        .as_raw()
    {
        RawWindowHandle::Win32(win32) => HWND(win32.hwnd.get() as *mut _),
        other => return Err(format!("expected Win32 handle for window 2, got {other:?}")),
    };
    let clip2_hwnd = unsafe { GetParent(container2_hwnd) }
        .map_err(|e| format!("GetParent(container2_hwnd) failed: {e}"))?;
    unsafe {
        let _ = SetParent(clip2_hwnd, Some(top_hwnd));
        let _ = SetWindowPos(
            clip2_hwnd,
            None,
            0,
            0,
            phys(480.0),
            phys(280.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = SetWindowPos(
            container2_hwnd,
            None,
            0,
            0,
            phys(480.0),
            phys(280.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = ShowWindow(clip2_hwnd, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(container2_hwnd, SW_SHOWNOACTIVATE);
    }
    let request2 = VisualMountRequest {
        key: request_key.clone(),
        title: "Native Windows chart (window 2)".to_owned(),
        bundle: bundle.clone(),
        theme: light_theme.clone(),
        initial_size: [480.0, 280.0],
    };
    let mut hosted2 = host2.mount_inner(&slot2, request2, Arc::new(|| {}))?;
    wait_for_ready(&mut hosted2, Duration::from_secs(20))?;
    hosted2.set_revealed(true);
    let udf_dir2 = host2
        .shared_env
        .current_udf_dir()
        .ok_or_else(|| "expected ephemeral UDF dir for window 2".to_owned())?;
    let webview2 = hosted2
        .state
        .borrow()
        .webview
        .clone()
        .ok_or_else(|| "expected live ICoreWebView2 for window 2".to_owned())?;
    check_eq(
        "second window starts from published initial state",
        &eval_js_string(
            &webview2,
            "document.getElementById('inc').textContent + '|' + window.__filter + '|' + window.__camera.zoom",
        )?,
        "0|all|1",
    )?;
    check_eq(
        "window 1 keeps its mutated state independently of window 2",
        &eval_js_string(
            &webview,
            "document.getElementById('inc').textContent + '|' + window.__filter + '|' + window.__camera.zoom",
        )?,
        "2|p95|1.75",
    )?;
    drop(webview2);
    drop(hosted2);
    drop(host2);
    let cleanup2_deadline = Instant::now() + Duration::from_secs(5);
    while udf_dir2.exists() && Instant::now() < cleanup2_deadline {
        pump_win32_messages(Duration::from_millis(50));
        let _ = std::fs::remove_dir_all(&udf_dir2);
    }
    if udf_dir2.exists() {
        return Err(format!(
            "second window ephemeral UDF directory was not cleaned up: {}",
            udf_dir2.display()
        ));
    }

    // 11. Restart reloads the document from its initial authored state while keeping dark theme.
    hosted.restart(&dark_theme);
    wait_for_ready(&mut hosted, Duration::from_secs(15))?;
    hosted.set_revealed(true);
    pump_win32_messages(Duration::from_millis(150));
    check_eq(
        "restart resets DOM and JS state",
        &eval_js_string(
            &webview,
            "document.getElementById('inc').textContent + '|' + window.__filter + '|' + window.__camera.zoom",
        )?,
        "0|all|1",
    )?;
    check_eq(
        "restart preserves dark appearance",
        &eval_js_string(&webview, "window.shaman.appearance")?,
        "dark",
    )?;
    check_eq(
        "restart preserves dark prefers-color-scheme",
        &eval_js_string(
            &webview,
            "String(window.matchMedia('(prefers-color-scheme: dark)').matches)",
        )?,
        "true",
    )?;

    // 11b. Eviction (drop) followed by remounting the same visual restores published initial state (#1231).
    let _ = eval_js_string(
        &webview,
        "document.getElementById('inc').click(); window.__filter = 'pre-evict'; 'mutated'",
    )?;
    drop(webview);
    drop(controller);
    drop(hosted);
    pump_win32_messages(Duration::from_millis(100));

    let slot3 = NativeView::new();
    let container3_hwnd = match slot3
        .window_handle()
        .map_err(|err| format!("expected Win32 container handle after eviction: {err:?}"))?
        .as_raw()
    {
        RawWindowHandle::Win32(win32) => HWND(win32.hwnd.get() as *mut _),
        other => {
            return Err(format!(
                "expected Win32 handle after eviction, got {other:?}"
            ));
        }
    };
    let clip3_hwnd = unsafe { GetParent(container3_hwnd) }
        .map_err(|e| format!("GetParent(container3_hwnd) failed: {e}"))?;
    unsafe {
        let _ = SetParent(clip3_hwnd, Some(top_hwnd));
        let _ = SetWindowPos(
            clip3_hwnd,
            None,
            0,
            0,
            phys(500.0),
            phys(300.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = SetWindowPos(
            container3_hwnd,
            None,
            0,
            0,
            phys(500.0),
            phys(300.0),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        let _ = ShowWindow(clip3_hwnd, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(container3_hwnd, SW_SHOWNOACTIVATE);
    }
    let request3 = VisualMountRequest {
        key: request_key,
        title: "Native Windows chart (reloaded after eviction)".to_owned(),
        bundle,
        theme: dark_theme,
        initial_size: [500.0, 300.0],
    };
    let mut hosted3 = host.mount_inner(&slot3, request3, Arc::new(|| {}))?;
    wait_for_ready(&mut hosted3, Duration::from_secs(20))?;
    hosted3.set_revealed(true);
    let webview3 = hosted3
        .state
        .borrow()
        .webview
        .clone()
        .ok_or_else(|| "expected live ICoreWebView2 after eviction reload".to_owned())?;
    check_eq(
        "eviction and reload restore published initial state",
        &eval_js_string(
            &webview3,
            "document.getElementById('inc').textContent + '|' + window.__filter + '|' + window.__camera.zoom",
        )?,
        "0|all|1",
    )?;

    // 12. Teardown & ephemeral UDF cleanup.
    drop(webview3);
    drop(hosted3);
    drop(host);

    let cleanup_deadline = Instant::now() + Duration::from_secs(5);
    while udf_dir.exists() && Instant::now() < cleanup_deadline {
        pump_win32_messages(Duration::from_millis(50));
        let _ = std::fs::remove_dir_all(&udf_dir);
    }
    if udf_dir.exists() {
        return Err(format!(
            "ephemeral WebView2 UDF directory was not cleaned up: {}",
            udf_dir.display()
        ));
    }

    Ok(())
}

#[cfg(debug_assertions)]
fn capture_live_png_sync(
    hosted: &mut WindowsHostedVisual,
    request_id: u64,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    hosted.capture_png(request_id)?;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for ev in hosted.poll_events() {
            match ev {
                VisualInstanceEvent::Captured {
                    request_id: got_id,
                    result,
                } if got_id == request_id => return result,
                VisualInstanceEvent::Failed(err) => {
                    return Err(format!("Windows WebView2 failed during capture: {err}"));
                }
                _ => {}
            }
        }
        pump_win32_messages(Duration::from_millis(20));
    }
    Err("Windows WebView2 live capture timed out".to_owned())
}

/// UI-thread native Windows WebView2 live PNG capture verification (`#1239`).
///
/// Renders a four-quadrant interactive visual containing a live filter control,
/// an `<svg>`, a 2D `<canvas>`, and a WebGL `<canvas>` (with 2D fallback if GPU
/// WebGL is unavailable on a headless runner) inside a distinctive magenta
/// parent Win32 window representing surrounding Shaman chrome. Captures the
/// initial viewport, mutates all four regions without replaying JavaScript,
/// captures the mutated viewport, confirms hidden views refuse capture cleanly,
/// and verifies a second independent window captures the unmutated initial
/// state.
#[cfg(debug_assertions)]
pub(crate) fn verify_webview2_live_capture_on_ui_thread()
-> Result<crate::LiveCaptureVerification, String> {
    use shaman_client_model::visuals::VisualDocumentBundle;
    use shaman_protocol::{Outlook, SessionId, SessionReference, VisualId};
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetParent, SW_SHOW, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetParent,
        SetWindowPos, WS_OVERLAPPEDWINDOW,
    };

    use crate::theme::{self, Form, Theme};
    use crate::visuals::VisualKey;

    ensure_sta_com()?;
    // SAFETY: best-effort Per-Monitor V2 DPI awareness matching `shaman-desktop`'s manifest.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let mut host = WindowsVisualHost::new();
    if host.availability() != VisualHostAvailability::Available {
        return Err(format!(
            "WindowsVisualHost was not available: {:?}",
            host.availability()
        ));
    }
    if !host.supports_live_capture() {
        return Err("expected WindowsVisualHost::supports_live_capture() == true".to_owned());
    }

    // SAFETY: `GetModuleHandleW(None)` returns this executable's module handle.
    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    const CAPTURE_WIN_CLASS: &[u16] = &[
        b'S' as u16,
        b'h' as u16,
        b'a' as u16,
        b'm' as u16,
        b'a' as u16,
        b'n' as u16,
        b'W' as u16,
        b'v' as u16,
        b'2' as u16,
        b'C' as u16,
        b'a' as u16,
        b'p' as u16,
        0,
    ];
    unsafe extern "system" fn capture_win_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: plain default window procedure for our verification top-level window.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    // Paint the parent window vivid magenta (`RGB(255, 0, 255)`) so the test can prove
    // `CapturePreview` captures ONLY the WebView2 viewport and excludes Shaman chrome.
    let magenta_brush = unsafe { CreateSolidBrush(COLORREF(0x00FF_00FF)) };
    struct OwnedBrush(windows::Win32::Graphics::Gdi::HBRUSH);
    impl Drop for OwnedBrush {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                unsafe {
                    let _ = DeleteObject(self.0.into());
                }
            }
        }
    }
    let _brush_guard = OwnedBrush(magenta_brush);

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(capture_win_wndproc),
        hInstance: HINSTANCE(hinstance.0),
        hbrBackground: magenta_brush,
        lpszClassName: PCWSTR::from_raw(CAPTURE_WIN_CLASS.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    struct OwnedWindow(HWND);
    impl Drop for OwnedWindow {
        fn drop(&mut self) {
            if !self.0.0.is_null() && unsafe { IsWindow(Some(self.0)).as_bool() } {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    let top_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR::from_raw(CAPTURE_WIN_CLASS.as_ptr()),
            w!("Shaman WebView2 Capture Verification"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            -2000,
            -2000,
            800,
            600,
            None,
            None,
            Some(HINSTANCE(hinstance.0)),
            None,
        )
    }
    .map_err(|e| format!("Could not create capture Win32 window: {e}"))?;
    let _top_guard = OwnedWindow(top_hwnd);
    unsafe {
        let _ = ShowWindow(top_hwnd, SW_SHOW);
    }

    let dpi = unsafe { GetDpiForWindow(top_hwnd) };
    let scale = if dpi > 0 { f64::from(dpi) / 96.0 } else { 1.0 };
    let phys = |css_px: f64| (css_px * scale).round() as i32;

    let attach_slot = |slot: &NativeView, x: f64, y: f64, w: f64, h: f64| -> Result<(), String> {
        let container_hwnd = match slot
            .window_handle()
            .map_err(|err| format!("expected Win32 container handle: {err:?}"))?
            .as_raw()
        {
            RawWindowHandle::Win32(win32) => HWND(win32.hwnd.get() as *mut c_void),
            other => return Err(format!("expected Win32 handle, got {other:?}")),
        };
        let clip_hwnd = unsafe { GetParent(container_hwnd) }
            .map_err(|e| format!("Could not read Rune clip_hwnd parent: {e}"))?;
        unsafe {
            let _ = SetParent(clip_hwnd, Some(top_hwnd));
            let _ = SetWindowPos(
                clip_hwnd,
                None,
                phys(x),
                phys(y),
                phys(w),
                phys(h),
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
            let _ = ShowWindow(clip_hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                container_hwnd,
                None,
                0,
                0,
                phys(w),
                phys(h),
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
            let _ = ShowWindow(container_hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(())
    };

    let html = br#"<!doctype html>
<html>
<head>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body { width: 100%; height: 100%; overflow: hidden; background: #000; }
  .grid { display: grid; grid-template-columns: 50% 50%; grid-template-rows: 50% 50%; width: 100%; height: 100%; }
  #filter-panel { width: 100%; height: 100%; background: rgb(220, 40, 40); display: flex; align-items: flex-start; justify-content: flex-start; }
  #filter-panel[data-mode="mutated"] { background: rgb(30, 190, 60); }
  #filter-select { width: 12px; height: 12px; opacity: 0.05; }
  svg, canvas { display: block; width: 100%; height: 100%; }
</style>
</head>
<body>
  <div class="grid">
    <div id="filter-panel" data-mode="initial">
      <select id="filter-select" aria-label="Series filter">
        <option value="initial" selected>Initial</option>
        <option value="mutated">Mutated</option>
      </select>
    </div>
    <svg id="chart-svg" viewBox="0 0 100 100" preserveAspectRatio="none">
      <rect id="svg-rect" x="0" y="0" width="100" height="100" fill="rgb(32, 96, 208)" />
    </svg>
    <canvas id="canvas-2d" width="200" height="150"></canvas>
    <canvas id="canvas-gl" width="200" height="150"></canvas>
  </div>
  <script>
    window.__bootCount = (window.__bootCount || 0) + 1;
    const panel = document.getElementById('filter-panel');
    const select = document.getElementById('filter-select');
    const svgRect = document.getElementById('svg-rect');
    const c2d = document.getElementById('canvas-2d');
    const ctx2d = c2d.getContext('2d');
    const cgl = document.getElementById('canvas-gl');
    const gl = cgl.getContext('webgl') || cgl.getContext('experimental-webgl');
    window.__webglActive = Boolean(gl);

    function draw2d(color) {
      ctx2d.fillStyle = color;
      ctx2d.fillRect(0, 0, c2d.width, c2d.height);
    }

    function drawGl(r, g, b) {
      if (gl) {
        gl.viewport(0, 0, cgl.width, cgl.height);
        gl.clearColor(r / 255, g / 255, b / 255, 1.0);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.finish();
      } else {
        const fb = cgl.getContext('2d');
        if (fb) {
          fb.fillStyle = `rgb(${r}, ${g}, ${b})`;
          fb.fillRect(0, 0, cgl.width, cgl.height);
        }
      }
    }

    function renderMode(mode) {
      panel.dataset.mode = mode;
      select.value = mode;
      if (mode === 'mutated') {
        svgRect.setAttribute('fill', 'rgb(230, 200, 32)');
        draw2d('rgb(238, 120, 32)');
        drawGl(145, 45, 200);
      } else {
        svgRect.setAttribute('fill', 'rgb(32, 96, 208)');
        draw2d('rgb(32, 200, 208)');
        drawGl(25, 140, 130);
      }
      window.__paintSeq = (window.__paintSeq || 0) + 1;
    }

    select.addEventListener('change', () => renderMode(select.value));
    window.applyMutation = () => {
      select.value = 'mutated';
      select.dispatchEvent(new Event('change'));
      return select.value + '|' + window.__bootCount;
    };
    renderMode('initial');
  </script>
</body>
</html>"#;

    let bundle = VisualDocumentBundle {
        html: Arc::from(html.to_vec()),
        assets: Arc::from(Vec::new()),
    };
    let light_theme = VisualThemeCss::from_styles(
        &theme::styles(Theme::NEUTRAL, Form::Light),
        Theme::NEUTRAL,
        Form::Light,
    );
    let visual_id = VisualId::parse("vis_fedcba9876543210fedcba9876543210")
        .ok_or_else(|| "parse capture visual id".to_owned())?;
    let request_key = VisualKey {
        session: SessionReference::new(Outlook::Local, SessionId::new()),
        visual_id,
    };

    let slot1 = NativeView::new();
    attach_slot(&slot1, 80.0, 80.0, 400.0, 300.0)?;
    let mut hosted1 = host.mount_inner(
        &slot1,
        VisualMountRequest {
            key: request_key.clone(),
            title: "Capture chart 1".to_owned(),
            bundle: bundle.clone(),
            theme: light_theme.clone(),
            initial_size: [400.0, 300.0],
        },
        Arc::new(|| {}),
    )?;
    wait_for_ready(&mut hosted1, Duration::from_secs(20))?;
    hosted1.set_revealed(true);
    let udf_dir1 = host.shared_env.current_udf_dir();
    let webview1 = hosted1
        .state
        .borrow()
        .webview
        .clone()
        .ok_or_else(|| "expected live ICoreWebView2 for capture window 1".to_owned())?;
    pump_win32_messages(Duration::from_millis(350));

    let webgl_active =
        eval_js_string(&webview1, "String(window.__webglActive === true)")? == "true";
    let initial_png = capture_live_png_sync(&mut hosted1, 1, Duration::from_secs(10))?;

    // Mutate interactive filter, SVG, 2D Canvas, and WebGL Canvas without replaying JS.
    check_eq(
        "apply live mutation without JS replay",
        &eval_js_string(&webview1, "window.applyMutation()")?,
        "mutated|1",
    )?;
    pump_win32_messages(Duration::from_millis(300));

    let mutated_png = capture_live_png_sync(&mut hosted1, 2, Duration::from_secs(10))?;
    check_eq(
        "capture did not replay document JS",
        &eval_js_string(&webview1, "String(window.__bootCount)")?,
        "1",
    )?;
    if initial_png == mutated_png {
        return Err("expected mutated live capture PNG to differ from initial capture".to_owned());
    }

    // Hidden visual refuses capture cleanly without substituting anything.
    hosted1.set_revealed(false);
    if hosted1.capture_png(99).is_ok() {
        return Err("expected hidden WebView2 visual to refuse live capture".to_owned());
    }
    hosted1.set_revealed(true);
    pump_win32_messages(Duration::from_millis(100));

    // Second independent window mounting the SAME visual captures the unmutated initial state.
    let mut host2 = WindowsVisualHost::new();
    let slot2 = NativeView::new();
    attach_slot(&slot2, 120.0, 120.0, 400.0, 300.0)?;
    let mut hosted2 = host2.mount_inner(
        &slot2,
        VisualMountRequest {
            key: request_key,
            title: "Capture chart 2".to_owned(),
            bundle,
            theme: light_theme,
            initial_size: [400.0, 300.0],
        },
        Arc::new(|| {}),
    )?;
    wait_for_ready(&mut hosted2, Duration::from_secs(20))?;
    hosted2.set_revealed(true);
    let udf_dir2 = host2.shared_env.current_udf_dir();
    pump_win32_messages(Duration::from_millis(350));

    let window2_png = capture_live_png_sync(&mut hosted2, 3, Duration::from_secs(10))?;

    drop(hosted2);
    drop(host2);
    drop(webview1);
    drop(hosted1);
    drop(host);
    for udf in [udf_dir1, udf_dir2].into_iter().flatten() {
        let deadline = Instant::now() + Duration::from_secs(5);
        while udf.exists() && Instant::now() < deadline {
            pump_win32_messages(Duration::from_millis(50));
            let _ = std::fs::remove_dir_all(&udf);
        }
    }

    Ok(crate::LiveCaptureVerification {
        initial_png,
        mutated_png,
        window2_png,
        webgl_active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_headers_format_with_crlf_and_strip_header_injection() {
        let headers = vec![
            (
                "Content-Type".to_owned(),
                "text/html; charset=utf-8".to_owned(),
            ),
            (
                "X-Bad\r\nInjected".to_owned(),
                "value\r\nSet-Cookie: evil=1".to_owned(),
            ),
            ("Cache-Control".to_owned(), "no-store".to_owned()),
        ];
        let formatted = format_response_headers(&headers);
        assert_eq!(
            formatted,
            "Content-Type: text/html; charset=utf-8\r\n\
             X-BadInjected: valueSet-Cookie: evil=1\r\n\
             Cache-Control: no-store"
        );
    }

    #[test]
    fn browser_arguments_keep_chromium_sandbox_intact() {
        assert!(is_safe_browser_arguments(ADDITIONAL_BROWSER_ARGUMENTS));
        assert!(ADDITIONAL_BROWSER_ARGUMENTS.contains("--host-resolver-rules="));
        assert!(ADDITIONAL_BROWSER_ARGUMENTS.contains("--disable-background-networking"));
        assert!(!is_safe_browser_arguments("--no-sandbox"));
        assert!(!is_safe_browser_arguments(
            "--disable-sync --disable-web-security"
        ));
        assert!(!is_safe_browser_arguments("--allow-file-access-from-files"));
    }

    #[test]
    fn profile_names_are_unique_and_valid_for_webview2() {
        let a = unique_profile_name();
        let b = unique_profile_name();
        assert_ne!(a, b);
        assert!(a.starts_with("visual-"));
        assert!(a.len() <= 64);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn udf_pid_parser_matches_only_shaman_ephemeral_folders() {
        assert_eq!(
            parse_udf_pid("shaman-visual-wv2-12345-abcdef0123456789"),
            Some(12345)
        );
        assert_eq!(parse_udf_pid("shaman-visual-wv2-notapid-abc"), None);
        assert_eq!(parse_udf_pid("shaman-visual-wv2-12345-"), None);
        assert_eq!(parse_udf_pid("other-dir-12345-abc"), None);
    }

    #[test]
    fn canceled_navigation_classification_ignores_our_cancellations_and_fails_real_errors() {
        let mut canceled = HashSet::from([42u64]);
        assert!(is_canceled_navigation_error(99, 42, &mut canceled));
        assert!(!canceled.contains(&42));
        assert!(is_canceled_navigation_error(
            COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0,
            7,
            &mut canceled
        ));
        assert!(!is_canceled_navigation_error(1, 99, &mut canceled));
    }

    #[test]
    fn unavailable_windows_visual_host_fails_closed() {
        use shaman_client_model::visuals::VisualDocumentBundle;
        use shaman_protocol::{Outlook, SessionId, SessionReference, VisualId};

        use crate::theme::{self, Form, Theme};
        use crate::visuals::VisualKey;

        let mut host = WindowsVisualHost::new_with_availability(
            VisualHostAvailability::Unavailable("WebView2 runtime missing".to_owned()),
        );
        assert_eq!(
            host.availability(),
            VisualHostAvailability::Unavailable("WebView2 runtime missing".to_owned())
        );
        assert!(!host.supports_live_capture());

        let slot = NativeView::new();
        assert!(!host.ready_to_mount(&slot));

        let req = VisualMountRequest {
            key: VisualKey {
                session: SessionReference::new(Outlook::Local, SessionId::new()),
                visual_id: VisualId::parse("vis_0123456789abcdef0123456789abcdef").unwrap(),
            },
            title: "Unavailable chart".to_owned(),
            bundle: VisualDocumentBundle {
                html: Arc::from(b"<!doctype html>".to_vec()),
                assets: Arc::from(Vec::new()),
            },
            theme: VisualThemeCss::from_styles(
                &theme::styles(Theme::NEUTRAL, Form::Light),
                Theme::NEUTRAL,
                Form::Light,
            ),
            initial_size: [480.0, 320.0],
        };
        let err = match host.mount(&slot, req, Arc::new(|| {})) {
            Ok(_) => panic!("expected unavailable host to fail closed"),
            Err(err) => err,
        };
        assert!(err.contains("WebView2 runtime missing"));
    }

    #[test]
    fn preferred_color_scheme_maps_shaman_light_and_dark_forms() {
        assert_eq!(
            preferred_color_scheme(Form::Light),
            COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT
        );
        assert_eq!(
            preferred_color_scheme(Form::Dark),
            COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK
        );
    }

    #[test]
    fn unquote_js_json_result_decodes_webview2_json_strings() {
        assert_eq!(unquote_js_json_result(r#""640x360""#), "640x360");
        assert_eq!(unquote_js_json_result(r#""light""#), "light");
        assert_eq!(unquote_js_json_result(r#""a\nb\"c\\d""#), "a\nb\"c\\d");
        assert_eq!(unquote_js_json_result("null"), "");
        assert_eq!(unquote_js_json_result("true"), "true");
    }

    #[test]
    fn windows_memory_pressure_triggers_only_under_severe_load_or_low_available_ram() {
        assert!(!is_windows_memory_pressure(70, 4 * 1024 * 1024 * 1024));
        assert!(!is_windows_memory_pressure(89, 512 * 1024 * 1024));
        assert!(is_windows_memory_pressure(90, 4 * 1024 * 1024 * 1024));
        assert!(is_windows_memory_pressure(60, 200 * 1024 * 1024));
        assert!(!is_windows_memory_pressure(60, 256 * 1024 * 1024));
        assert!(is_windows_memory_pressure(60, 0));
    }

    #[test]
    fn wheel_delta_points_maps_win32_vertical_and_horizontal_detents() {
        assert_eq!(wheel_delta_points(WM_MOUSEWHEEL, -120), Some((0.0, -100.0)));
        assert_eq!(wheel_delta_points(WM_MOUSEWHEEL, 120), Some((0.0, 100.0)));
        assert_eq!(wheel_delta_points(WM_MOUSEHWHEEL, 120), Some((-100.0, 0.0)));
        assert_eq!(wheel_delta_points(WM_MOUSEWHEEL, 0), None);
    }

    #[test]
    fn read_png_from_stream_validates_png_header_and_rejects_empty_or_invalid_streams() {
        let mut valid_png = Vec::new();
        valid_png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        valid_png.extend_from_slice(&13u32.to_be_bytes());
        valid_png.extend_from_slice(b"IHDR");
        valid_png.extend_from_slice(&64u32.to_be_bytes());
        valid_png.extend_from_slice(&48u32.to_be_bytes());
        let stream = create_memory_stream(&valid_png).expect("create memory stream");
        assert_eq!(read_png_from_stream(&stream).expect("read PNG"), valid_png);

        let empty = create_memory_stream(&[]).expect("create empty stream");
        assert!(read_png_from_stream(&empty).is_err());

        let garbage = create_memory_stream(b"not-a-png").expect("create garbage stream");
        assert!(read_png_from_stream(&garbage).is_err());
    }
}
