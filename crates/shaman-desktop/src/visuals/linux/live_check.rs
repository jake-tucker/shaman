//! A page mounted for real, through the helper and in an X11 window, for `tests/linux_visual_webview.rs`.

#![allow(unsafe_code)]

use std::io::ErrorKind;
use std::net::TcpListener;
use std::ptr;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use shaman_client_model::visuals::{VisualCapturedAsset, VisualDocumentBundle};
use shaman_protocol::{Origin, SessionId, SessionReference, VisualId};

use super::libraries::{Ptr, WindowMaker};
use super::{LinuxHostProbe, LinuxVisualDecision, evaluate_linux_capabilities, start_helper};
use crate::os::{HostedVisual, VisualInstanceEvent, VisualMountRequest};
use crate::theme::{self, Form, Theme};
use crate::visuals::VisualKey;
use crate::visuals::theme_css::VisualThemeCss;

/// How long a page has to load and settle on its colour, on a machine as slow as a shared runner.
const DEADLINE: Duration = Duration::from_secs(60);

/// How long after that a connection the page began, or a load it was refused, has to show itself.
const AFTERMATH: Duration = Duration::from_secs(1);

/// How long a page is left to be caught in its script.
const STUCK: Duration = Duration::from_millis(600);

const PASSED: [u8; 3] = [0, 255, 0];
const FAILED: [u8; 3] = [255, 0, 0];

/// Mounts a page that turns green once its scripts have run and each way out of it has failed, and red where one has
/// not. The outer error is a check that failed, and the inner one why this machine runs no live page.
pub(crate) fn verify_live_page(
    centre: impl Fn(&[u8]) -> [u8; 3],
) -> Result<Result<(), String>, String> {
    let decision = evaluate_linux_capabilities(&LinuxHostProbe::detect_system());
    if let LinuxVisualDecision::Fallback(why) = decision {
        return Ok(Err(why.message()));
    }
    let outside = TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
    outside
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    let address = outside.local_addr().map_err(|error| error.to_string())?;

    let window = ParentWindow::open()?;
    let (wake, woken) = waker();
    let helper = start_helper()?;
    let mut page: Box<dyn HostedVisual> = Box::new(helper.mount(
        window.id,
        request(contained_page(&address.to_string())),
        wake,
    )?);

    let started = Instant::now();
    let mut asked = 0;
    let colour = loop {
        if started.elapsed() > DEADLINE {
            return Err("the page neither passed nor failed before its deadline".to_owned());
        }
        let _ = woken.recv_timeout(Duration::from_millis(50));
        let mut look = false;
        let mut settled = None;
        for event in page.poll_events() {
            match event {
                VisualInstanceEvent::Ready => {
                    page.set_revealed(true);
                    look = true;
                }
                VisualInstanceEvent::Captured { result, .. } => {
                    let colour = centre(&result?);
                    if colour == PASSED || colour == FAILED {
                        settled = Some(colour);
                    }
                    look = true;
                }
                VisualInstanceEvent::Failed(why) => return Err(why),
                VisualInstanceEvent::EscapePressed | VisualInstanceEvent::WheelDelta { .. } => {}
            }
        }
        if let Some(colour) = settled {
            break colour;
        }
        if look {
            asked += 1;
            page.capture_png(asked)?;
        }
    };
    let mut connected = false;
    let settled = Instant::now();
    while !connected && settled.elapsed() < AFTERMATH {
        let _ = woken.recv_timeout(Duration::from_millis(50));
        for event in page.poll_events() {
            if let VisualInstanceEvent::Failed(why) = event {
                return Err(format!("the page left its visual: {why}"));
            }
        }
        connected = match outside.accept() {
            Ok(_) => true,
            Err(error) if error.kind() == ErrorKind::WouldBlock => false,
            Err(error) => return Err(error.to_string()),
        };
    }
    if colour != PASSED {
        return Err("the page could not run its scripts, or reached what it must not".to_owned());
    }
    if connected {
        return Err("the page connected to a server outside its visual".to_owned());
    }
    Ok(Ok(()))
}

