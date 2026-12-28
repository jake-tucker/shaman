//! The web view helper: this executable, started again to run GTK and WebKitGTK in a process of its own.
//!
//! GTK wants its own main loop and its own X11 connection, ends the process on an X error, and brings a web engine
//! with it. Out here none of that is Shaman's: a helper that falls takes no more than its visuals, which go back to
//! their stills. Each web view stands in a GTK window placed inside the X11 window Rune gave the visual.
//!
//! What keeps a page in, each of it checked before any page loads:
//! 1. WebKit's `bwrap` sandbox around every web process, which this WebKitGTK leaves off unless it is asked for.
//! 2. [`VisualResourceResolver`], which alone answers for the one scheme a page can load, with
//!    [`VISUAL_CSP_HEADER`](crate::visuals::host::VISUAL_CSP_HEADER) on the document.
//! 3. [`VISUAL_CONTENT_RULE_LIST_JSON`], which blocks every other URL, preconnects included, which the CSP lets by.
//! 4. WebRTC turned off, as neither of the two above holds it.
//! 5. An ephemeral data store, and no navigation, window, download, dialog, file or permission granted.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr, c_char, c_double, c_int, c_uint, c_ulong};
use std::fs::File;
use std::io::{self, BufReader, BufWriter};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;
use std::ptr;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use shaman_client_model::visuals::VisualDocumentBundle;

use super::libraries::{
    GError, Handler, Libraries, Ptr, Rgba, XGenericEventCookie, XIEnterEvent, XWindow,
};
use super::wire::{HelperRequest, PageLook, VisualHandle, read_request, write_event};
use crate::os::VisualInstanceEvent;
use crate::visuals::host::{
    VISUAL_CONTENT_RULE_LIST_JSON, VISUAL_DOCUMENT_SCHEME, VISUAL_DOCUMENT_URL,
    VisualResourceResolver, VisualResourceResponse, allow_navigation,
};
use crate::visuals::theme_css::VisualThemeCss;

/// The one argument that starts this executable as the helper.
pub(crate) const HELPER_ARGUMENT: &str = "--visual-helper";

/// How far a wheel's notch scrolls, in points: as far as Rune scrolls the transcript for one on Linux.
const POINTS_PER_NOTCH: f64 = 120.0;

/// How long the main thread has to end the pages once Shaman is gone.
const LAST_MOMENT: Duration = Duration::from_secs(1);

const TRUE: c_int = 1;
const FALSE: c_int = 0;

const GTK_WINDOW_POPUP: c_int = 1;
const GDK_KEYS: c_int = (1 << 10) | (1 << 11);
const GDK_KEY_ESCAPE: c_uint = 0xff1b;
/// Shift, Control, Alt and Super.
const GDK_CHORD: c_uint = 1 | (1 << 2) | (1 << 3) | (1 << 26);
const GDK_FILTER_CONTINUE: c_int = 0;
const GDK_FILTER_REMOVE: c_int = 2;
const X_GENERIC_EVENT: c_int = 35;
const X_REVERT_TO_PARENT: c_int = 2;
const XI_ENTER: c_int = 7;
const XI_LEAVE: c_int = 8;
const XI_FOCUS_IN: c_int = 9;
const XI_FOCUS_OUT: c_int = 10;
const XI_NOTIFY_INFERIOR: c_int = 2;
/// `XINotifyPointer`, `XINotifyPointerRoot` and `XINotifyDetailNone` run from here up.
const XI_NOTIFY_POINTER: c_int = 5;
const SOUP_RESPONSE_HEADERS: c_int = 1;
const WEBKIT_CACHE_MODEL_DOCUMENT_VIEWER: c_int = 0;
const WEBKIT_INJECT_TOP_FRAME: c_int = 1;
const WEBKIT_INJECT_AT_DOCUMENT_START: c_int = 0;
const WEBKIT_LOAD_STARTED: c_int = 0;
const WEBKIT_LOAD_FINISHED: c_int = 3;
const WEBKIT_POLICY_NAVIGATION: c_int = 0;
const WEBKIT_POLICY_RESPONSE: c_int = 2;
const WEBKIT_NETWORK_ERROR_CANCELLED: c_int = 302;
const WEBKIT_POLICY_ERROR_INTERRUPTED: c_int = 102;
const WEBKIT_WEB_PROCESS_TERMINATED_BY_API: c_int = 2;

/// Turns a handler to the type `g_signal_connect_data` takes, holding it to the signature named.
macro_rules! handler {
    ($handler:ident, ($($argument:ty),*) $(-> $answer:ty)?) => {{
        let handler: unsafe extern "C" fn($($argument),*) $(-> $answer)? = $handler;
        std::mem::transmute::<unsafe extern "C" fn($($argument),*) $(-> $answer)?, Handler>(handler)
    }};
}

/// Whether this process was started as the helper.
pub(crate) fn is_asked_for() -> bool {
    let mut arguments = std::env::args_os().skip(1);
    arguments.next().as_deref() == Some(OsStr::new(HELPER_ARGUMENT)) && arguments.next().is_none()
}

/// Runs the helper until Shaman closes its input.
pub(crate) fn run() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("shaman's web view helper could not start: {why}");
            ExitCode::FAILURE
        }
    }
}

/// One mounted page. A signal's handler is given its handle and looks it up, so one that outlives it finds nothing.
struct Page {
    handle: VisualHandle,
    resolver: VisualResourceResolver,
    /// The GTK window inside Rune's.
    window: Ptr,
    view: Ptr,
    /// Holds the page's bootstrap script and the content rules.
    content: Ptr,
    xid: XWindow,
    background: Cell<Rgba>,
    /// Whether the window truly has the keyboard, rather than the pointer resting on it.
    focused: Cell<bool>,
    captures_input: Cell<bool>,
    /// How many loads the page has begun, which tells the one under way from one a restart cut short.
    loads: Cell<u64>,
    /// Whether the load under way has failed, whose end WebKit reports as any other's.
    load_failed: Cell<bool>,
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: the one reference this made, on the main thread, where every page is held.
        unsafe { (helper().libraries.g_object_unref)(self.content) };
    }
}

