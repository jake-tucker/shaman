//! Isolated macOS `WKWebView` implementation of [`VisualHost`] (`#1228`).
//!
//! Security & isolation layers enforced on every mounted visual (new or
//! replayed):
//! 1. **Ephemeral storage:** `WKWebsiteDataStore.nonPersistentDataStore()` —
//!    no cookies, caches, or web storage persist or cross between visuals.
//! 2. **In-memory origin only:** `WKURLSchemeHandler` bound to
//!    `shaman-visual-doc` resolves strictly through [`VisualResourceResolver`],
//!    serving only the immutable HTML document and captured bound assets under
//!    `shaman-visual-doc://visual.invalid/` with [`VISUAL_CSP_HEADER`],
//!    `X-Content-Type-Options: nosniff`, and `Referrer-Policy: no-referrer`.
//! 3. **Allowlist content rules (fail-closed):** compiles
//!    [`VISUAL_CONTENT_RULE_LIST_JSON`] via `WKContentRuleListStore` and
//!    refuses to load the document if rule compilation fails.
//! 4. **Strict navigation & UI delegates:** `WKNavigationDelegate` cancels
//!    every navigation and response outside `shaman-visual-doc://visual.invalid/index.html`
//!    (including external URLs, `file://`, subframes, and link clicks), and
//!    `WKUIDelegate` blocks `window.open` popups, JS modal panels, and native
//!    file pickers.
//! 5. **Zero privileged bridge:** registers zero `WKScriptMessageHandler`s and
//!    injects only the frozen, unprivileged `window.shaman = { isPreview: false,
//!    appearance, ready() }` and documented `--shaman-*` CSS custom properties.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::{DynBlock, RcBlock};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSResponder, NSView};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSData, NSDictionary, NSError, NSHTTPURLResponse, NSObject, NSObjectProtocol, NSString, NSURL,
    NSURLRequest,
};
use rune::NativeView;
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::host::{
    VISUAL_CONTENT_RULE_LIST_JSON, VISUAL_DOCUMENT_SCHEME, VISUAL_DOCUMENT_URL,
    VisualResourceResolver, VisualResourceResponse, allow_navigation, allow_navigation_response,
    validate_png_bytes,
};
use super::theme_css::VisualThemeCss;
use crate::os::{
    HostedVisual, VisualHost, VisualHostAvailability, VisualInstanceEvent, VisualMountRequest,
};

#[link(name = "WebKit", kind = "framework")]
unsafe extern "C" {}

/// `WKUserScriptInjectionTimeAtDocumentStart`.
const WK_USER_SCRIPT_AT_DOCUMENT_START: isize = 0;
/// `WKNavigationActionPolicyCancel`.
const WK_NAVIGATION_ACTION_CANCEL: isize = 0;
/// `WKNavigationActionPolicyAllow`.
const WK_NAVIGATION_ACTION_ALLOW: isize = 1;
/// `WKNavigationResponsePolicyCancel`.
const WK_NAVIGATION_RESPONSE_CANCEL: isize = 0;
/// `WKNavigationResponsePolicyAllow`.
const WK_NAVIGATION_RESPONSE_ALLOW: isize = 1;
/// `NSURLErrorCancelled` (ignored when caused by deliberate restart or
/// cancelled external navigation).
const NS_URL_ERROR_CANCELLED: isize = -999;
/// `NSURLErrorResourceUnavailable`.
const NS_URL_ERROR_RESOURCE_UNAVAILABLE: isize = -1008;
/// `NSBitmapImageFileTypePNG` (`NSUInteger`).
const NS_BITMAP_IMAGE_FILE_TYPE_PNG: usize = 4;

/// Identifier under which Shaman's allowlist-only content rule list is compiled
/// in `WKContentRuleListStore`.
const CONTENT_RULE_IDENTIFIER: &str = "ai.shaman.visual.isolation.v1";

/// Minimum interval between macOS VM memory pressure checks.
const MEMORY_PRESSURE_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// `NSViewWidthSizable | NSViewHeightSizable` for keeping `WKWebView` locked to
/// its wrapper view bounds on inline/expanded resize.
const AUTORESIZE_WIDTH_HEIGHT: NSAutoresizingMaskOptions =
    NSAutoresizingMaskOptions::ViewWidthSizable.union(NSAutoresizingMaskOptions::ViewHeightSizable);

struct WebKitClasses {
    web_view: &'static AnyClass,
    configuration: &'static AnyClass,
    data_store: &'static AnyClass,
    user_script: &'static AnyClass,
    content_world: &'static AnyClass,
    rule_list_store: &'static AnyClass,
    snapshot_configuration: Option<&'static AnyClass>,
}

impl WebKitClasses {
    fn resolve() -> Result<Self, String> {
        let get = |name: &'static CStr, label: &str| {
            AnyClass::get(name).ok_or_else(|| format!("WebKit class `{label}` is unavailable"))
        };
        Ok(Self {
            web_view: get(c"WKWebView", "WKWebView")?,
            configuration: get(c"WKWebViewConfiguration", "WKWebViewConfiguration")?,
            data_store: get(c"WKWebsiteDataStore", "WKWebsiteDataStore")?,
            user_script: get(c"WKUserScript", "WKUserScript")?,
            content_world: get(c"WKContentWorld", "WKContentWorld")?,
            rule_list_store: get(c"WKContentRuleListStore", "WKContentRuleListStore")?,
            snapshot_configuration: AnyClass::get(c"WKSnapshotConfiguration"),
        })
    }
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

struct SchemeHandlerIvars {
    resolver: Arc<VisualResourceResolver>,
}

define_class!(
    /// `WKURLSchemeHandler` serving only the visual's immutable captured HTML
    /// document and bound assets from memory under `shaman-visual-doc://visual.invalid/`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShamanVisualSchemeHandler"]
    #[ivars = SchemeHandlerIvars]
    struct SchemeHandler;

    // SAFETY: `SchemeHandler` inherits directly from `NSObject`.
    unsafe impl NSObjectProtocol for SchemeHandler {}

    impl SchemeHandler {
        #[unsafe(method(webView:startURLSchemeTask:))]
        fn start_url_scheme_task(&self, _web_view: *mut AnyObject, task: *mut AnyObject) {
            drop(catch_unwind(AssertUnwindSafe(|| {
                let Some(task) = (unsafe { task.as_ref() }) else {
                    return;
                };
                // SAFETY: `task` conforms to `WKURLSchemeTask` on the main thread.
                let request_obj: *mut AnyObject = unsafe { msg_send![task, request] };
                let url_obj: *mut AnyObject = match unsafe { request_obj.as_ref() } {
                    Some(req) => unsafe { msg_send![req, URL] },
                    None => ptr::null_mut(),
                };
                let url_string = unsafe { read_url_string(url_obj) };
                match self.ivars().resolver.resolve(&url_string) {
                    VisualResourceResponse::Serve { bytes, headers, .. } => {
                        let ns_url = NSString::from_str(&url_string);
                        let Some(parsed_url) = NSURL::URLWithString(&ns_url) else {
                            fail_scheme_task(task);
                            return;
                        };
                        let keys: Vec<Retained<NSString>> = headers
                            .iter()
                            .map(|(k, _)| NSString::from_str(k))
                            .collect();
                        let values: Vec<Retained<NSString>> = headers
                            .iter()
                            .map(|(_, v)| NSString::from_str(v))
                            .collect();
                        let key_refs: Vec<&NSString> = keys.iter().map(|s| &**s).collect();
                        let val_refs: Vec<&NSString> = values.iter().map(|s| &**s).collect();
                        let header_dict = NSDictionary::from_slices(&key_refs, &val_refs);
                        let http_ver = NSString::from_str("HTTP/1.1");
                        let Some(response) =
                            NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
                                NSHTTPURLResponse::alloc(),
                                &parsed_url,
                                200,
                                Some(&http_ver),
                                Some(&header_dict),
                            )
                        else {
                            fail_scheme_task(task);
                            return;
                        };
                        let data = NSData::with_bytes(&bytes);
                        // SAFETY: delivering synchronous response, body, and completion to
                        // `WKURLSchemeTask` on the main thread.
                        unsafe {
                            let _: () = msg_send![task, didReceiveResponse: &*response];
                            let _: () = msg_send![task, didReceiveData: &*data];
                            let _: () = msg_send![task, didFinish];
                        }
                    }
                    VisualResourceResponse::Blocked(_) => {
                        fail_scheme_task(task);
                    }
                }
            })));
        }

        #[unsafe(method(webView:stopURLSchemeTask:))]
        fn stop_url_scheme_task(&self, _web_view: *mut AnyObject, _task: *mut AnyObject) {
            // Every task resolves synchronously inside `startURLSchemeTask:`.
        }
    }
);

