//! The libraries the web view helper opens as it runs, so the app itself links none of them and starts on a machine
//! that has none.
//!
//! Declared here is what the helper calls and nothing more. Every object is a [`Ptr`]: the helper holds few, and none
//! of its own making.

#![allow(unsafe_code, non_snake_case)]

use std::ffi::{CStr, CString, c_char, c_double, c_int, c_long, c_uint, c_ulong, c_void};

pub(super) type Ptr = *mut c_void;
/// An X11 window's id, as Xlib holds one.
pub(super) type XWindow = c_ulong;

/// A GTK signal's handler, whose own signature is the signal's.
pub(super) type Handler = unsafe extern "C" fn();

pub(super) type AsyncReady = unsafe extern "C" fn(source: Ptr, result: Ptr, data: Ptr);
pub(super) type SourceFunc = unsafe extern "C" fn(data: Ptr) -> c_int;
pub(super) type EventFilter = unsafe extern "C" fn(xevent: Ptr, event: Ptr, data: Ptr) -> c_int;
pub(super) type CairoWrite =
    unsafe extern "C" fn(closure: Ptr, data: *const u8, length: c_uint) -> c_int;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Rgba {
    pub(super) red: c_double,
    pub(super) green: c_double,
    pub(super) blue: c_double,
    pub(super) alpha: c_double,
}

#[repr(C)]
pub(super) struct GError {
    pub(super) domain: u32,
    pub(super) code: c_int,
    pub(super) message: *const c_char,
}

/// Xlib's `XGenericEventCookie`, which an XInput2 event arrives in.
#[repr(C)]
pub(super) struct XGenericEventCookie {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: Ptr,
    pub(super) extension: c_int,
    pub(super) evtype: c_int,
    pub(super) cookie: c_uint,
    pub(super) data: Ptr,
}

/// The head of XInput2's `XIEnterEvent`, which is also its leave, focus in and focus out event.
#[repr(C)]
pub(super) struct XIEnterEvent {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: Ptr,
    pub(super) extension: c_int,
    pub(super) evtype: c_int,
    pub(super) time: c_ulong,
    pub(super) deviceid: c_int,
    pub(super) sourceid: c_int,
    pub(super) detail: c_int,
    pub(super) root: XWindow,
    pub(super) event: XWindow,
    pub(super) child: XWindow,
    pub(super) root_x: c_double,
    pub(super) root_y: c_double,
    pub(super) event_x: c_double,
    pub(super) event_y: c_double,
    pub(super) mode: c_int,
    pub(super) focus: c_int,
}