struct Helper {
    libraries: Libraries,
    display: Ptr,
    xdisplay: Ptr,
    xinput: c_int,
    context: Ptr,
    /// The compiled content rules, without which no page is made.
    rules: Cell<Ptr>,
    pages: RefCell<HashMap<VisualHandle, Rc<Page>>>,
    requests: Receiver<(VisualHandle, HelperRequest)>,
    events: RefCell<BufWriter<File>>,
}

thread_local! {
    /// The helper, for the handlers GTK calls, all of them on the main thread.
    static HELPER: Cell<Option<&'static Helper>> = const { Cell::new(None) };
}

fn helper() -> &'static Helper {
    HELPER.get().expect("GTK calls back only once started")
}

fn page(data: Ptr) -> Option<Rc<Page>> {
    helper()
        .pages
        .borrow()
        .get(&(data as VisualHandle))
        .cloned()
}

fn start() -> Result<(), String> {
    let (input, output) = take_streams().map_err(|error| error.to_string())?;
    if std::env::var_os("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS").is_some_and(|set| set != "0") {
        return Err("the environment turns the browser sandbox off".to_owned());
    }
    let libraries = Libraries::open()?;
    let l = &libraries;
    // SAFETY: GTK's own start, on the main thread, before any other call into it.
    let (display, xdisplay, xinput) = unsafe {
        (l.gdk_set_allowed_backends)(c"x11".as_ptr());
        if (l.gtk_init_check)(ptr::null_mut(), ptr::null_mut()) == FALSE {
            return Err("no X11 display could be opened".to_owned());
        }
        let display = (l.gdk_display_get_default)();
        // Rune's window can go at any moment, and GDK ends the process on an X error outside a trap, so this one is
        // never popped.
        (l.gdk_x11_display_error_trap_push)(display);
        let xdisplay = (l.gdk_x11_display_get_xdisplay)(display);
        let (mut opcode, mut event, mut error) = (0, 0, 0);
        (l.XQueryExtension)(
            xdisplay,
            c"XInputExtension".as_ptr(),
            &mut opcode,
            &mut event,
            &mut error,
        );
        (display, xdisplay, opcode)
    };
    // SAFETY: a fresh context, set up before any web process of it starts, which the sandbox has to be.
    let context = unsafe {
        let data = (l.webkit_website_data_manager_new_ephemeral)();
        let context = (l.webkit_web_context_new_with_website_data_manager)(data);
        (l.webkit_web_context_set_sandbox_enabled)(context, TRUE);
        if (l.webkit_web_context_get_sandbox_enabled)(context) == FALSE {
            return Err("WebKitGTK would not turn its sandbox on".to_owned());
        }
        (l.webkit_web_context_set_cache_model)(context, WEBKIT_CACHE_MODEL_DOCUMENT_VIEWER);
        let scheme = c_string(VISUAL_DOCUMENT_SCHEME);
        (l.webkit_web_context_register_uri_scheme)(
            context,
            scheme.as_ptr(),
            on_resource,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        context
    };

    let (ask, requests) = mpsc::channel();
    let helper: &'static Helper = Box::leak(Box::new(Helper {
        libraries,
        display,
        xdisplay,
        xinput,
        context,
        rules: Cell::new(ptr::null_mut()),
        pages: RefCell::default(),
        requests,
        events: RefCell::new(BufWriter::new(output)),
    }));
    HELPER.set(Some(helper));
    let l = &helper.libraries;

    // SAFETY: `on_download` takes what `download-started` gives.
    unsafe {
        connect(
            context,
            c"download-started",
            handler!(on_download, (Ptr, Ptr, Ptr)),
            0,
        );
    }
    compile_rules(l)?;

    let wake = l.g_idle_add_full;
    std::thread::Builder::new()
        .name("requests".to_owned())
        .spawn(move || {
            let mut input = BufReader::new(input);
            while let Ok(Some(request)) = read_request(&mut input) {
                if ask.send(request).is_err() {
                    break;
                }
                // SAFETY: GLib takes a source from any thread, and runs it on the main one.
                unsafe { wake(0, on_requests, ptr::null_mut(), ptr::null_mut()) };
            }
            // Shaman is gone, or cannot be followed. The main thread ends the pages and then this process, and has a
            // moment to, as it may be stuck.
            // SAFETY: as above. The last ends the process and runs nothing of it.
            unsafe {
                wake(0, on_end, ptr::null_mut(), ptr::null_mut());
                std::thread::sleep(LAST_MOMENT);
                libc::_exit(0)
            }
        })
        .map_err(|error| error.to_string())?;

    // SAFETY: the main thread's own loop, which runs until the process ends.
    unsafe { (l.g_main_loop_run)((l.g_main_loop_new)(ptr::null_mut(), FALSE)) };
    Ok(())
}

/// Takes the pipes to Shaman off standard input and output, so nothing a library prints lands among the events and no
/// process WebKit starts holds them open.
fn take_streams() -> io::Result<(File, File)> {
    let own = |fd: c_int| -> io::Result<File> {
        // SAFETY: duplicates a descriptor of this process and owns the copy.
        unsafe {
            let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
            if copy < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from(OwnedFd::from_raw_fd(copy)))
        }
    };
    let streams = (own(libc::STDIN_FILENO)?, own(libc::STDOUT_FILENO)?);
    let nothing = File::open("/dev/null")?;
    // SAFETY: puts live descriptors in the place of the two just copied.
    let replaced = unsafe {
        libc::dup2(
            std::os::fd::AsRawFd::as_raw_fd(&nothing),
            libc::STDIN_FILENO,
        ) >= 0
            && libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) >= 0
    };
    if !replaced {
        return Err(io::Error::last_os_error());
    }
    Ok(streams)
}