struct NavigationDelegateIvars {
    sink: Arc<SharedEventSink>,
}

define_class!(
    /// `WKNavigationDelegate` enforcing strict same-document navigation policy
    /// and forwarding load completion / failure events back to Rune.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShamanVisualNavigationDelegate"]
    #[ivars = NavigationDelegateIvars]
    struct NavigationDelegate;

    // SAFETY: `NavigationDelegate` inherits directly from `NSObject`.
    unsafe impl NSObjectProtocol for NavigationDelegate {}

    impl NavigationDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_navigation_action(
            &self,
            _web_view: *mut AnyObject,
            action: *mut AnyObject,
            decision_handler: &DynBlock<dyn Fn(isize)>,
        ) {
            let allow = catch_unwind(AssertUnwindSafe(|| {
                let Some(action) = (unsafe { action.as_ref() }) else {
                    return false;
                };
                // SAFETY: `WKNavigationAction` properties on the main thread.
                unsafe {
                    let target_frame: *mut AnyObject = msg_send![action, targetFrame];
                    let is_main_frame = match target_frame.as_ref() {
                        Some(frame) => {
                            let main: Bool = msg_send![frame, isMainFrame];
                            main.as_bool()
                        }
                        None => false,
                    };
                    let request: *mut AnyObject = msg_send![action, request];
                    let url_obj: *mut AnyObject = match request.as_ref() {
                        Some(req) => msg_send![req, URL],
                        None => ptr::null_mut(),
                    };
                    let url = read_url_string(url_obj);
                    allow_navigation(&url, is_main_frame)
                }
            }))
            .unwrap_or(false);
            decision_handler.call((if allow {
                WK_NAVIGATION_ACTION_ALLOW
            } else {
                WK_NAVIGATION_ACTION_CANCEL
            },));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_navigation_response(
            &self,
            _web_view: *mut AnyObject,
            navigation_response: *mut AnyObject,
            decision_handler: &DynBlock<dyn Fn(isize)>,
        ) {
            let allow = catch_unwind(AssertUnwindSafe(|| {
                let Some(nav_resp) = (unsafe { navigation_response.as_ref() }) else {
                    return false;
                };
                // SAFETY: `WKNavigationResponse` properties on the main thread.
                unsafe {
                    let is_main: Bool = msg_send![nav_resp, isForMainFrame];
                    let response: *mut AnyObject = msg_send![nav_resp, response];
                    let url_obj: *mut AnyObject = match response.as_ref() {
                        Some(resp) => msg_send![resp, URL],
                        None => ptr::null_mut(),
                    };
                    let url = read_url_string(url_obj);
                    allow_navigation_response(&url, is_main.as_bool())
                }
            }))
            .unwrap_or(false);
            decision_handler.call((if allow {
                WK_NAVIGATION_RESPONSE_ALLOW
            } else {
                WK_NAVIGATION_RESPONSE_CANCEL
            },));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish_navigation(&self, _web_view: *mut AnyObject, _navigation: *mut AnyObject) {
            drop(catch_unwind(AssertUnwindSafe(|| {
                self.ivars().sink.push(VisualInstanceEvent::Ready);
            })));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional_navigation(
            &self,
            _web_view: *mut AnyObject,
            _navigation: *mut AnyObject,
            error: *mut NSError,
        ) {
            drop(catch_unwind(AssertUnwindSafe(|| {
                if let Some(reason) = real_navigation_error(error) {
                    self.ivars().sink.push(VisualInstanceEvent::Failed(reason));
                }
            })));
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail_navigation(
            &self,
            _web_view: *mut AnyObject,
            _navigation: *mut AnyObject,
            error: *mut NSError,
        ) {
            drop(catch_unwind(AssertUnwindSafe(|| {
                if let Some(reason) = real_navigation_error(error) {
                    self.ivars().sink.push(VisualInstanceEvent::Failed(reason));
                }
            })));
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn web_content_process_did_terminate(&self, _web_view: *mut AnyObject) {
            drop(catch_unwind(AssertUnwindSafe(|| {
                self.ivars().sink.push(VisualInstanceEvent::Failed(
                    "Visual web content process terminated.".to_owned(),
                ));
            })));
        }
    }
);

define_class!(
    /// `WKUIDelegate` denying popup windows, blocking JavaScript modal panels,
    /// and native filesystem open panels from untrusted visual pages.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShamanVisualUIDelegate"]
    #[ivars = ()]
    struct UiDelegate;

    // SAFETY: `UiDelegate` inherits directly from `NSObject`.
    unsafe impl NSObjectProtocol for UiDelegate {}

    impl UiDelegate {
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web_view: *mut AnyObject,
            _configuration: *mut AnyObject,
            _navigation_action: *mut AnyObject,
            _window_features: *mut AnyObject,
        ) -> *mut AnyObject {
            ptr::null_mut()
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn run_alert_panel(
            &self,
            _web_view: *mut AnyObject,
            _message: *mut AnyObject,
            _frame: *mut AnyObject,
            completion_handler: &DynBlock<dyn Fn()>,
        ) {
            completion_handler.call(());
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn run_confirm_panel(
            &self,
            _web_view: *mut AnyObject,
            _message: *mut AnyObject,
            _frame: *mut AnyObject,
            completion_handler: &DynBlock<dyn Fn(Bool)>,
        ) {
            completion_handler.call((Bool::NO,));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn run_text_input_panel(
            &self,
            _web_view: *mut AnyObject,
            _prompt: *mut AnyObject,
            _default_text: *mut AnyObject,
            _frame: *mut AnyObject,
            completion_handler: &DynBlock<dyn Fn(*mut AnyObject)>,
        ) {
            completion_handler.call((ptr::null_mut(),));
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn run_open_panel(
            &self,
            _web_view: *mut AnyObject,
            _parameters: *mut AnyObject,
            _frame: *mut AnyObject,
            completion_handler: &DynBlock<dyn Fn(*mut AnyObject)>,
        ) {
            completion_handler.call((ptr::null_mut(),));
        }
    }
);

struct KeyCaptureIvars {
    sink: Arc<SharedEventSink>,
    input_capture: Cell<bool>,
}

define_class!(
    /// Lightweight `NSView` wrapper between Rune's container view and `WKWebView`
    /// that intercepts bare `Escape` (`cancelOperation:`) on the AppKit responder
    /// chain so Escape releases inline visual focus or closes the expanded viewer,
    /// and holds the synchronous `input_capture` flag consulted by our `WKWebView`
    /// subclass's `scrollWheel:` override.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "ShamanVisualKeyCaptureView"]
    #[ivars = KeyCaptureIvars]
    struct KeyCaptureView;

    impl KeyCaptureView {
        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: *mut AnyObject) {
            drop(catch_unwind(AssertUnwindSafe(|| {
                self.ivars().sink.push(VisualInstanceEvent::EscapePressed);
            })));
        }
    }
);

/// Dynamically registers (once per process) a `WKWebView` subclass whose
/// `scrollWheel:` override forwards scroll events directly to the parent
/// AppKit responder chain (Rune's transcript scroller) while unfocused
/// (`!input_capture`), keeping hover, clicks, and drag immediate.
fn visual_web_view_class(superclass: &'static AnyClass) -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        if let Some(existing) = AnyClass::get(c"ShamanVisualWKWebView") {
            return existing;
        }
        let mut builder = ClassBuilder::new(c"ShamanVisualWKWebView", superclass)
            .expect("ShamanVisualWKWebView class registration");

        unsafe extern "C-unwind" fn scroll_wheel(
            this: &AnyObject,
            _cmd: Sel,
            event: *mut AnyObject,
        ) {
            drop(catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `this` is a live `ShamanVisualWKWebView` (`NSView`) on the main thread.
                let superview: *mut AnyObject = unsafe { msg_send![this, superview] };
                let capture = unsafe { superview.as_ref() }
                    .and_then(|sv| sv.downcast_ref::<KeyCaptureView>())
                    .is_some_and(|wrapper| wrapper.ivars().input_capture.get());
                if capture {
                    if let Some(wk_cls) = AnyClass::get(c"WKWebView") {
                        // SAFETY: `this` inherits directly from `WKWebView`.
                        unsafe {
                            let _: () = msg_send![super(this, wk_cls), scrollWheel: event];
                        }
                    }
                } else {
                    // Prioritize transcript scrolling while unfocused: pass the wheel event
                    // up the responder chain to Rune's content view instead of letting
                    // `WKWebView` consume it.
                    // SAFETY: main-thread `NSResponder` / `NSView` message send.
                    unsafe {
                        let next: *mut AnyObject = msg_send![this, nextResponder];
                        if let Some(next_ref) = next.as_ref() {
                            let _: () = msg_send![next_ref, scrollWheel: event];
                        } else if let Some(sv_ref) = superview.as_ref() {
                            let _: () = msg_send![sv_ref, scrollWheel: event];
                        }
                    }
                }
            })));
        }

        // SAFETY: `scrollWheel:` matches `-[NSResponder scrollWheel:(NSEvent *)]` (`v@:@`).
        unsafe {
            builder.add_method(
                sel!(scrollWheel:),
                scroll_wheel as unsafe extern "C-unwind" fn(_, _, _),
            );
        }
        builder.register()
    })
}