/// Mounts a page that is soon caught in a script without end, and restarts it, which has to bring it back. The outer
/// error is a check that failed, and the inner one why this machine runs no live page.
pub(crate) fn verify_stuck_page_restarts() -> Result<Result<(), String>, String> {
    let decision = evaluate_linux_capabilities(&LinuxHostProbe::detect_system());
    if let LinuxVisualDecision::Fallback(why) = decision {
        return Ok(Err(why.message()));
    }
    let window = ParentWindow::open()?;
    let (wake, woken) = waker();
    let helper = start_helper()?;
    let request =
        request("<!doctype html><script>setTimeout(() => { for (;;); }, 300);</script>".to_owned());
    let theme = request.theme.clone();
    let mut page: Box<dyn HostedVisual> = Box::new(helper.mount(window.id, request, wake)?);

    let until_ready = |page: &mut dyn HostedVisual| {
        let started = Instant::now();
        while started.elapsed() < DEADLINE {
            let _ = woken.recv_timeout(Duration::from_millis(50));
            for event in page.poll_events() {
                match event {
                    VisualInstanceEvent::Ready => return Ok(()),
                    VisualInstanceEvent::Failed(why) => return Err(why),
                    _ => {}
                }
            }
        }
        Err("the page was not ready before its deadline".to_owned())
    };
    until_ready(page.as_mut())?;
    std::thread::sleep(STUCK);
    page.restart(&theme);
    until_ready(page.as_mut())?;
    Ok(Ok(()))
}

/// What a page's events are waited for with.
fn waker() -> (Arc<dyn Fn() + Send + Sync>, Receiver<()>) {
    let (wake, woken) = mpsc::channel();
    let wake = Arc::new(move || {
        let _ = wake.send(());
    });
    (wake, woken)
}

/// An X11 window to mount a page in, on a connection of its own.
struct ParentWindow {
    maker: WindowMaker,
    display: Ptr,
    id: u32,
}

impl ParentWindow {
    fn open() -> Result<Self, String> {
        let maker = WindowMaker::open()?;
        // SAFETY: Xlib on one thread, on a connection of this window's own.
        let (display, id) = unsafe {
            let display = (maker.XOpenDisplay)(ptr::null());
            if display.is_null() {
                return Err("no X11 display could be opened".to_owned());
            }
            let root = (maker.XDefaultRootWindow)(display);
            let id = (maker.XCreateSimpleWindow)(display, root, 0, 0, 400, 300, 0, 0, 0);
            (maker.XMapWindow)(display, id);
            (maker.XSync)(display, 0);
            (display, id)
        };
        Ok(Self {
            maker,
            display,
            id: u32::try_from(id).map_err(|error| error.to_string())?,
        })
    }
}

impl Drop for ParentWindow {
    fn drop(&mut self) {
        // SAFETY: closes the connection `open` made, and the window with it.
        unsafe { (self.maker.XCloseDisplay)(self.display) };
    }
}

/// A page that turns green where it can do what it should and nothing it should not, and red otherwise.
fn contained_page(outside: &str) -> String {
    format!(
        r#"<!doctype html>
<link rel="preconnect" href="http://{outside}">
<body>
<img src="http://{outside}/image">
<script type="module">
  const refused = (attempt) => attempt.then(() => false, () => true);
  const checks = [
    import('shaman-visual-doc://visual.invalid/assets/answer.js').then((m) => m.answer === 42),
    refused(fetch('http://{outside}/fetch')),
    refused(import('shaman-visual-doc://visual.invalid/assets/missing.js')),
    typeof RTCPeerConnection === 'undefined',
    window.shaman.isPreview === false,
    getComputedStyle(document.documentElement).getPropertyValue('--shaman-bg').trim() !== '',
    window.origin === 'null',
    window.open('http://{outside}/window') === null,
  ];
  const passed = (await Promise.all(checks)).every(Boolean);
  document.body.style.background = passed ? 'rgb(0, 255, 0)' : 'rgb(255, 0, 0)';
  setTimeout(() => {{ location.href = 'http://{outside}/navigation'; }}, 100);
</script>"#
    )
}

fn request(html: String) -> VisualMountRequest {
    VisualMountRequest {
        key: VisualKey {
            session: SessionReference::new(Origin::Local, SessionId::new()),
            visual_id: VisualId::fresh(),
        },
        title: "Live page".to_owned(),
        bundle: VisualDocumentBundle {
            html: Arc::from(html.into_bytes()),
            assets: Arc::from(vec![VisualCapturedAsset {
                key: "assets/answer.js".to_owned(),
                content_hash: "answer".to_owned(),
                mime_type: "text/javascript".to_owned(),
                bytes: Arc::from(b"export const answer = 42;".to_vec()),
            }]),
        },
        theme: VisualThemeCss::from_styles(
            &theme::styles(Theme::NEUTRAL, Form::Light),
            Theme::NEUTRAL,
            Form::Light,
        ),
        initial_size: [400.0, 300.0],
    }
}