/// Has WebKit compile the content rules, whose store wants a directory only while it does.
fn compile_rules(l: &Libraries) -> Result<(), String> {
    let mut template = std::env::temp_dir()
        .join("shaman-visual-rules-XXXXXX")
        .as_os_str()
        .as_bytes()
        .to_vec();
    template.push(0);
    // SAFETY: `template` is a path ending in the six marks `mkdtemp` writes over, and a null.
    if unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null() {
        return Err(format!(
            "no directory for WebKit's content rules: {}",
            io::Error::last_os_error()
        ));
    }
    let directory = CString::from_vec_with_nul(template).map_err(|error| error.to_string())?;
    // SAFETY: WebKit copies the path and takes its own reference to the rules. `on_rules` frees the path.
    unsafe {
        let rules = (l.g_bytes_new)(
            VISUAL_CONTENT_RULE_LIST_JSON.as_ptr().cast(),
            VISUAL_CONTENT_RULE_LIST_JSON.len(),
        );
        let store = (l.webkit_user_content_filter_store_new)(directory.as_ptr());
        (l.webkit_user_content_filter_store_save)(
            store,
            c"shaman-visual-isolation".as_ptr(),
            rules,
            ptr::null_mut(),
            on_rules,
            directory.into_raw().cast(),
        );
        (l.g_bytes_unref)(rules);
    }
    Ok(())
}

unsafe extern "C" fn on_rules(store: Ptr, result: Ptr, directory: Ptr) {
    let helper = helper();
    let l = &helper.libraries;
    let mut error = ptr::null_mut();
    // SAFETY: finishes the save `store` began, whose path this owns.
    let (rules, directory) = unsafe {
        let rules = (l.webkit_user_content_filter_store_save_finish)(store, result, &mut error);
        (l.g_object_unref)(store);
        (rules, CString::from_raw(directory.cast()))
    };
    // WebKit has mapped what it compiled, which stands without its file.
    let _ = std::fs::remove_dir_all(OsStr::from_bytes(directory.as_bytes()));
    if rules.is_null() {
        // SAFETY: a save that answers null says why.
        let why = unsafe { take_error(l, error) }.1;
        eprintln!("shaman's web view helper could not compile its content rules: {why}");
        // No page is ever shown without them. Every visual waiting falls back as the helper ends.
        std::process::exit(1);
    }
    helper.rules.set(rules);
    helper.answer();
}

unsafe extern "C" fn on_requests(_data: Ptr) -> c_int {
    helper().answer();
    FALSE
}

impl Helper {
    /// Carries out what Shaman has asked, once the rules every page needs are ready.
    fn answer(&self) {
        if self.rules.get().is_null() {
            return;
        }
        while let Ok((handle, request)) = self.requests.try_recv() {
            self.carry_out(handle, request);
        }
    }

    fn tell(&self, handle: VisualHandle, event: &VisualInstanceEvent) {
        if let Err(error) = write_event(&mut *self.events.borrow_mut(), handle, event) {
            eprintln!("shaman's web view helper could not reach Shaman: {error}");
            std::process::exit(1);
        }
    }

    fn fail(&self, handle: VisualHandle, why: impl Into<String>) {
        self.tell(handle, &VisualInstanceEvent::Failed(why.into()));
    }

    fn carry_out(&self, handle: VisualHandle, request: HelperRequest) {
        if let HelperRequest::Mount {
            parent,
            bundle,
            look,
        } = request
        {
            if let Err(why) = self.mount(handle, XWindow::from(parent), &bundle, &look) {
                self.fail(handle, why);
            }
            return;
        }
        let Some(page) = self.pages.borrow().get(&handle).cloned() else {
            return;
        };
        let l = &self.libraries;
        match request {
            HelperRequest::Mount { .. } => {}
            // The view and not its window, which stays the child Rune hands the keyboard to. A hidden view stops
            // drawing and running its animations, and keeps its state.
            // SAFETY: the page is mounted, so its widgets live.
            HelperRequest::Suspend(true) => unsafe { (l.gtk_widget_hide)(page.view) },
            HelperRequest::Suspend(false) => unsafe {
                (l.gtk_widget_show)(page.view);
                (l.gtk_widget_grab_focus)(page.view);
            },
            HelperRequest::CaptureInput(capture) => {
                page.captures_input.set(capture);
                self.evaluate(&page, VisualThemeCss::input_capture_script(capture));
            }
            HelperRequest::Theme { look, update } => {
                self.dress(&page, &look);
                self.evaluate(&page, &update);
            }
            HelperRequest::Restart { look } => {
                self.dress(&page, &look);
                self.end_process(&page);
                self.load(&page);
            }
            HelperRequest::Snapshot { request_id } => {
                let asked = Box::into_raw(Box::new((handle, request_id)));
                // SAFETY: the visible region, as it is; `on_snapshot` takes `asked` back.
                unsafe {
                    (l.webkit_web_view_get_snapshot)(
                        page.view,
                        0,
                        0,
                        ptr::null_mut(),
                        on_snapshot,
                        asked.cast(),
                    );
                }
            }
            HelperRequest::Close => {
                // Forgotten first, so its window's end is not told of as a loss.
                self.pages.borrow_mut().remove(&handle);
                self.end_process(&page);
                // SAFETY: the page was mounted until now, so its window lives.
                unsafe { (l.gtk_widget_destroy)(page.window) };
            }
        }
    }