/// Reads `NSURL.absoluteString` as a Rust `String`, returning an empty string
/// for null pointers.
///
/// # Safety
/// `url_obj` must be null or a live `NSURL` on the main thread.
unsafe fn read_url_string(url_obj: *mut AnyObject) -> String {
    let Some(url_ref) = (unsafe { url_obj.as_ref() }) else {
        return String::new();
    };
    let abs: Option<Retained<NSString>> = unsafe { msg_send![url_ref, absoluteString] };
    abs.map(|s| s.to_string()).unwrap_or_default()
}

fn fail_scheme_task(task: &AnyObject) {
    let domain = NSString::from_str("ai.shaman.visual.isolation");
    // SAFETY: `NSError` with `userInfo = None` and live `WKURLSchemeTask` on main thread.
    unsafe {
        let error = NSError::errorWithDomain_code_userInfo(
            &domain,
            NS_URL_ERROR_RESOURCE_UNAVAILABLE,
            None,
        );
        let _: () = msg_send![task, didFailWithError: &*error];
    }
}

fn real_navigation_error(error: *mut NSError) -> Option<String> {
    // SAFETY: `error` is either null or a live `NSError` supplied by WebKit.
    let err = unsafe { error.as_ref() }?;
    if err.code() == NS_URL_ERROR_CANCELLED {
        return None;
    }
    Some(err.localizedDescription().to_string())
}

fn install_bootstrap_user_script(
    classes: &WebKitClasses,
    user_content_controller: &AnyObject,
    theme: &VisualThemeCss,
) -> Result<(), String> {
    let source = NSString::from_str(&theme.bootstrap_script());
    // SAFETY: main-thread `WKContentWorld` / `WKUserScript` / `WKUserContentController` calls.
    unsafe {
        let page_world: Option<Retained<AnyObject>> = msg_send![classes.content_world, pageWorld];
        let page_world = page_world.ok_or_else(|| "WKContentWorld.pageWorld was nil".to_owned())?;
        let alloc: Allocated<AnyObject> = msg_send![classes.user_script, alloc];
        let script: Option<Retained<AnyObject>> = msg_send![
            alloc,
            initWithSource: &*source,
            injectionTime: WK_USER_SCRIPT_AT_DOCUMENT_START,
            forMainFrameOnly: true,
            inContentWorld: &*page_world
        ];
        let script = script.ok_or_else(|| "WKUserScript initialization failed".to_owned())?;
        let _: () = msg_send![user_content_controller, removeAllUserScripts];
        let _: () = msg_send![user_content_controller, addUserScript: &*script];
    }
    Ok(())
}

fn load_visual_document(web_view: &AnyObject) -> bool {
    let url_str = NSString::from_str(VISUAL_DOCUMENT_URL);
    let Some(url) = NSURL::URLWithString(&url_str) else {
        return false;
    };
    let request = NSURLRequest::requestWithURL(&url);
    // SAFETY: `web_view` is a live `WKWebView` on the main thread.
    unsafe {
        let _: *mut AnyObject = msg_send![web_view, loadRequest: &*request];
    }
    true
}

fn push_input_capture_js(web_view: &AnyObject, capture: bool) {
    let Ok(classes) = WebKitClasses::resolve() else {
        return;
    };
    let script = NSString::from_str(VisualThemeCss::input_capture_script(capture));
    // SAFETY: main-thread JS evaluation in `WKContentWorld.pageWorld` updating wheel capture.
    unsafe {
        let page_world: Option<Retained<AnyObject>> = msg_send![classes.content_world, pageWorld];
        if let Some(page_world) = page_world {
            let _: () = msg_send![
                web_view,
                evaluateJavaScript: &*script,
                inFrame: ptr::null::<AnyObject>(),
                inContentWorld: &*page_world,
                completionHandler: ptr::null::<AnyObject>()
            ];
        }
    }
}

fn query_macos_memory_pressure() -> bool {
    let mut level: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: read-only `sysctlbyname` query for macOS VM pressure level (1 normal, 2 warn, 4 critical).
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&raw mut level).cast(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    rc == 0 && level >= 2
}

/// Encodes an AppKit `NSImage` returned by `WKWebView::takeSnapshotWithConfiguration:`
/// into lossless PNG bytes using `NSBitmapImageRep`.
fn nsimage_to_png(image: &AnyObject) -> Result<Vec<u8>, String> {
    let bitmap_cls = AnyClass::get(c"NSBitmapImageRep")
        .ok_or_else(|| "AppKit NSBitmapImageRep class is unavailable.".to_owned())?;
    // SAFETY: `image` is a live `NSImage` on the AppKit main thread; `TIFFRepresentation` ->
    // `NSBitmapImageRep::imageRepWithData:` -> `representationUsingType:properties:` produces
    // PNG bytes at the snapshot's backing resolution without mutating the web view.
    let png_data: Option<Retained<NSData>> = unsafe {
        let tiff: Option<Retained<NSData>> = msg_send![image, TIFFRepresentation];
        let tiff = tiff.ok_or_else(|| "Snapshot image had no TIFF representation.".to_owned())?;
        let bitmap_rep: Option<Retained<AnyObject>> =
            msg_send![bitmap_cls, imageRepWithData: &*tiff];
        let bitmap_rep = bitmap_rep
            .ok_or_else(|| "Could not construct NSBitmapImageRep from snapshot.".to_owned())?;
        let properties: Retained<NSDictionary<NSString, NSString>> = NSDictionary::new();
        msg_send![
            &*bitmap_rep,
            representationUsingType: NS_BITMAP_IMAGE_FILE_TYPE_PNG,
            properties: &*properties
        ]
    };
    let png_data =
        png_data.ok_or_else(|| "Could not encode WKWebView snapshot as PNG.".to_owned())?;
    let bytes = png_data.to_vec();
    validate_png_bytes(&bytes)?;
    Ok(bytes)
}

/// Live isolated `WKWebView` attached to one Rune [`NativeView`] container.
struct MacOsHostedVisual {
    wrapper: Retained<KeyCaptureView>,
    web_view: Retained<AnyObject>,
    user_content_controller: Retained<AnyObject>,
    // Retained for the lifetime of `web_view`, whose delegate properties are weak.
    _scheme_handler: Retained<SchemeHandler>,
    _navigation_delegate: Retained<NavigationDelegate>,
    _ui_delegate: Retained<UiDelegate>,
    sink: Arc<SharedEventSink>,
    alive: Arc<AtomicBool>,
    rules_installed: Arc<AtomicBool>,
    revealed: bool,
    suspended: bool,
    input_capture: bool,
}