macro_rules! libraries {
    ($(#[$about:meta])* $libraries:ident { $($soname:literal { $($name:ident: $signature:ty;)* })* }) => {
        $(#[$about])*
        pub(super) struct $libraries {
            $($(pub(super) $name: $signature,)*)*
        }

        impl $libraries {
            /// Opens every library and finds every function, or says which is not on this machine.
            pub(super) fn open() -> Result<Self, String> {
                $(
                    let library = open($soname)?;
                    $(
                        let $name = {
                            let found = find(library, stringify!($name), $soname)?;
                            // SAFETY: a function pointer is as wide as a data pointer on every Linux target, and each
                            // signature is the one its library documents.
                            unsafe { std::mem::transmute_copy::<Ptr, $signature>(&found) }
                        };
                    )*
                )*
                Ok(Self { $($($name,)*)* })
            }
        }
    };
}

libraries! {
    /// Each function the helper calls, found in the library it is declared under.
    Libraries {
        "libglib-2.0.so.0" {
            g_main_loop_new: unsafe extern "C" fn(Ptr, c_int) -> Ptr;
            g_main_loop_run: unsafe extern "C" fn(Ptr);
            g_idle_add_full: unsafe extern "C" fn(c_int, SourceFunc, Ptr, Ptr) -> c_uint;
            g_bytes_new: unsafe extern "C" fn(*const c_void, usize) -> Ptr;
            g_bytes_unref: unsafe extern "C" fn(Ptr);
            g_error_free: unsafe extern "C" fn(*mut GError);
            g_error_new_literal: unsafe extern "C" fn(u32, c_int, *const c_char) -> *mut GError;
            g_quark_from_static_string: unsafe extern "C" fn(*const c_char) -> u32;
        }
        "libgobject-2.0.so.0" {
            g_signal_connect_data: unsafe extern "C" fn(Ptr, *const c_char, Handler, Ptr, Ptr, c_int) -> c_ulong;
            g_object_new: unsafe extern "C" fn(usize, *const c_char, ...) -> Ptr;
            g_object_unref: unsafe extern "C" fn(Ptr);
        }
        "libgio-2.0.so.0" {
            g_memory_input_stream_new_from_bytes: unsafe extern "C" fn(Ptr) -> Ptr;
        }
        "libX11.so.6" {
            XReparentWindow: unsafe extern "C" fn(Ptr, XWindow, XWindow, c_int, c_int) -> c_int;
            XSetInputFocus: unsafe extern "C" fn(Ptr, XWindow, c_int, c_ulong) -> c_int;
            XSync: unsafe extern "C" fn(Ptr, c_int) -> c_int;
            XGetGeometry: unsafe extern "C" fn(
                Ptr, XWindow, *mut XWindow, *mut c_int, *mut c_int, *mut c_uint, *mut c_uint, *mut c_uint, *mut c_uint,
            ) -> c_int;
            XQueryTree: unsafe extern "C" fn(
                Ptr, XWindow, *mut XWindow, *mut XWindow, *mut *mut XWindow, *mut c_uint,
            ) -> c_int;
            XFree: unsafe extern "C" fn(Ptr) -> c_int;
            XSetWindowBackgroundPixmap: unsafe extern "C" fn(Ptr, XWindow, c_ulong) -> c_int;
            XQueryExtension: unsafe extern "C" fn(Ptr, *const c_char, *mut c_int, *mut c_int, *mut c_int) -> c_int;
        }
        "libcairo.so.2" {
            cairo_surface_write_to_png_stream: unsafe extern "C" fn(Ptr, CairoWrite, Ptr) -> c_int;
            cairo_surface_destroy: unsafe extern "C" fn(Ptr);
            cairo_paint: unsafe extern "C" fn(Ptr);
        }
        "libgdk-3.so.0" {
            gdk_set_allowed_backends: unsafe extern "C" fn(*const c_char);
            gdk_display_get_default: unsafe extern "C" fn() -> Ptr;
            gdk_x11_display_get_xdisplay: unsafe extern "C" fn(Ptr) -> Ptr;
            gdk_x11_display_error_trap_push: unsafe extern "C" fn(Ptr);
            gdk_x11_display_error_trap_pop: unsafe extern "C" fn(Ptr) -> c_int;
            gdk_x11_window_get_xid: unsafe extern "C" fn(Ptr) -> XWindow;
            gdk_window_get_events: unsafe extern "C" fn(Ptr) -> c_int;
            gdk_window_set_events: unsafe extern "C" fn(Ptr, c_int);
            gdk_window_add_filter: unsafe extern "C" fn(Ptr, EventFilter, Ptr);
            gdk_event_get_time: unsafe extern "C" fn(Ptr) -> u32;
            gdk_event_get_state: unsafe extern "C" fn(Ptr, *mut c_uint) -> c_int;
            gdk_event_get_keyval: unsafe extern "C" fn(Ptr, *mut c_uint) -> c_int;
            gdk_event_get_scroll_deltas: unsafe extern "C" fn(Ptr, *mut c_double, *mut c_double) -> c_int;
            gdk_event_get_scroll_direction: unsafe extern "C" fn(Ptr, *mut c_uint) -> c_int;
            gdk_rgba_parse: unsafe extern "C" fn(*mut Rgba, *const c_char) -> c_int;
            gdk_cairo_set_source_rgba: unsafe extern "C" fn(Ptr, *const Rgba);
        }
        "libgtk-3.so.0" {
            gtk_init_check: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) -> c_int;
            gtk_window_new: unsafe extern "C" fn(c_int) -> Ptr;
            gtk_window_resize: unsafe extern "C" fn(Ptr, c_int, c_int);
            gtk_container_add: unsafe extern "C" fn(Ptr, Ptr);
            gtk_widget_realize: unsafe extern "C" fn(Ptr);
            gtk_widget_get_window: unsafe extern "C" fn(Ptr) -> Ptr;
            gtk_widget_get_scale_factor: unsafe extern "C" fn(Ptr) -> c_int;
            gtk_widget_set_app_paintable: unsafe extern "C" fn(Ptr, c_int);
            gtk_widget_show: unsafe extern "C" fn(Ptr);
            gtk_widget_show_all: unsafe extern "C" fn(Ptr);
            gtk_widget_hide: unsafe extern "C" fn(Ptr);
            gtk_widget_queue_draw: unsafe extern "C" fn(Ptr);
            gtk_widget_grab_focus: unsafe extern "C" fn(Ptr);
            gtk_widget_destroy: unsafe extern "C" fn(Ptr);
        }
        "libsoup-3.0.so.0" {
            soup_message_headers_new: unsafe extern "C" fn(c_int) -> Ptr;
            soup_message_headers_append: unsafe extern "C" fn(Ptr, *const c_char, *const c_char);
        }
        "libwebkit2gtk-4.1.so.0" {
            webkit_website_data_manager_new_ephemeral: unsafe extern "C" fn() -> Ptr;
            webkit_web_context_new_with_website_data_manager: unsafe extern "C" fn(Ptr) -> Ptr;
            webkit_web_context_set_sandbox_enabled: unsafe extern "C" fn(Ptr, c_int);
            webkit_web_context_get_sandbox_enabled: unsafe extern "C" fn(Ptr) -> c_int;
            webkit_web_context_set_cache_model: unsafe extern "C" fn(Ptr, c_int);
            webkit_web_context_register_uri_scheme: unsafe extern "C" fn(
                Ptr, *const c_char, unsafe extern "C" fn(Ptr, Ptr), Ptr, Ptr,
            );
            webkit_uri_scheme_request_get_uri: unsafe extern "C" fn(Ptr) -> *const c_char;
            webkit_uri_scheme_request_get_web_view: unsafe extern "C" fn(Ptr) -> Ptr;
            webkit_uri_scheme_request_finish_with_response: unsafe extern "C" fn(Ptr, Ptr);
            webkit_uri_scheme_request_finish_error: unsafe extern "C" fn(Ptr, *mut GError);
            webkit_uri_scheme_response_new: unsafe extern "C" fn(Ptr, i64) -> Ptr;
            webkit_uri_scheme_response_set_status: unsafe extern "C" fn(Ptr, c_uint, *const c_char);
            webkit_uri_scheme_response_set_content_type: unsafe extern "C" fn(Ptr, *const c_char);
            webkit_uri_scheme_response_set_http_headers: unsafe extern "C" fn(Ptr, Ptr);
            webkit_user_content_manager_new: unsafe extern "C" fn() -> Ptr;
            webkit_user_content_manager_add_filter: unsafe extern "C" fn(Ptr, Ptr);
            webkit_user_content_manager_add_script: unsafe extern "C" fn(Ptr, Ptr);
            webkit_user_content_manager_remove_all_scripts: unsafe extern "C" fn(Ptr);
            webkit_user_content_filter_store_new: unsafe extern "C" fn(*const c_char) -> Ptr;
            webkit_user_content_filter_store_save: unsafe extern "C" fn(
                Ptr, *const c_char, Ptr, Ptr, AsyncReady, Ptr,
            );
            webkit_user_content_filter_store_save_finish: unsafe extern "C" fn(Ptr, Ptr, *mut *mut GError) -> Ptr;
            webkit_user_script_new: unsafe extern "C" fn(
                *const c_char, c_int, c_int, *const *const c_char, *const *const c_char,
            ) -> Ptr;
            webkit_user_script_unref: unsafe extern "C" fn(Ptr);
            webkit_settings_new: unsafe extern "C" fn() -> Ptr;
            webkit_settings_set_enable_webrtc: unsafe extern "C" fn(Ptr, c_int);
            webkit_settings_get_enable_webrtc: unsafe extern "C" fn(Ptr) -> c_int;
            webkit_settings_set_enable_media_stream: unsafe extern "C" fn(Ptr, c_int);
            webkit_settings_set_enable_html5_local_storage: unsafe extern "C" fn(Ptr, c_int);
            webkit_settings_set_enable_html5_database: unsafe extern "C" fn(Ptr, c_int);
            webkit_settings_set_enable_page_cache: unsafe extern "C" fn(Ptr, c_int);
            webkit_settings_set_enable_developer_extras: unsafe extern "C" fn(Ptr, c_int);
            webkit_settings_set_javascript_can_open_windows_automatically: unsafe extern "C" fn(Ptr, c_int);
            webkit_web_view_get_type: unsafe extern "C" fn() -> usize;
            webkit_web_view_terminate_web_process: unsafe extern "C" fn(Ptr);
            webkit_web_view_set_background_color: unsafe extern "C" fn(Ptr, *const Rgba);
            webkit_web_view_load_uri: unsafe extern "C" fn(Ptr, *const c_char);
            webkit_web_view_call_async_javascript_function: unsafe extern "C" fn(
                Ptr,
                *const c_char,
                isize,
                Ptr,
                *const c_char,
                *const c_char,
                Ptr,
                AsyncReady,
                Ptr,
            );
            webkit_web_view_evaluate_javascript: unsafe extern "C" fn(
                Ptr, *const c_char, isize, *const c_char, *const c_char, Ptr, Option<AsyncReady>, Ptr,
            );
            webkit_web_view_get_snapshot: unsafe extern "C" fn(Ptr, c_int, c_int, Ptr, AsyncReady, Ptr);
            webkit_web_view_get_snapshot_finish: unsafe extern "C" fn(Ptr, Ptr, *mut *mut GError) -> Ptr;
            webkit_permission_request_deny: unsafe extern "C" fn(Ptr);
            webkit_file_chooser_request_cancel: unsafe extern "C" fn(Ptr);
            webkit_policy_decision_use: unsafe extern "C" fn(Ptr);
            webkit_policy_decision_ignore: unsafe extern "C" fn(Ptr);
            webkit_navigation_policy_decision_get_navigation_action: unsafe extern "C" fn(Ptr) -> Ptr;
            webkit_navigation_action_get_request: unsafe extern "C" fn(Ptr) -> Ptr;
            webkit_uri_request_get_uri: unsafe extern "C" fn(Ptr) -> *const c_char;
            webkit_download_cancel: unsafe extern "C" fn(Ptr);
            webkit_network_error_quark: unsafe extern "C" fn() -> u32;
            webkit_policy_error_quark: unsafe extern "C" fn() -> u32;
        }
    }
}

#[cfg(debug_assertions)]
libraries! {
    /// What a check makes the window with that a page is mounted in.
    WindowMaker {
        "libX11.so.6" {
            XOpenDisplay: unsafe extern "C" fn(*const c_char) -> Ptr;
            XDefaultRootWindow: unsafe extern "C" fn(Ptr) -> XWindow;
            XCreateSimpleWindow: unsafe extern "C" fn(
                Ptr, XWindow, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong,
            ) -> XWindow;
            XMapWindow: unsafe extern "C" fn(Ptr, XWindow) -> c_int;
            XSync: unsafe extern "C" fn(Ptr, c_int) -> c_int;
            XCloseDisplay: unsafe extern "C" fn(Ptr) -> c_int;
        }
    }
}

// A field or two of these is read only to place the ones after it.
const _: () = assert!(std::mem::size_of::<c_long>() == std::mem::size_of::<XWindow>());

fn open(soname: &str) -> Result<Ptr, String> {
    let name = CString::new(soname).map_err(|error| error.to_string())?;
    // SAFETY: opening a system library runs its initialisers, on the helper's main thread before any other work. It is
    // never closed.
    let library = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
    if library.is_null() {
        return Err(why().unwrap_or_else(|| format!("{soname} could not be opened")));
    }
    Ok(library)
}

fn find(library: Ptr, name: &str, soname: &str) -> Result<Ptr, String> {
    let symbol = CString::new(name).map_err(|error| error.to_string())?;
    // SAFETY: `library` was opened above and stays open.
    let found = unsafe { libc::dlsym(library, symbol.as_ptr()) };
    if found.is_null() {
        return Err(format!("{soname} has no {name}"));
    }
    Ok(found)
}

fn why() -> Option<String> {
    // SAFETY: `dlerror` answers null or a string that stands until the next call on this thread.
    unsafe {
        let why = libc::dlerror();
        (!why.is_null()).then(|| CStr::from_ptr(why).to_string_lossy().into_owned())
    }
}