    fn mount(
        &self,
        handle: VisualHandle,
        parent: XWindow,
        bundle: &VisualDocumentBundle,
        look: &PageLook,
    ) -> Result<(), String> {
        const NO_PARENT: &str = "The visual's window went before its page was ready.";
        let l = &self.libraries;
        let (width, height) = self.size_of(parent).ok_or(NO_PARENT)?;
        // SAFETY: GTK and WebKit on their main thread. Each object made here is given to the one that holds it.
        let page = unsafe {
            let settings = (l.webkit_settings_new)();
            (l.webkit_settings_set_enable_webrtc)(settings, FALSE);
            if (l.webkit_settings_get_enable_webrtc)(settings) != FALSE {
                return Err("WebKitGTK would not turn WebRTC off.".to_owned());
            }
            (l.webkit_settings_set_enable_media_stream)(settings, FALSE);
            (l.webkit_settings_set_enable_html5_local_storage)(settings, FALSE);
            (l.webkit_settings_set_enable_html5_database)(settings, FALSE);
            (l.webkit_settings_set_enable_page_cache)(settings, FALSE);
            (l.webkit_settings_set_enable_developer_extras)(settings, FALSE);
            (l.webkit_settings_set_javascript_can_open_windows_automatically)(settings, FALSE);
            let content = (l.webkit_user_content_manager_new)();
            (l.webkit_user_content_manager_add_filter)(content, self.rules.get());
            let view = (l.g_object_new)(
                (l.webkit_web_view_get_type)(),
                c"web-context".as_ptr(),
                self.context,
                c"user-content-manager".as_ptr(),
                content,
                c"settings".as_ptr(),
                settings,
                ptr::null::<c_char>(),
            );
            (l.g_object_unref)(settings);

            // A popup is one no window manager touches. It is placed inside Rune's window before it is ever shown, so
            // it never stands on the desktop.
            let window = (l.gtk_window_new)(GTK_WINDOW_POPUP);
            let scale = (l.gtk_widget_get_scale_factor)(window).max(1);
            (l.gtk_window_resize)(window, (width / scale).max(1), (height / scale).max(1));
            (l.gtk_container_add)(window, view);
            (l.gtk_widget_realize)(window);
            let xid = (l.gdk_x11_window_get_xid)((l.gtk_widget_get_window)(window));
            let placed = self.trapped(|| {
                (l.XReparentWindow)(self.xdisplay, xid, parent, 0, 0);
                (l.XSync)(self.xdisplay, FALSE);
            });
            if !placed {
                (l.gtk_widget_destroy)(window);
                (l.g_object_unref)(content);
                return Err(NO_PARENT.to_owned());
            }
            self.keep_uncovered(parent);
            Rc::new(Page {
                handle,
                resolver: VisualResourceResolver::new(bundle),
                window,
                view,
                content,
                xid,
                background: Cell::new(WHITE),
                focused: Cell::new(false),
                captures_input: Cell::new(false),
                loads: Cell::new(0),
                load_failed: Cell::new(false),
            })
        };
        self.pages.borrow_mut().insert(handle, Rc::clone(&page));
        self.dress(&page, look);
        self.set_focused(&page, false);
        let data = handle as Ptr;
        // SAFETY: each handler takes what its signal gives, and is handed the page's handle.
        unsafe {
            let window = page.window;
            let view = page.view;
            (l.gtk_widget_set_app_paintable)(window, TRUE);
            (l.gdk_window_add_filter)((l.gtk_widget_get_window)(window), on_xevent, data);
            connect(
                window,
                c"draw",
                handler!(on_draw, (Ptr, Ptr, Ptr) -> c_int),
                handle,
            );
            connect(window, c"destroy", handler!(on_destroy, (Ptr, Ptr)), handle);
            // On the window, whose handler runs before the page sees the key.
            connect(
                window,
                c"key-press-event",
                handler!(on_key, (Ptr, Ptr, Ptr) -> c_int),
                handle,
            );
            connect(
                view,
                c"button-press-event",
                handler!(on_button, (Ptr, Ptr, Ptr) -> c_int),
                handle,
            );
            connect(
                view,
                c"scroll-event",
                handler!(on_scroll, (Ptr, Ptr, Ptr) -> c_int),
                handle,
            );
            connect(
                view,
                c"load-changed",
                handler!(on_load, (Ptr, c_int, Ptr)),
                handle,
            );
            connect(
                view,
                c"load-failed",
                handler!(on_load_failed, (Ptr, c_int, *const c_char, *mut GError, Ptr) -> c_int),
                handle,
            );
            connect(
                view,
                c"web-process-terminated",
                handler!(on_terminated, (Ptr, c_int, Ptr)),
                handle,
            );
            connect(
                view,
                c"decide-policy",
                handler!(on_policy, (Ptr, Ptr, c_int, Ptr) -> c_int),
                handle,
            );
            connect(
                view,
                c"permission-request",
                handler!(on_permission, (Ptr, Ptr, Ptr) -> c_int),
                handle,
            );
            connect(
                view,
                c"run-file-chooser",
                handler!(on_file_chooser, (Ptr, Ptr, Ptr) -> c_int),
                handle,
            );
            connect(
                view,
                c"context-menu",
                handler!(refuse_menu, (Ptr, Ptr, Ptr, Ptr, Ptr) -> c_int),
                handle,
            );
            for refused in [c"script-dialog", c"print", c"show-notification"] {
                connect(
                    view,
                    refused,
                    handler!(refuse, (Ptr, Ptr, Ptr) -> c_int),
                    handle,
                );
            }
            connect(
                view,
                c"enter-fullscreen",
                handler!(refuse_fullscreen, (Ptr, Ptr) -> c_int),
                handle,
            );
            (l.gtk_widget_show_all)(window);
            (l.gtk_widget_grab_focus)(view);
        }
        self.load(&page);
        Ok(())
    }