impl HostedVisual for MacOsHostedVisual {
    fn poll_events(&mut self) -> Vec<VisualInstanceEvent> {
        let events = self.sink.drain();
        if MainThreadMarker::new().is_some()
            && events
                .iter()
                .any(|ev| matches!(ev, VisualInstanceEvent::Ready))
        {
            push_input_capture_js(&self.web_view, self.input_capture);
        }
        events
    }

    fn set_revealed(&mut self, revealed: bool) {
        self.revealed = revealed;
        if MainThreadMarker::new().is_none() {
            return;
        }
        let hidden = !(revealed && !self.suspended);
        // SAFETY: `web_view` is a live `WKWebView` (`NSView`) on the AppKit main thread.
        unsafe {
            let _: () = msg_send![&*self.web_view, setHidden: hidden];
        }
    }

    fn set_suspended(&mut self, suspended: bool) {
        if self.suspended == suspended {
            return;
        }
        self.suspended = suspended;
        if MainThreadMarker::new().is_none() {
            return;
        }
        let hidden = !(self.revealed && !suspended);
        // SAFETY: `web_view` is a live `WKWebView` on the AppKit main thread; checks selector
        // availability before calling macOS 12+ media suspension API.
        unsafe {
            let _: () = msg_send![&*self.web_view, setHidden: hidden];
            let responds: Bool = msg_send![
                &*self.web_view,
                respondsToSelector: sel!(setAllMediaPlaybackSuspended:completionHandler:)
            ];
            if responds.as_bool() {
                let _: () = msg_send![
                    &*self.web_view,
                    setAllMediaPlaybackSuspended: suspended,
                    completionHandler: ptr::null::<AnyObject>()
                ];
            }
        }
    }

    fn set_input_capture(&mut self, capture: bool) {
        if self.input_capture == capture {
            return;
        }
        self.input_capture = capture;
        if MainThreadMarker::new().is_some() {
            self.wrapper.ivars().input_capture.set(capture);
            push_input_capture_js(&self.web_view, capture);
        }
    }

    fn apply_theme(&mut self, theme: &VisualThemeCss) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        if let Ok(classes) = WebKitClasses::resolve() {
            let _ = install_bootstrap_user_script(&classes, &self.user_content_controller, theme);
            let script = NSString::from_str(&theme.live_update_script());
            // SAFETY: main-thread JavaScript evaluation in `WKContentWorld.pageWorld` to update
            // `:root` CSS variables without reloading or discarding interaction state.
            unsafe {
                let page_world: Option<Retained<AnyObject>> =
                    msg_send![classes.content_world, pageWorld];
                if let Some(page_world) = page_world {
                    let _: () = msg_send![
                        &*self.web_view,
                        evaluateJavaScript: &*script,
                        inFrame: ptr::null::<AnyObject>(),
                        inContentWorld: &*page_world,
                        completionHandler: ptr::null::<AnyObject>()
                    ];
                }
            }
        }
    }

    fn restart(&mut self, theme: &VisualThemeCss) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        self.set_revealed(false);
        if let Ok(classes) = WebKitClasses::resolve() {
            let _ = install_bootstrap_user_script(&classes, &self.user_content_controller, theme);
        }
        if self.rules_installed.load(Ordering::Acquire) {
            let _ = load_visual_document(&self.web_view);
        }
    }

    fn capture_png(&mut self, request_id: u64) -> Result<(), String> {
        if MainThreadMarker::new().is_none() {
            return Err("Interactive visual capture requires the macOS main thread.".to_owned());
        }
        if self.suspended || !self.revealed {
            return Err("The live visual is not currently visible to capture.".to_owned());
        }
        let classes = WebKitClasses::resolve()?;
        let config_cls = classes.snapshot_configuration.ok_or_else(|| {
            "WebKit WKSnapshotConfiguration is unavailable on this host.".to_owned()
        })?;
        // SAFETY: main-thread selector check and `WKSnapshotConfiguration` creation.
        // Leaving `rect` at its default (`CGRectNull`) captures the exact visible viewport
        // of the `WKWebView` without any surrounding Shaman chrome.
        let config: Retained<AnyObject> = unsafe {
            let responds: Bool = msg_send![
                &*self.web_view,
                respondsToSelector: sel!(takeSnapshotWithConfiguration:completionHandler:)
            ];
            if !responds.as_bool() {
                return Err("WKWebView live snapshot API is unavailable on this host.".to_owned());
            }
            let config: Option<Retained<AnyObject>> = msg_send![config_cls, new];
            let config = config
                .ok_or_else(|| "WKSnapshotConfiguration initialization failed.".to_owned())?;
            let responds_after: Bool =
                msg_send![&*config, respondsToSelector: sel!(setAfterScreenUpdates:)];
            if responds_after.as_bool() {
                let _: () = msg_send![&*config, setAfterScreenUpdates: true];
            }
            config
        };

        let sink = Arc::clone(&self.sink);
        let alive = Arc::clone(&self.alive);
        let completion = RcBlock::new(move |image: *mut AnyObject, error: *mut NSError| {
            drop(catch_unwind(AssertUnwindSafe(|| {
                if !alive.load(Ordering::Acquire) {
                    return;
                }
                let result = if !error.is_null() {
                    // SAFETY: `error` is a non-null `NSError` supplied by WebKit on the main thread.
                    let detail = unsafe { error.as_ref() }
                        .map(|e| e.localizedDescription().to_string())
                        .unwrap_or_else(|| "WKWebView snapshot failed.".to_owned());
                    Err(detail)
                } else if let Some(image_ref) = unsafe { image.as_ref() } {
                    nsimage_to_png(image_ref)
                } else {
                    Err("WKWebView returned an empty snapshot.".to_owned())
                };
                sink.push(VisualInstanceEvent::Captured { request_id, result });
            })));
        });

        // SAFETY: main-thread `WKWebView::takeSnapshotWithConfiguration:completionHandler:` call
        // matching `(WKSnapshotConfiguration *, void (^)(NSImage *, NSError *))`.
        unsafe {
            let _: () = msg_send![
                &*self.web_view,
                takeSnapshotWithConfiguration: &*config,
                completionHandler: &*completion
            ];
        }
        Ok(())
    }
}

impl Drop for MacOsHostedVisual {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if MainThreadMarker::new().is_some() {
            // SAFETY: tearing down our retained `WKWebView` and detaching weak delegates on the
            // AppKit main thread before dropping the delegate objects.
            unsafe {
                let _: () = msg_send![&*self.web_view, stopLoading];
                let _: () = msg_send![
                    &*self.web_view,
                    setNavigationDelegate: ptr::null::<AnyObject>()
                ];
                let _: () = msg_send![&*self.web_view, setUIDelegate: ptr::null::<AnyObject>()];
                let _: () = msg_send![&*self.user_content_controller, removeAllUserScripts];
                let _: () = msg_send![&*self.user_content_controller, removeAllContentRuleLists];
                let _: () = msg_send![&*self.web_view, removeFromSuperview];
                self.wrapper.removeFromSuperview();
            }
        }
    }
}

/// macOS [`VisualHost`] backed by isolated `WKWebView` instances embedded inside
/// Rune's [`NativeView`] slots.
pub(crate) struct MacOsVisualHost {
    last_memory_check: Option<Instant>,
}

impl MacOsVisualHost {
    pub(crate) fn new() -> Self {
        Self {
            last_memory_check: None,
        }
    }

    /// Mounts directly into `slot`'s AppKit container `NSView`, used both by
    /// [`VisualHost::mount`] and by macOS native `WKWebView` verification tests.
    fn mount_inner(
        &mut self,
        slot: &NativeView,
        request: VisualMountRequest,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<MacOsHostedVisual, String> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Err("Interactive visuals require the macOS main thread.".to_owned());
        };
        let classes = WebKitClasses::resolve()?;
        let container_ptr = match slot.window_handle() {
            Ok(handle) => match handle.as_raw() {
                RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr().cast::<NSView>(),
                _ => {
                    return Err(
                        "macOS visual host requires an AppKit native view handle.".to_owned()
                    );
                }
            },
            Err(_) => {
                return Err(
                    "Native view container is unavailable for interactive visual.".to_owned(),
                );
            }
        };

        let sink = SharedEventSink::new(wake);
        let resolver = Arc::new(VisualResourceResolver::new(&request.bundle));

        // SAFETY: `mtm` proves we are on the AppKit main thread; each Obj-C object is retained
        // through `Retained` and released on drop.
        let (
            scheme_handler,
            navigation_delegate,
            ui_delegate,
            user_content_controller,
            rule_store,
            wrapper,
            web_view,
        ) = unsafe {
            let scheme_handler: Retained<SchemeHandler> = msg_send![
                super(
                    mtm.alloc::<SchemeHandler>()
                        .set_ivars(SchemeHandlerIvars { resolver })
                ),
                init
            ];
            let navigation_delegate: Retained<NavigationDelegate> = msg_send![
                super(
                    mtm.alloc::<NavigationDelegate>()
                        .set_ivars(NavigationDelegateIvars {
                            sink: Arc::clone(&sink),
                        })
                ),
                init
            ];
            let ui_delegate: Retained<UiDelegate> =
                msg_send![super(mtm.alloc::<UiDelegate>().set_ivars(())), init];

            let config: Option<Retained<AnyObject>> = msg_send![classes.configuration, new];
            let config =
                config.ok_or_else(|| "WKWebViewConfiguration initialization failed.".to_owned())?;

            let data_store: Option<Retained<AnyObject>> =
                msg_send![classes.data_store, nonPersistentDataStore];
            let data_store = data_store
                .ok_or_else(|| "WKWebsiteDataStore.nonPersistentDataStore was nil.".to_owned())?;
            let _: () = msg_send![&*config, setWebsiteDataStore: &*data_store];

            let user_content_controller: Option<Retained<AnyObject>> =
                msg_send![&*config, userContentController];
            let user_content_controller = user_content_controller.ok_or_else(|| {
                "WKWebViewConfiguration.userContentController was nil.".to_owned()
            })?;

            // Zero WKScriptMessageHandlers are registered: no privileged JS bridge exists.
            install_bootstrap_user_script(&classes, &user_content_controller, &request.theme)?;

            let scheme_ns = NSString::from_str(VISUAL_DOCUMENT_SCHEME);
            let _: () = msg_send![
                &*config,
                setURLSchemeHandler: &*scheme_handler,
                forURLScheme: &*scheme_ns
            ];

            let prefs: Option<Retained<AnyObject>> = msg_send![&*config, preferences];
            if let Some(prefs) = prefs {
                let _: () = msg_send![&*prefs, setJavaScriptCanOpenWindowsAutomatically: false];
                let _: () = msg_send![&*prefs, setFraudulentWebsiteWarningEnabled: false];
            }

            let rule_store: Option<Retained<AnyObject>> =
                msg_send![classes.rule_list_store, defaultStore];
            let rule_store = rule_store
                .ok_or_else(|| "WKContentRuleListStore.defaultStore was unavailable.".to_owned())?;

            let container: &NSView = &*container_ptr;
            let container_bounds = container.bounds();
            let frame = if container_bounds.size.width > 0.0 && container_bounds.size.height > 0.0 {
                container_bounds
            } else {
                CGRect {
                    origin: CGPoint { x: 0.0, y: 0.0 },
                    size: CGSize {
                        width: f64::from(request.initial_size[0].max(240.0)),
                        height: f64::from(request.initial_size[1].max(120.0)),
                    },
                }
            };

            let wrapper: Retained<KeyCaptureView> = msg_send![
                super(
                    mtm.alloc::<KeyCaptureView>()
                        .set_ivars(KeyCaptureIvars {
                            sink: Arc::clone(&sink),
                            input_capture: Cell::new(false),
                        })
                ),
                initWithFrame: frame
            ];
            wrapper.setAutoresizingMask(AUTORESIZE_WIDTH_HEIGHT);

            let web_view_cls = visual_web_view_class(classes.web_view);
            let alloc: Allocated<AnyObject> = msg_send![web_view_cls, alloc];
            let web_view: Option<Retained<AnyObject>> =
                msg_send![alloc, initWithFrame: wrapper.bounds(), configuration: &*config];
            let web_view = web_view.ok_or_else(|| "WKWebView initialization failed.".to_owned())?;

            // Keep the WKWebView hidden while loading so the stored still remains visible beneath
            // Rune's overlay host until `didFinishNavigation:` fires and `set_revealed(true)` runs.
            let _: () = msg_send![&*web_view, setHidden: true];
            let _: () = msg_send![&*web_view, setAutoresizingMask: AUTORESIZE_WIDTH_HEIGHT];
            let _: () = msg_send![&*web_view, setNavigationDelegate: &*navigation_delegate];
            let _: () = msg_send![&*web_view, setUIDelegate: &*ui_delegate];

            // Attach the WKWebView inside our Escape-capturing wrapper, and attach the wrapper
            // into Rune's ContainerView; ContainerView::didAddSubview automatically keeps the
            // wrapper's bounds synchronized with Rune layout & clipping (including expand/collapse).
            let _: () = msg_send![&*wrapper, addSubview: &*web_view];
            let _: () = msg_send![container, addSubview: &*wrapper];

            (
                scheme_handler,
                navigation_delegate,
                ui_delegate,
                user_content_controller,
                rule_store,
                wrapper,
                web_view,
            )
        };

        let alive = Arc::new(AtomicBool::new(true));
        let rules_installed = Arc::new(AtomicBool::new(false));

        // Fail-closed rule installation: HTML is only loaded after WebKit compiles and
        // attaches the allowlist content rule list.
        let pending_state = RefCell::new(Some((
            Retained::clone(&web_view),
            Retained::clone(&user_content_controller),
            Arc::clone(&sink),
            Arc::clone(&alive),
            Arc::clone(&rules_installed),
        )));
        let completion = RcBlock::new(move |rule_list: *mut AnyObject, error: *mut NSError| {
            drop(catch_unwind(AssertUnwindSafe(|| {
                let Some((wv, ucc, sink, alive, rules_installed)) =
                    pending_state.borrow_mut().take()
                else {
                    return;
                };
                if !alive.load(Ordering::Acquire) {
                    return;
                }
                if !error.is_null() || rule_list.is_null() {
                    // SAFETY: `error` is either null or a live `NSError` supplied by
                    // WebKit on the main thread.
                    let detail = unsafe { error.as_ref() }
                        .map(|e| e.localizedDescription().to_string())
                        .unwrap_or_else(|| "Could not compile WebKit isolation rules.".to_owned());
                    sink.push(VisualInstanceEvent::Failed(detail));
                    return;
                }
                // SAFETY: `ucc` is our retained `WKUserContentController` and `rule_list`
                // is a non-null `WKContentRuleList` returned by WebKit on the main thread.
                unsafe {
                    let _: () = msg_send![&*ucc, addContentRuleList: rule_list];
                }
                rules_installed.store(true, Ordering::Release);
                if !load_visual_document(&wv) {
                    sink.push(VisualInstanceEvent::Failed(
                        "Could not construct isolated visual request URL.".to_owned(),
                    ));
                }
            })));
        });

        let rule_id = NSString::from_str(CONTENT_RULE_IDENTIFIER);
        let rule_json = NSString::from_str(VISUAL_CONTENT_RULE_LIST_JSON);
        // SAFETY: `rule_store` is a live `WKContentRuleListStore` on the main thread and
        // `completion` matches its `(WKContentRuleList *, NSError *)` block ABI.
        unsafe {
            let _: () = msg_send![
                &*rule_store,
                compileContentRuleListForIdentifier: &*rule_id,
                encodedContentRuleList: &*rule_json,
                completionHandler: &*completion
            ];
        }

        Ok(MacOsHostedVisual {
            wrapper,
            web_view,
            user_content_controller,
            _scheme_handler: scheme_handler,
            _navigation_delegate: navigation_delegate,
            _ui_delegate: ui_delegate,
            sink,
            alive,
            rules_installed,
            revealed: false,
            suspended: false,
            input_capture: false,
        })
    }
}