    /// The size of the X11 window `of` in pixels, or `None` where it is gone.
    fn size_of(&self, of: XWindow) -> Option<(c_int, c_int)> {
        let l = &self.libraries;
        let (mut root, mut x, mut y) = (0, 0, 0);
        let (mut width, mut height, mut border, mut depth) = (0, 0, 0, 0);
        let mut answered = 0;
        // SAFETY: Xlib writes each answer to a place of its own.
        let there = self.trapped(|| unsafe {
            answered = (l.XGetGeometry)(
                self.xdisplay,
                of,
                &mut root,
                &mut x,
                &mut y,
                &mut width,
                &mut height,
                &mut border,
                &mut depth,
            );
        });
        (there && answered != 0).then_some((width as c_int, height as c_int))
    }

    /// Has Shaman's window keep what stands in it where a page is taken away, until Shaman has drawn there. Rune makes
    /// the window with a black background, and the X server would paint that the moment `container` is hidden.
    fn keep_uncovered(&self, container: XWindow) {
        // Rune holds the container in a window that clips it, and that one in Shaman's.
        let window = self
            .parent_of(container)
            .and_then(|clip| self.parent_of(clip));
        if let Some(window) = window {
            // SAFETY: a plain request, for no background.
            self.trapped(|| unsafe {
                (self.libraries.XSetWindowBackgroundPixmap)(self.xdisplay, window, 0);
            });
        }
    }

    /// The window that holds the X11 window `of`, or `None` where that is the screen's own or `of` is gone.
    fn parent_of(&self, of: XWindow) -> Option<XWindow> {
        let l = &self.libraries;
        let (mut root, mut parent, mut children, mut count) = (0, 0, ptr::null_mut(), 0);
        // SAFETY: Xlib writes each answer to a place of its own, and the list of children is freed as it asks.
        self.trapped(|| unsafe {
            (l.XQueryTree)(
                self.xdisplay,
                of,
                &mut root,
                &mut parent,
                &mut children,
                &mut count,
            );
            if !children.is_null() {
                (l.XFree)(children.cast());
            }
        });
        (parent != 0 && parent != root).then_some(parent)
    }

    /// Runs `work` and answers whether the X server found nothing wrong with it.
    fn trapped(&self, work: impl FnOnce()) -> bool {
        let l = &self.libraries;
        // SAFETY: a trap pushed and popped in pairs, inside the one that is never popped.
        unsafe {
            (l.gdk_x11_display_error_trap_push)(self.display);
            work();
            (l.gdk_x11_display_error_trap_pop)(self.display) == 0
        }
    }

    /// Gives `page` the background it shows before and beneath its own, and the script its next load starts with.
    fn dress(&self, page: &Page, look: &PageLook) {
        let l = &self.libraries;
        let background = c_string(&look.background);
        let bootstrap = c_string(&look.bootstrap);
        // SAFETY: the page's own objects, and strings that outlive the calls that copy them.
        unsafe {
            let mut colour = WHITE;
            if (l.gdk_rgba_parse)(&mut colour, background.as_ptr()) != FALSE {
                page.background.set(colour);
            }
            let colour = page.background.get();
            (l.webkit_web_view_set_background_color)(page.view, &colour);
            (l.gtk_widget_queue_draw)(page.window);
            let script = (l.webkit_user_script_new)(
                bootstrap.as_ptr(),
                WEBKIT_INJECT_TOP_FRAME,
                WEBKIT_INJECT_AT_DOCUMENT_START,
                ptr::null(),
                ptr::null(),
            );
            (l.webkit_user_content_manager_remove_all_scripts)(page.content);
            (l.webkit_user_content_manager_add_script)(page.content, script);
            (l.webkit_user_script_unref)(script);
        }
    }

    /// Ends the web process of `page`. Asked to end or to load anew, a page caught in a script would first finish it,
    /// and WebKit gives one that never does a quarter of a minute.
    fn end_process(&self, page: &Page) {
        // What still waits on the load under way is answered as its process ends, and is then of a load gone by.
        page.loads.set(page.loads.get() + 1);
        // SAFETY: the page's view lives as long as its window, which is not destroyed yet.
        unsafe { (self.libraries.webkit_web_view_terminate_web_process)(page.view) };
    }

    fn load(&self, page: &Page) {
        page.loads.set(page.loads.get() + 1);
        let url = c_string(VISUAL_DOCUMENT_URL);
        // SAFETY: WebKit copies the address.
        unsafe { (self.libraries.webkit_web_view_load_uri)(page.view, url.as_ptr()) };
    }

    fn evaluate(&self, page: &Page, script: &str) {
        let script = c_string(script);
        // SAFETY: WebKit copies the script, which runs in the page's own world with nobody waiting on it.
        unsafe {
            (self.libraries.webkit_web_view_evaluate_javascript)(
                page.view,
                script.as_ptr(),
                -1,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                None,
                ptr::null_mut(),
            );
        }
    }

    /// Tells Shaman the page is ready once it has drawn itself. A page has loaded a few frames before it is first drawn,
    /// and shown any sooner would stand blank in place of its still.
    fn tell_once_drawn(&self, page: &Page) {
        // The second frame begins once the first is drawn.
        const DRAWN: &CStr = c"return new Promise((drawn) => \
            requestAnimationFrame(() => requestAnimationFrame(() => drawn())))";
        let load = Box::into_raw(Box::new((page.handle, page.loads.get())));
        // SAFETY: WebKit copies the script, which runs in a world of its own, where the page cannot hold it up.
        // `on_drawn` takes `load` back.
        unsafe {
            (self
                .libraries
                .webkit_web_view_call_async_javascript_function)(
                page.view,
                DRAWN.as_ptr(),
                -1,
                ptr::null_mut(),
                c"shaman".as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                on_drawn,
                load.cast(),
            );
        }
    }

    /// Hears keys only while the page truly has the keyboard. X gives a key to the window under the pointer where that
    /// lies inside the focused one, so a page that always heard them would take what is typed to Shaman whenever the
    /// pointer rested on it.
    fn set_focused(&self, page: &Page, focused: bool) {
        page.focused.set(focused);
        let l = &self.libraries;
        // SAFETY: the page's window is realized for as long as it lives.
        unsafe {
            let window = (l.gtk_widget_get_window)(page.window);
            let events = (l.gdk_window_get_events)(window);
            let events = if focused {
                events | GDK_KEYS
            } else {
                events & !GDK_KEYS
            };
            (l.gdk_window_set_events)(window, events);
        }
    }
}

const WHITE: Rgba = Rgba {
    red: 1.0,
    green: 1.0,
    blue: 1.0,
    alpha: 1.0,
};

/// `text` for C, up to any null in it.
fn c_string(text: &str) -> CString {
    let text = text.split('\0').next().unwrap_or_default();
    CString::new(text).unwrap_or_default()
}

/// Frees `error` and answers its domain, code and message.
///
/// # Safety
/// `error` must be null or an error the caller owns.
unsafe fn take_error(l: &Libraries, error: *mut GError) -> ((u32, c_int), String) {
    // SAFETY: as this function's own.
    unsafe {
        let Some(found) = error.as_ref() else {
            return ((0, 0), "no reason was given".to_owned());
        };
        let read = read_error(found);
        (l.g_error_free)(error);
        read
    }
}

fn read_error(error: &GError) -> ((u32, c_int), String) {
    // SAFETY: a `GError`'s message is a string it owns.
    let message = unsafe { CStr::from_ptr(error.message) };
    (
        (error.domain, error.code),
        message.to_string_lossy().into_owned(),
    )
}

/// # Safety
/// `handler` must take what `signal` gives, with the handle last.
unsafe fn connect(object: Ptr, signal: &CStr, handler: Handler, handle: VisualHandle) {
    // SAFETY: as this function's own.
    unsafe {
        (helper().libraries.g_signal_connect_data)(
            object,
            signal.as_ptr(),
            handler,
            handle as Ptr,
            ptr::null_mut(),
            0,
        );
    }
}

/// Answers a page's request for a resource from its bundle, or refuses it.
unsafe extern "C" fn on_resource(request: Ptr, _data: Ptr) {
    let helper = helper();
    let l = &helper.libraries;
    // SAFETY: `request` lives until it is finished, below, exactly once.
    unsafe {
        let view = (l.webkit_uri_scheme_request_get_web_view)(request);
        let url = (l.webkit_uri_scheme_request_get_uri)(request);
        let url = if url.is_null() {
            String::new()
        } else {
            CStr::from_ptr(url).to_string_lossy().into_owned()
        };
        let asking = helper
            .pages
            .borrow()
            .values()
            .find(|page| page.view == view)
            .cloned();
        let answer = asking.map_or(
            VisualResourceResponse::Blocked("blocked a request of no visual"),
            |page| page.resolver.resolve(&url),
        );
        match answer {
            VisualResourceResponse::Serve {
                mime_type,
                bytes,
                headers,
            } => {
                let body = (l.g_bytes_new)(bytes.as_ptr().cast(), bytes.len());
                let stream = (l.g_memory_input_stream_new_from_bytes)(body);
                (l.g_bytes_unref)(body);
                let response = (l.webkit_uri_scheme_response_new)(stream, bytes.len() as i64);
                (l.g_object_unref)(stream);
                (l.webkit_uri_scheme_response_set_status)(response, 200, ptr::null());
                let mime_type = c_string(&mime_type);
                (l.webkit_uri_scheme_response_set_content_type)(response, mime_type.as_ptr());
                let sent = (l.soup_message_headers_new)(SOUP_RESPONSE_HEADERS);
                for (name, value) in headers {
                    let (name, value) = (c_string(&name), c_string(&value));
                    (l.soup_message_headers_append)(sent, name.as_ptr(), value.as_ptr());
                }
                // Takes the headers.
                (l.webkit_uri_scheme_response_set_http_headers)(response, sent);
                (l.webkit_uri_scheme_request_finish_with_response)(request, response);
                (l.g_object_unref)(response);
            }
            VisualResourceResponse::Blocked(why) => {
                let why = c_string(why);
                let domain = (l.g_quark_from_static_string)(c"shaman-visual".as_ptr());
                let error = (l.g_error_new_literal)(domain, 403, why.as_ptr());
                (l.webkit_uri_scheme_request_finish_error)(request, error);
                (l.g_error_free)(error);
            }
        }
    }
}

unsafe extern "C" fn on_load(_view: Ptr, event: c_int, data: Ptr) {
    let Some(page) = page(data) else {
        return;
    };
    match event {
        WEBKIT_LOAD_STARTED => page.load_failed.set(false),
        WEBKIT_LOAD_FINISHED if !page.load_failed.get() => {
            let helper = helper();
            helper.evaluate(
                &page,
                VisualThemeCss::input_capture_script(page.captures_input.get()),
            );
            helper.tell_once_drawn(&page);
        }
        _ => {}
    }
}