impl VisualHost for MacOsVisualHost {
    fn availability(&self) -> VisualHostAvailability {
        if MainThreadMarker::new().is_none() {
            return VisualHostAvailability::Unavailable(
                "Interactive visuals require the macOS main thread.".to_owned(),
            );
        }
        match WebKitClasses::resolve() {
            Ok(_) => VisualHostAvailability::Available,
            Err(reason) => VisualHostAvailability::Unavailable(reason),
        }
    }

    fn supports_live_capture(&self) -> bool {
        if MainThreadMarker::new().is_none() {
            return false;
        }
        WebKitClasses::resolve().is_ok_and(|classes| classes.snapshot_configuration.is_some())
    }

    fn ready_to_mount(&self, slot: &NativeView) -> bool {
        slot.in_window()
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
        query_macos_memory_pressure()
    }
}

#[cfg(debug_assertions)]
fn pump_run_loop(seconds: f64) {
    let Some(run_loop_cls) = AnyClass::get(c"NSRunLoop") else {
        return;
    };
    let Some(date_cls) = AnyClass::get(c"NSDate") else {
        return;
    };
    // SAFETY: pumps the current thread's `NSRunLoop` for `seconds`.
    unsafe {
        let run_loop: Option<Retained<AnyObject>> = msg_send![run_loop_cls, currentRunLoop];
        let date: Option<Retained<AnyObject>> =
            msg_send![date_cls, dateWithTimeIntervalSinceNow: seconds];
        if let (Some(run_loop), Some(date)) = (run_loop, date) {
            let _: () = msg_send![&*run_loop, runUntilDate: &*date];
        }
    }
}

#[cfg(debug_assertions)]
fn eval_js_string(web_view: &AnyObject, script: &str) -> Result<String, String> {
    let classes = WebKitClasses::resolve()?;
    let done: Arc<Mutex<Option<Result<String, String>>>> = Arc::new(Mutex::new(None));
    let done_c = Arc::clone(&done);
    let completion = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
        let outcome = if let Some(err) = unsafe { error.as_ref() } {
            Err(err.localizedDescription().to_string())
        } else if let Some(val) = unsafe { value.as_ref() } {
            let desc: Option<Retained<NSString>> = unsafe { msg_send![val, description] };
            Ok(desc.map(|s| s.to_string()).unwrap_or_default())
        } else {
            Ok(String::new())
        };
        if let Ok(mut guard) = done_c.lock() {
            *guard = Some(outcome);
        }
    });
    let js = NSString::from_str(script);
    // SAFETY: main-thread `WKWebView` JS evaluation in `WKContentWorld.pageWorld`.
    unsafe {
        let page_world: Option<Retained<AnyObject>> = msg_send![classes.content_world, pageWorld];
        let page_world = page_world.ok_or_else(|| "WKContentWorld.pageWorld was nil".to_owned())?;
        let _: () = msg_send![
            web_view,
            evaluateJavaScript: &*js,
            inFrame: ptr::null::<AnyObject>(),
            inContentWorld: &*page_world,
            completionHandler: &*completion
        ];
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(result) = done.lock().map_err(|e| e.to_string())?.take() {
            return result;
        }
        pump_run_loop(0.02);
    }
    Err("timed out waiting for evaluateJavaScript".to_owned())
}

#[cfg(debug_assertions)]
fn wait_for_ready(hosted: &mut MacOsHostedVisual, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for ev in hosted.poll_events() {
            match ev {
                VisualInstanceEvent::Ready => return Ok(()),
                VisualInstanceEvent::Failed(err) => return Err(format!("WKWebView failed: {err}")),
                VisualInstanceEvent::EscapePressed
                | VisualInstanceEvent::WheelDelta { .. }
                | VisualInstanceEvent::Captured { .. } => {}
            }
        }
        pump_run_loop(0.05);
    }
    Err("WKWebView did not emit Ready before deadline".to_owned())
}

#[cfg(debug_assertions)]
fn capture_live_png_sync(
    hosted: &mut MacOsHostedVisual,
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
                    return Err(format!("WKWebView failed during capture: {err}"));
                }
                _ => {}
            }
        }
        pump_run_loop(0.05);
    }
    Err("WKWebView live capture timed out".to_owned())
}

#[cfg(debug_assertions)]
fn check_eq(label: &str, actual: &str, expected: &str) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label}: expected {expected:?}, got {actual:?}"))
    }
}

/// Main-thread native macOS `WKWebView` verification called by the `harness = false`
/// integration test `tests/macos_visual_webview.rs`.
///
/// Exercises real `WKWebView` mounting inside a sized Rune `NativeView` container,
/// captured asset loading over `WKURLSchemeHandler`, interactive DOM state,
/// live `--shaman-*` CSS variable updates without reloading or injecting
/// `color-scheme`, blocked external `fetch`/`<img>`/navigation attempts, and
/// `restart`.
#[cfg(debug_assertions)]
pub(crate) fn verify_wkwebview_on_main_thread(captured_png: &[u8]) -> Result<(), String> {
    use shaman_client_model::visuals::{VisualCapturedAsset, VisualDocumentBundle};
    use shaman_protocol::{Outlook, SessionId, SessionReference, VisualId};

    use crate::theme::{self, Form, Theme};
    use crate::visuals::VisualKey;

    if MainThreadMarker::new().is_none() {
        return Err("verify_wkwebview_on_main_thread must run on the macOS main thread".to_owned());
    }

    // Initialize shared AppKit application state on headless macOS runners before creating views.
    if let Some(app_cls) = AnyClass::get(c"NSApplication") {
        // SAFETY: called on the AppKit main thread (`MainThreadMarker::new().is_some()`).
        unsafe {
            let _: Option<Retained<AnyObject>> = msg_send![app_cls, sharedApplication];
        }
    }

    let mut host = MacOsVisualHost::new();
    if host.availability() != VisualHostAvailability::Available {
        return Err(format!(
            "MacOsVisualHost was not available: {:?}",
            host.availability()
        ));
    }
    if !host.supports_live_capture() {
        return Err("expected MacOsVisualHost::supports_live_capture() == true".to_owned());
    }

    let slot = NativeView::new();
    let container_ptr = match slot
        .window_handle()
        .map_err(|err| format!("expected AppKit container handle: {err:?}"))?
        .as_raw()
    {
        RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr().cast::<NSView>(),
        other => return Err(format!("expected AppKit handle, got {other:?}")),
    };
    // Give Rune's container its measured non-zero frame before mounting, mirroring layout.
    // SAFETY: `slot` owns a live `NSView` on the main thread.
    unsafe {
        let container: &NSView = &*container_ptr;
        container.setFrame(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 640.0,
                height: 360.0,
            },
        });
    }

    let html = br##"<!doctype html>
<html>
<body style="margin:0;background:#2040a0;">
  <button id="inc" onclick="this.textContent = String(Number(this.textContent) + 1); document.body.style.background = '#20a050'; document.getElementById('svg-bar').setAttribute('fill', '#e6c820'); window.__drawLive && window.__drawLive(true);">0</button>
  <svg width="80" height="40"><rect id="svg-bar" x="0" y="0" width="80" height="40" fill="#2060d0"/></svg>
  <canvas id="c2d" width="80" height="40"></canvas>
  <canvas id="cgl" width="80" height="40"></canvas>
  <img id="local-img" src="assets/pixel.png">
  <img id="ext-img" src="https://example.com/blocked.png" onerror="window.__extImgBlocked = true">
  <a id="ext-link" href="https://example.com/escape">Escape</a>
  <script>
    window.__bootCount = (window.__bootCount || 0) + 1;
    window.__initialSize = window.innerWidth + 'x' + window.innerHeight;
    window.__extFetchBlocked = false;
    fetch('https://example.com/exfil').then(
      () => { window.__extFetchBlocked = false; },
      () => { window.__extFetchBlocked = true; }
    );
    window.__drawLive = function(mutated) {
      const ctx = document.getElementById('c2d').getContext('2d');
      ctx.fillStyle = mutated ? '#ee7820' : '#20c8d0';
      ctx.fillRect(0, 0, 80, 40);
      const cgl = document.getElementById('cgl');
      const gl = cgl.getContext('webgl') || cgl.getContext('experimental-webgl');
      if (gl) {
        gl.clearColor(mutated ? 0.57 : 0.1, mutated ? 0.18 : 0.55, mutated ? 0.78 : 0.51, 1.0);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.finish();
      }
    };
    window.__drawLive(false);
  </script>
</body>
</html>"##;
    let bundle = VisualDocumentBundle {
        html: Arc::from(html.to_vec()),
        assets: Arc::from(vec![VisualCapturedAsset {
            key: "assets/pixel.png".to_owned(),
            content_hash: "pixel".to_owned(),
            mime_type: "image/png".to_owned(),
            bytes: Arc::from(captured_png.to_vec()),
        }]),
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
        title: "Native macOS chart".to_owned(),
        bundle: bundle.clone(),
        theme: light_theme.clone(),
        initial_size: [640.0, 360.0],
    };
    let request_key = request.key.clone();

    let mut hosted = host.mount_inner(&slot, request, Arc::new(|| {}))?;
    wait_for_ready(&mut hosted, Duration::from_secs(10))?;
    hosted.set_revealed(true);

    // Let async fetch rejection and image load/onerror settle.
    pump_run_loop(0.2);

    // Live PNG snapshot before interactive mutation.
    let initial_snapshot_png = capture_live_png_sync(&mut hosted, 1, Duration::from_secs(10))?;
    let (init_w, init_h) = validate_png_bytes(&initial_snapshot_png)?;
    if init_w == 0 || init_h == 0 {
        return Err("WKWebView initial snapshot had zero dimensions".to_owned());
    }

    check_eq(
        "initial measured dimensions",
        &eval_js_string(&hosted.web_view, "window.__initialSize")?,
        "640x360",
    )?;
    check_eq(
        "captured local image loaded",
        &eval_js_string(
            &hosted.web_view,
            "String(document.getElementById('local-img').naturalWidth)",
        )?,
        "4",
    )?;
    check_eq(
        "interactive DOM click",
        &eval_js_string(
            &hosted.web_view,
            "document.getElementById('inc').click(); document.getElementById('inc').textContent",
        )?,
        "1",
    )?;
    pump_run_loop(0.15);

    // Live PNG snapshot after interactive DOM/SVG/Canvas/WebGL mutation must reflect live state
    // without replaying document JS.
    let mutated_snapshot_png = capture_live_png_sync(&mut hosted, 2, Duration::from_secs(10))?;
    let (mut_w, mut_h) = validate_png_bytes(&mutated_snapshot_png)?;
    if mut_w == 0 || mut_h == 0 {
        return Err("WKWebView mutated snapshot had zero dimensions".to_owned());
    }
    if mutated_snapshot_png == initial_snapshot_png {
        return Err(
            "expected mutated WKWebView snapshot PNG to differ from initial snapshot".to_owned(),
        );
    }
    check_eq(
        "live snapshot did not replay JS",
        &eval_js_string(&hosted.web_view, "String(window.__bootCount)")?,
        "1",
    )?;
    check_eq(
        "external fetch blocked",
        &eval_js_string(&hosted.web_view, "String(window.__extFetchBlocked)")?,
        "true",
    )?;
    check_eq(
        "external image blocked",
        &eval_js_string(&hosted.web_view, "String(window.__extImgBlocked === true)")?,
        "true",
    )?;
    check_eq(
        "initial appearance",
        &eval_js_string(&hosted.web_view, "window.shaman.appearance")?,
        "light",
    )?;
    check_eq(
        "does not inject inline color-scheme",
        &eval_js_string(
            &hosted.web_view,
            "document.documentElement.style.colorScheme",
        )?,
        "",
    )?;
    let light_bg = eval_js_string(
        &hosted.web_view,
        "getComputedStyle(document.documentElement).getPropertyValue('--shaman-bg').trim()",
    )?;
    let expected_light_bg = light_theme
        .get("--shaman-bg")
        .ok_or_else(|| "missing --shaman-bg in light theme".to_owned())?;
    check_eq("light --shaman-bg", &light_bg, expected_light_bg)?;

    // Live theme update updates CSS variables without reloading or discarding DOM state (`inc == 1`).
    hosted.apply_theme(&dark_theme);
    pump_run_loop(0.1);
    let dark_bg = eval_js_string(
        &hosted.web_view,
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
        &eval_js_string(
            &hosted.web_view,
            "document.getElementById('inc').textContent",
        )?,
        "1",
    )?;
    check_eq(
        "updated appearance",
        &eval_js_string(&hosted.web_view, "window.shaman.appearance")?,
        "dark",
    )?;
    check_eq(
        "live update does not inject inline color-scheme",
        &eval_js_string(
            &hosted.web_view,
            "document.documentElement.style.colorScheme",
        )?,
        "",
    )?;

    // External navigation click is cancelled and leaves the document on the visual origin.
    let _ = eval_js_string(
        &hosted.web_view,
        "document.getElementById('ext-link').click(); 'clicked'",
    )?;
    pump_run_loop(0.2);
    check_eq(
        "external navigation blocked",
        &eval_js_string(&hosted.web_view, "location.href")?,
        VISUAL_DOCUMENT_URL,
    )?;

    // Resize (expand/collapse) and offscreen suspend/resume preserve live DOM state (`inc == 1`).
    unsafe {
        let container: &NSView = &*container_ptr;
        container.setFrame(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 820.0,
                height: 520.0,
            },
        });
    }
    hosted.set_input_capture(true);
    pump_run_loop(0.1);
    check_eq(
        "DOM state preserved across expansion resize",
        &eval_js_string(
            &hosted.web_view,
            "document.getElementById('inc').textContent",
        )?,
        "1",
    )?;
    hosted.set_input_capture(false);
    hosted.set_revealed(false);
    hosted.set_suspended(true);
    pump_run_loop(0.1);
    hosted.set_suspended(false);
    hosted.set_revealed(true);
    pump_run_loop(0.1);
    check_eq(
        "DOM state preserved across offscreen suspend and resume",
        &eval_js_string(
            &hosted.web_view,
            "document.getElementById('inc').textContent",
        )?,
        "1",
    )?;

    // Second independent window mounting the exact same visual starts at the published
    // initial state without sharing JS state with Window 1 (#1231).
    let mut host2 = MacOsVisualHost::new();
    let slot2 = NativeView::new();
    let container2_ptr = match slot2
        .window_handle()
        .map_err(|err| format!("expected AppKit container handle for window 2: {err:?}"))?
        .as_raw()
    {
        RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr().cast::<NSView>(),
        other => {
            return Err(format!(
                "expected AppKit handle for window 2, got {other:?}"
            ));
        }
    };
    unsafe {
        let container2: &NSView = &*container2_ptr;
        container2.setFrame(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 480.0,
                height: 280.0,
            },
        });
    }
    let request2 = VisualMountRequest {
        key: request_key.clone(),
        title: "Native macOS chart (window 2)".to_owned(),
        bundle: bundle.clone(),
        theme: light_theme,
        initial_size: [480.0, 280.0],
    };
    let mut hosted2 = host2.mount_inner(&slot2, request2, Arc::new(|| {}))?;
    wait_for_ready(&mut hosted2, Duration::from_secs(10))?;
    hosted2.set_revealed(true);
    check_eq(
        "second window starts from published initial state",
        &eval_js_string(
            &hosted2.web_view,
            "document.getElementById('inc').textContent",
        )?,
        "0",
    )?;
    check_eq(
        "window 1 keeps its mutated state independently of window 2",
        &eval_js_string(
            &hosted.web_view,
            "document.getElementById('inc').textContent",
        )?,
        "1",
    )?;
    drop(hosted2);
    drop(host2);

    // Restart reloads the document from its initial state while preserving the active theme.
    hosted.restart(&dark_theme);
    wait_for_ready(&mut hosted, Duration::from_secs(10))?;
    hosted.set_revealed(true);
    check_eq(
        "restart resets DOM state",
        &eval_js_string(
            &hosted.web_view,
            "document.getElementById('inc').textContent",
        )?,
        "0",
    )?;
    check_eq(
        "restart preserves dark appearance",
        &eval_js_string(&hosted.web_view, "window.shaman.appearance")?,
        "dark",
    )?;

    // Eviction (drop) followed by remounting the same visual restores published initial state (#1231).
    check_eq(
        "mutate state before eviction",
        &eval_js_string(
            &hosted.web_view,
            "document.getElementById('inc').click(); document.getElementById('inc').textContent",
        )?,
        "1",
    )?;
    drop(hosted);
    pump_run_loop(0.1);

    let slot3 = NativeView::new();
    let container3_ptr = match slot3
        .window_handle()
        .map_err(|err| format!("expected AppKit container handle after eviction: {err:?}"))?
        .as_raw()
    {
        RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr().cast::<NSView>(),
        other => {
            return Err(format!(
                "expected AppKit handle after eviction, got {other:?}"
            ));
        }
    };
    unsafe {
        let container3: &NSView = &*container3_ptr;
        container3.setFrame(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 640.0,
                height: 360.0,
            },
        });
    }
    let request3 = VisualMountRequest {
        key: request_key,
        title: "Native macOS chart (reloaded after eviction)".to_owned(),
        bundle,
        theme: dark_theme,
        initial_size: [640.0, 360.0],
    };
    let mut hosted3 = host.mount_inner(&slot3, request3, Arc::new(|| {}))?;
    wait_for_ready(&mut hosted3, Duration::from_secs(10))?;
    hosted3.set_revealed(true);
    check_eq(
        "eviction and reload restore published initial state",
        &eval_js_string(
            &hosted3.web_view,
            "document.getElementById('inc').textContent",
        )?,
        "0",
    )?;

    Ok(())
}