/// The page has drawn itself, or could not say so and is shown all the same, unless it has begun another load since.
unsafe extern "C" fn on_drawn(_view: Ptr, _result: Ptr, load: Ptr) {
    // SAFETY: `tell_once_drawn` made it, for this one call.
    let (handle, load) = unsafe { *Box::from_raw(load.cast::<(VisualHandle, u64)>()) };
    let helper = helper();
    let page = helper.pages.borrow().get(&handle).cloned();
    if page.is_some_and(|page| page.loads.get() == load) {
        helper.tell(handle, &VisualInstanceEvent::Ready);
    }
}

unsafe extern "C" fn on_load_failed(
    _view: Ptr,
    _event: c_int,
    _url: *const c_char,
    error: *mut GError,
    data: Ptr,
) -> c_int {
    let Some(page) = page(data) else {
        return TRUE;
    };
    page.load_failed.set(true);
    let helper = helper();
    let l = &helper.libraries;
    // SAFETY: WebKit owns `error`, which lives for this call, and its quarks are plain numbers.
    let (kind, why, refused) = unsafe {
        let (kind, why) = error.as_ref().map(read_error).unwrap_or_default();
        let refused = [
            (
                (l.webkit_network_error_quark)(),
                WEBKIT_NETWORK_ERROR_CANCELLED,
            ),
            (
                (l.webkit_policy_error_quark)(),
                WEBKIT_POLICY_ERROR_INTERRUPTED,
            ),
        ];
        (kind, why, refused)
    };
    // A load a restart cut short, or a link this refused, leaves the page as it stands.
    if !refused.contains(&kind) {
        helper.fail(page.handle, why);
    }
    TRUE
}

unsafe extern "C" fn on_terminated(_view: Ptr, reason: c_int, data: Ptr) {
    if reason != WEBKIT_WEB_PROCESS_TERMINATED_BY_API
        && let Some(page) = page(data)
    {
        helper().fail(page.handle, "Visual web content process terminated.");
    }
}

/// Ends the pages, and this process with them.
unsafe extern "C" fn on_end(_data: Ptr) -> c_int {
    let helper = helper();
    let pages = helper.pages.take();
    for page in pages.values() {
        helper.end_process(page);
    }
    // SAFETY: ends the process and runs nothing of it.
    unsafe { libc::_exit(0) }
}

/// The page's window went with Rune's.
unsafe extern "C" fn on_destroy(_window: Ptr, data: Ptr) {
    let handle = data as VisualHandle;
    let helper = helper();
    let lost = helper.pages.borrow_mut().remove(&handle);
    if let Some(page) = lost {
        helper.end_process(&page);
        helper.fail(handle, "The visual's window closed.");
    }
}

unsafe extern "C" fn on_policy(_view: Ptr, decision: Ptr, kind: c_int, _data: Ptr) -> c_int {
    if kind == WEBKIT_POLICY_RESPONSE {
        return FALSE;
    }
    let l = &helper().libraries;
    // SAFETY: a decision of any other kind is about a navigation, whose action and address it owns.
    unsafe {
        let action = (l.webkit_navigation_policy_decision_get_navigation_action)(decision);
        let url = (l.webkit_uri_request_get_uri)((l.webkit_navigation_action_get_request)(action));
        // The CSP and the content rules leave a page no frame of its own, so a navigation is the page's.
        let allowed = kind == WEBKIT_POLICY_NAVIGATION
            && !url.is_null()
            && allow_navigation(&CStr::from_ptr(url).to_string_lossy(), true);
        if allowed {
            (l.webkit_policy_decision_use)(decision);
        } else {
            (l.webkit_policy_decision_ignore)(decision);
        }
    }
    TRUE
}

unsafe extern "C" fn on_permission(_view: Ptr, request: Ptr, _data: Ptr) -> c_int {
    // SAFETY: the request is live for this call.
    unsafe { (helper().libraries.webkit_permission_request_deny)(request) };
    TRUE
}

unsafe extern "C" fn on_file_chooser(_view: Ptr, request: Ptr, _data: Ptr) -> c_int {
    // SAFETY: the request is live for this call.
    unsafe { (helper().libraries.webkit_file_chooser_request_cancel)(request) };
    TRUE
}

unsafe extern "C" fn on_download(_context: Ptr, download: Ptr, _data: Ptr) {
    // SAFETY: the download is live for this call.
    unsafe { (helper().libraries.webkit_download_cancel)(download) };
}

/// Handles a signal by doing nothing, in place of WebKit's own answer to it.
unsafe extern "C" fn refuse(_view: Ptr, _asked: Ptr, _data: Ptr) -> c_int {
    TRUE
}

unsafe extern "C" fn refuse_fullscreen(_view: Ptr, _data: Ptr) -> c_int {
    TRUE
}

unsafe extern "C" fn refuse_menu(
    _view: Ptr,
    _menu: Ptr,
    _event: Ptr,
    _hit: Ptr,
    _data: Ptr,
) -> c_int {
    TRUE
}

/// Paints the page's background, in place of the GTK theme's, until the page draws.
unsafe extern "C" fn on_draw(_window: Ptr, cairo: Ptr, data: Ptr) -> c_int {
    if let Some(page) = page(data) {
        let l = &helper().libraries;
        // SAFETY: `cairo` is live for this call.
        unsafe {
            (l.gdk_cairo_set_source_rgba)(cairo, &page.background.get());
            (l.cairo_paint)(cairo);
        }
    }
    FALSE
}

/// Keeps Escape from the page and tells Shaman of it, so a page can never hold the keyboard.
unsafe extern "C" fn on_key(_window: Ptr, event: Ptr, data: Ptr) -> c_int {
    let l = &helper().libraries;
    let (mut key, mut state) = (0, 0);
    // SAFETY: a key press, live for this call.
    unsafe {
        (l.gdk_event_get_keyval)(event, &mut key);
        (l.gdk_event_get_state)(event, &mut state);
    }
    if key != GDK_KEY_ESCAPE || state & GDK_CHORD != 0 {
        return FALSE;
    }
    if let Some(page) = page(data) {
        helper().tell(page.handle, &VisualInstanceEvent::EscapePressed);
    }
    TRUE
}