/// Main-thread native macOS `WKWebView` live PNG capture verification (`#1239`).
///
/// Renders the same four-quadrant interactive visual (filter control, `<svg>`,
/// 2D `<canvas>`, and WebGL `<canvas>`) inside a vivid magenta `NSBox` parent
/// representing surrounding Shaman chrome, captures initial and mutated states
/// without replaying JS, confirms hidden views refuse capture cleanly, and
/// captures a second independent window in its initial state.
#[cfg(debug_assertions)]
pub(crate) fn verify_wkwebview_live_capture_on_main_thread()
-> Result<crate::LiveCaptureVerification, String> {
    use shaman_client_model::visuals::VisualDocumentBundle;
    use shaman_protocol::{Outlook, SessionId, SessionReference, VisualId};

    use crate::theme::{self, Form, Theme};
    use crate::visuals::VisualKey;

    /// `NSBoxCustom` (`NSBoxType`).
    const NS_BOX_CUSTOM: usize = 4;

    if MainThreadMarker::new().is_none() {
        return Err(
            "verify_wkwebview_live_capture_on_main_thread must run on the macOS main thread"
                .to_owned(),
        );
    }

    if let Some(app_cls) = AnyClass::get(c"NSApplication") {
        // SAFETY: called on the AppKit main thread (`MainThreadMarker::new().is_some()`).
        unsafe {
            let _: Option<Retained<AnyObject>> = msg_send![app_cls, sharedApplication];
        }
    }

    let mut host = MacOsVisualHost::new();
    if host.availability() != VisualHostAvailability::Available {
        return Err(format!(
            "MacOsVisualHost was not available: {:?}",
            host.availability()
        ));
    }
    if !host.supports_live_capture() {
        return Err("expected MacOsVisualHost::supports_live_capture() == true".to_owned());
    }

    let box_cls = AnyClass::get(c"NSBox")
        .ok_or_else(|| "AppKit NSBox class is unavailable for capture chrome check.".to_owned())?;
    let color_cls = AnyClass::get(c"NSColor").ok_or_else(|| {
        "AppKit NSColor class is unavailable for capture chrome check.".to_owned()
    })?;

    // Paint the parent view vivid magenta (`RGB(255, 0, 255)`) so the test proves
    // `takeSnapshotWithConfiguration:` captures ONLY the WKWebView viewport and excludes chrome.
    let parent_box: Retained<AnyObject> = unsafe {
        let alloc: Allocated<AnyObject> = msg_send![box_cls, alloc];
        let view: Option<Retained<AnyObject>> = msg_send![
            alloc,
            initWithFrame: CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: 800.0,
                    height: 600.0,
                },
            }
        ];
        let view = view.ok_or_else(|| "NSBox initialization failed.".to_owned())?;
        let _: () = msg_send![&*view, setBoxType: NS_BOX_CUSTOM];
        let _: () = msg_send![&*view, setTransparent: false];
        let magenta: Option<Retained<AnyObject>> = msg_send![color_cls, magentaColor];
        if let Some(magenta) = magenta {
            let _: () = msg_send![&*view, setFillColor: &*magenta];
        }
        view
    };

    let attach_slot = |slot: &NativeView, x: f64, y: f64| -> Result<*mut NSView, String> {
        let container_ptr = match slot
            .window_handle()
            .map_err(|err| format!("expected AppKit container handle: {err:?}"))?
            .as_raw()
        {
            RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr().cast::<NSView>(),
            other => return Err(format!("expected AppKit handle, got {other:?}")),
        };
        // SAFETY: `slot` owns a live `NSView` on the main thread; attach inside `parent_box`.
        unsafe {
            let container: &NSView = &*container_ptr;
            container.setFrame(CGRect {
                origin: CGPoint { x, y },
                size: CGSize {
                    width: 400.0,
                    height: 300.0,
                },
            });
            let _: () = msg_send![&*parent_box, addSubview: container];
        }
        Ok(container_ptr)
    };

    let html = br##"<!doctype html>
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
</html>"##;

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
    let container1_ptr = attach_slot(&slot1, 80.0, 80.0)?;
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
    wait_for_ready(&mut hosted1, Duration::from_secs(10))?;
    hosted1.set_revealed(true);
    pump_run_loop(0.3);

    let webgl_active =
        eval_js_string(&hosted1.web_view, "String(window.__webglActive === true)")? == "true";
    let initial_png = capture_live_png_sync(&mut hosted1, 1, Duration::from_secs(10))?;

    // Mutate interactive filter, SVG, 2D Canvas, and WebGL Canvas without replaying JS.
    check_eq(
        "apply live mutation without JS replay",
        &eval_js_string(&hosted1.web_view, "window.applyMutation()")?,
        "mutated|1",
    )?;
    pump_run_loop(0.25);

    let mutated_png = capture_live_png_sync(&mut hosted1, 2, Duration::from_secs(10))?;
    check_eq(
        "capture did not replay document JS",
        &eval_js_string(&hosted1.web_view, "String(window.__bootCount)")?,
        "1",
    )?;
    if initial_png == mutated_png {
        return Err("expected mutated live capture PNG to differ from initial capture".to_owned());
    }

    // Hidden visual refuses capture cleanly without substituting anything.
    hosted1.set_revealed(false);
    if hosted1.capture_png(99).is_ok() {
        return Err("expected hidden WKWebView visual to refuse live capture".to_owned());
    }
    hosted1.set_revealed(true);
    pump_run_loop(0.1);

    // Second independent window mounting the SAME visual captures the unmutated initial state.
    let mut host2 = MacOsVisualHost::new();
    let slot2 = NativeView::new();
    let container2_ptr = attach_slot(&slot2, 120.0, 120.0)?;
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
    wait_for_ready(&mut hosted2, Duration::from_secs(10))?;
    hosted2.set_revealed(true);
    pump_run_loop(0.3);

    let window2_png = capture_live_png_sync(&mut hosted2, 3, Duration::from_secs(10))?;

    drop(hosted2);
    drop(host2);
    drop(hosted1);
    drop(host);
    // SAFETY: detaches containers from `parent_box` on the main thread before dropping slots.
    unsafe {
        (&*container2_ptr).removeFromSuperview();
        (&*container1_ptr).removeFromSuperview();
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
    fn off_main_thread_macos_host_fails_closed() {
        if MainThreadMarker::new().is_some() {
            return;
        }
        let host = MacOsVisualHost::new();
        assert!(matches!(
            host.availability(),
            VisualHostAvailability::Unavailable(_)
        ));
        assert!(!host.supports_live_capture());
    }
}