/// Takes the keyboard for a page clicked in, which no window manager does for a window inside another.
unsafe extern "C" fn on_button(_view: Ptr, event: Ptr, data: Ptr) -> c_int {
    let Some(page) = page(data) else {
        return FALSE;
    };
    let helper = helper();
    let l = &helper.libraries;
    // SAFETY: a button press, live for this call, on a page that is mounted.
    unsafe {
        if !page.focused.get() {
            let time = c_ulong::from((l.gdk_event_get_time)(event));
            // Refused where Rune has just hidden the visual, which then wants no keyboard.
            helper.trapped(|| {
                (l.XSetInputFocus)(helper.xdisplay, page.xid, X_REVERT_TO_PARENT, time);
                (l.XSync)(helper.xdisplay, FALSE);
            });
        }
        (l.gtk_widget_grab_focus)(page.view);
    }
    FALSE
}

/// Hands the wheel to Shaman until the page is deliberately focused, so the transcript scrolls past it.
unsafe extern "C" fn on_scroll(_view: Ptr, event: Ptr, data: Ptr) -> c_int {
    let Some(page) = page(data) else {
        return FALSE;
    };
    if page.captures_input.get() {
        return FALSE;
    }
    let helper = helper();
    let l = &helper.libraries;
    let (mut x, mut y): (c_double, c_double) = (0.0, 0.0);
    let mut direction = 0;
    // SAFETY: a scroll, live for this call.
    unsafe {
        if (l.gdk_event_get_scroll_deltas)(event, &mut x, &mut y) == FALSE
            && (l.gdk_event_get_scroll_direction)(event, &mut direction) != FALSE
        {
            (x, y) = notch(direction);
        }
    }
    if x != 0.0 || y != 0.0 {
        // GDK counts down and right up from zero, and Rune down from it.
        let wheel = VisualInstanceEvent::WheelDelta {
            dx: (-x * POINTS_PER_NOTCH) as f32,
            dy: (-y * POINTS_PER_NOTCH) as f32,
        };
        helper.tell(page.handle, &wheel);
    }
    TRUE
}

/// The whole step a wheel's button takes in a `GdkScrollDirection`.
fn notch(direction: c_uint) -> (c_double, c_double) {
    match direction {
        0 => (0.0, -1.0),
        1 => (0.0, 1.0),
        2 => (-1.0, 0.0),
        3 => (1.0, 0.0),
        _ => (0.0, 0.0),
    }
}

/// Follows which window truly has the keyboard, and hides from GDK the focus X lends the window under the pointer,
/// which GDK would tell the page is its own.
unsafe extern "C" fn on_xevent(xevent: Ptr, _event: Ptr, data: Ptr) -> c_int {
    let helper = helper();
    // SAFETY: GDK hands a filter the `XEvent` it read. One of XInput's is a cookie whose data is of the kind its
    // `evtype` says, and all four kinds read here share a layout.
    unsafe {
        let cookie = &*xevent.cast::<XGenericEventCookie>();
        if cookie.kind != X_GENERIC_EVENT
            || cookie.extension != helper.xinput
            || cookie.data.is_null()
        {
            return GDK_FILTER_CONTINUE;
        }
        match cookie.evtype {
            XI_ENTER | XI_LEAVE => (*cookie.data.cast::<XIEnterEvent>()).focus = FALSE,
            XI_FOCUS_IN | XI_FOCUS_OUT => {
                let detail = (*cookie.data.cast::<XIEnterEvent>()).detail;
                if detail >= XI_NOTIFY_POINTER {
                    return GDK_FILTER_REMOVE;
                }
                if detail != XI_NOTIFY_INFERIOR
                    && let Some(page) = page(data)
                {
                    helper.set_focused(&page, cookie.evtype == XI_FOCUS_IN);
                }
            }
            _ => {}
        }
    }
    GDK_FILTER_CONTINUE
}

unsafe extern "C" fn on_snapshot(view: Ptr, result: Ptr, asked: Ptr) {
    let helper = helper();
    let l = &helper.libraries;
    let mut error = ptr::null_mut();
    // SAFETY: finishes the snapshot `carry_out` began, and takes back what it was asked with.
    let (handle, request_id, result) = unsafe {
        let (handle, request_id) = *Box::from_raw(asked.cast::<(VisualHandle, u64)>());
        let surface = (l.webkit_web_view_get_snapshot_finish)(view, result, &mut error);
        let result = if surface.is_null() {
            Err(take_error(l, error).1)
        } else {
            let mut png = Vec::<u8>::new();
            let status = (l.cairo_surface_write_to_png_stream)(
                surface,
                on_png,
                ptr::from_mut(&mut png).cast(),
            );
            (l.cairo_surface_destroy)(surface);
            if status == 0 {
                Ok(png)
            } else {
                Err(format!("cairo could not write the picture ({status})"))
            }
        };
        (handle, request_id, result)
    };
    helper.tell(
        handle,
        &VisualInstanceEvent::Captured { request_id, result },
    );
}

unsafe extern "C" fn on_png(png: Ptr, data: *const u8, length: c_uint) -> c_int {
    // SAFETY: `png` is the vector `on_snapshot` lends for as long as it writes, and `data` holds `length` bytes.
    unsafe {
        (*png.cast::<Vec<u8>>())
            .extend_from_slice(std::slice::from_raw_parts(data, length as usize));
    }
    0
}
