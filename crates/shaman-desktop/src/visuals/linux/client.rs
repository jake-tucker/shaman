//! Shaman's end of its web view helper: the visuals mounted in it, and the threads that carry what the two say so the
//! window never waits on the helper.

use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use super::wire::{HelperRequest, PageLook, VisualHandle, read_event, write_request};
use crate::os::{HostedVisual, VisualInstanceEvent, VisualMountRequest};
use crate::visuals::host::validate_png_bytes;
use crate::visuals::theme_css::VisualThemeCss;

/// What a visual fails with when its helper ends beneath it.
const HELPER_ENDED: &str = "The web view helper stopped; showing still preview.";

type Wake = Arc<dyn Fn() + Send + Sync>;

/// A mounted visual's events not drained yet.
struct Inbox {
    events: Vec<VisualInstanceEvent>,
    wake: Wake,
}

/// The visuals mounted in a helper, shared with the thread that hears it.
#[derive(Default)]
struct Mounted {
    inboxes: HashMap<VisualHandle, Inbox>,
    /// Whether the helper has ended, after which nothing more is mounted in it.
    ended: bool,
}

#[derive(Default)]
struct Inboxes(Mutex<Mounted>);

impl Inboxes {
    fn lock(&self) -> MutexGuard<'_, Mounted> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leaves `event` for its visual. One of a visual dropped since is of no use to anyone.
    fn push(&self, visual: VisualHandle, event: VisualInstanceEvent) {
        let wake = self.lock().inboxes.get_mut(&visual).map(|inbox| {
            inbox.events.push(event);
            Arc::clone(&inbox.wake)
        });
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Fails every visual still mounted, after what it already heard.
    fn end(&self) {
        let mut mounted = self.lock();
        mounted.ended = true;
        let wakes: Vec<Wake> = mounted
            .inboxes
            .values_mut()
            .map(|inbox| {
                inbox
                    .events
                    .push(VisualInstanceEvent::Failed(HELPER_ENDED.to_owned()));
                Arc::clone(&inbox.wake)
            })
            .collect();
        drop(mounted);
        for wake in wakes {
            wake();
        }
    }
}

/// A running helper. It ends once this and every visual mounted through it are dropped, which closes its input.
pub(crate) struct Helper {
    requests: Sender<(VisualHandle, HelperRequest)>,
    inboxes: Arc<Inboxes>,
    next: AtomicU64,
}

impl Helper {
    /// Speaks to the helper that reads `input` and writes `output`, calling `ended` once it has closed its output.
    pub(crate) fn over(
        input: impl Write + Send + 'static,
        output: impl Read + Send + 'static,
        ended: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (requests, asked) = mpsc::channel();
        let inboxes = Arc::new(Inboxes::default());
        let heard = Arc::clone(&inboxes);
        thread::Builder::new()
            .name("visual-helper-events".to_owned())
            .spawn(move || {
                hear(output, &heard);
                ended();
            })?;
        thread::Builder::new()
            .name("visual-helper-requests".to_owned())
            .spawn(move || ask(input, &asked))?;
        Ok(Self {
            requests,
            inboxes,
            next: AtomicU64::new(0),
        })
    }

    /// Whether the helper has ended, so the next visual needs another.
    pub(crate) fn ended(&self) -> bool {
        self.inboxes.lock().ended
    }

    /// Mounts `request` inside the X11 window `parent`.
    pub(crate) fn mount(
        &self,
        parent: u32,
        request: VisualMountRequest,
        wake: Wake,
    ) -> Result<MountedVisual, String> {
        let visual = self.next.fetch_add(1, Ordering::Relaxed);
        let mut mounted = self.inboxes.lock();
        if mounted.ended {
            return Err(HELPER_ENDED.to_owned());
        }
        mounted.inboxes.insert(
            visual,
            Inbox {
                events: Vec::new(),
                wake,
            },
        );
        drop(mounted);
        let mounted = MountedVisual {
            visual,
            requests: self.requests.clone(),
            inboxes: Arc::clone(&self.inboxes),
            revealed: false,
            suspended: false,
            input_capture: false,
        };
        mounted.ask(HelperRequest::Mount {
            parent,
            bundle: request.bundle,
            look: look(&request.theme),
        });
        Ok(mounted)
    }
}

fn look(theme: &VisualThemeCss) -> PageLook {
    PageLook {
        bootstrap: theme.bootstrap_script(),
        background: theme.get("--shaman-bg").unwrap_or("white").to_owned(),
    }
}

/// Hands on each event the helper writes, and fails every visual still mounted once it writes no more.
fn hear(output: impl Read, inboxes: &Inboxes) {
    let mut output = BufReader::new(output);
    loop {
        match read_event(&mut output) {
            Ok(Some((visual, event))) => inboxes.push(visual, checked(event)),
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, "could not read the web view helper");
                break;
            }
        }
    }
    inboxes.end();
}

/// The helper answers for what untrusted pages drew, so a picture from it is read before it is believed.
fn checked(event: VisualInstanceEvent) -> VisualInstanceEvent {
    match event {
        VisualInstanceEvent::Captured {
            request_id,
            result: Ok(png),
        } => VisualInstanceEvent::Captured {
            request_id,
            result: validate_png_bytes(&png).map(|_| png),
        },
        event => event,
    }
}

/// Writes each request asked for, and closes the helper's input once nobody is left to ask.
fn ask(input: impl Write, asked: &Receiver<(VisualHandle, HelperRequest)>) {
    let mut input = BufWriter::new(input);
    for (visual, request) in asked {
        if let Err(error) = write_request(&mut input, visual, &request) {
            // The helper's output ends with it, which is what fails its visuals.
            tracing::warn!(%error, "could not write to the web view helper");
            return;
        }
    }
}

/// One visual in the helper. Dropping it closes its web view.
pub(crate) struct MountedVisual {
    visual: VisualHandle,
    requests: Sender<(VisualHandle, HelperRequest)>,
    inboxes: Arc<Inboxes>,
    revealed: bool,
    suspended: bool,
    input_capture: bool,
}

impl MountedVisual {
    fn ask(&self, request: HelperRequest) {
        // A request that reaches nobody is one to a helper that ended, which its events tell of.
        let _ = self.requests.send((self.visual, request));
    }
}

impl HostedVisual for MountedVisual {
    fn poll_events(&mut self) -> Vec<VisualInstanceEvent> {
        self.inboxes
            .lock()
            .inboxes
            .get_mut(&self.visual)
            .map(|inbox| std::mem::take(&mut inbox.events))
            .unwrap_or_default()
    }

    fn set_revealed(&mut self, revealed: bool) {
        // The window draws the visual's slot only once it is ready, which is all that shows it.
        self.revealed = revealed;
    }

    fn set_suspended(&mut self, suspended: bool) {
        if std::mem::replace(&mut self.suspended, suspended) != suspended {
            self.ask(HelperRequest::Suspend(suspended));
        }
    }

    fn set_input_capture(&mut self, capture: bool) {
        if std::mem::replace(&mut self.input_capture, capture) != capture {
            self.ask(HelperRequest::CaptureInput(capture));
        }
    }

    fn apply_theme(&mut self, theme: &VisualThemeCss) {
        self.ask(HelperRequest::Theme {
            look: look(theme),
            update: theme.live_update_script(),
        });
    }

    fn restart(&mut self, theme: &VisualThemeCss) {
        self.set_revealed(false);
        self.ask(HelperRequest::Restart { look: look(theme) });
    }

    fn capture_png(&mut self, request_id: u64) -> Result<(), String> {
        if self.suspended || !self.revealed {
            return Err("The live visual is not currently visible to capture.".to_owned());
        }
        self.ask(HelperRequest::Snapshot { request_id });
        Ok(())
    }
}

impl Drop for MountedVisual {
    fn drop(&mut self) {
        self.inboxes.lock().inboxes.remove(&self.visual);
        self.ask(HelperRequest::Close);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{PipeReader, PipeWriter};
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    use shaman_client_model::visuals::VisualDocumentBundle;
    use shaman_protocol::{Origin, SessionId, SessionReference, VisualId};

    use super::*;
    use crate::theme::{self, Form, Theme};
    use crate::visuals::VisualKey;
    use crate::visuals::linux::wire::{read_request, write_event};

    /// Long enough that only a hang reaches it.
    const HUNG: Duration = Duration::from_secs(20);

    /// The helper's end of the pipes, played by the test.
    struct Played {
        requests: PipeReader,
        events: PipeWriter,
        ended: Receiver<()>,
    }

    impl Played {
        fn heard(&mut self) -> Option<(VisualHandle, HelperRequest)> {
            read_request(&mut self.requests).unwrap()
        }
    }

    fn helper() -> (Helper, Played) {
        let (requests, input) = std::io::pipe().unwrap();
        let (output, events) = std::io::pipe().unwrap();
        let (tell, ended) = mpsc::channel();
        let helper = Helper::over(input, output, move || {
            let _ = tell.send(());
        })
        .unwrap();
        let played = Played {
            requests,
            events,
            ended,
        };
        (helper, played)
    }

    fn css() -> VisualThemeCss {
        VisualThemeCss::from_styles(
            &theme::styles(Theme::NEUTRAL, Form::Light),
            Theme::NEUTRAL,
            Form::Light,
        )
    }

    fn mount(helper: &Helper) -> (MountedVisual, Receiver<()>) {
        let (tell, woken) = mpsc::channel();
        let request = VisualMountRequest {
            key: VisualKey {
                session: SessionReference {
                    origin: Origin::Local,
                    session_id: SessionId::new(),
                },
                visual_id: VisualId::fresh(),
            },
            title: "Visual".to_owned(),
            bundle: VisualDocumentBundle {
                html: Arc::from(b"<p>".to_vec()),
                assets: Arc::from(Vec::new()),
            },
            theme: css(),
            initial_size: [320.0, 200.0],
        };
        let visual = helper
            .mount(
                42,
                request,
                Arc::new(move || {
                    let _ = tell.send(());
                }),
            )
            .unwrap();
        (visual, woken)
    }

    #[test]
    fn a_visual_hears_its_own_events_and_asks_only_for_what_changes() {
        let (helper, mut played) = helper();
        let (mut first, first_woken) = mount(&helper);
        let (mut second, second_woken) = mount(&helper);
        let (one, request) = played.heard().unwrap();
        assert!(matches!(request, HelperRequest::Mount { parent: 42, .. }));
        let (two, _) = played.heard().unwrap();
        assert_ne!(one, two);

        write_event(&mut played.events, two, &VisualInstanceEvent::Ready).unwrap();
        second_woken.recv_timeout(HUNG).unwrap();
        assert_eq!(second.poll_events(), [VisualInstanceEvent::Ready]);
        assert_eq!(second.poll_events(), []);
        assert_eq!(first.poll_events(), []);
        assert_eq!(
            first_woken.recv_timeout(Duration::ZERO),
            Err(RecvTimeoutError::Timeout)
        );

        assert!(first.capture_png(1).is_err(), "nothing is revealed yet");
        first.set_revealed(true);
        first.set_suspended(false);
        first.set_input_capture(true);
        first.set_input_capture(true);
        first.capture_png(1).unwrap();
        drop(first);
        assert!(matches!(
            played.heard(),
            Some((v, HelperRequest::CaptureInput(true))) if v == one
        ));
        assert!(matches!(
            played.heard(),
            Some((v, HelperRequest::Snapshot { request_id: 1 })) if v == one
        ));
        assert!(matches!(played.heard(), Some((v, HelperRequest::Close)) if v == one));
    }

    #[test]
    fn a_picture_that_is_no_png_is_refused() {
        let (helper, mut played) = helper();
        let (mut visual, woken) = mount(&helper);
        let (handle, _) = played.heard().unwrap();
        let captured = VisualInstanceEvent::Captured {
            request_id: 1,
            result: Ok(b"not a picture".to_vec()),
        };
        write_event(&mut played.events, handle, &captured).unwrap();
        woken.recv_timeout(HUNG).unwrap();
        assert!(matches!(
            visual.poll_events().as_slice(),
            [VisualInstanceEvent::Captured {
                request_id: 1,
                result: Err(_)
            }]
        ));
    }

    #[test]
    fn a_helper_that_ends_fails_its_visuals_after_what_they_heard_and_mounts_no_more() {
        let (helper, mut played) = helper();
        let (mut visual, woken) = mount(&helper);
        let (handle, _) = played.heard().unwrap();
        write_event(&mut played.events, handle, &VisualInstanceEvent::Ready).unwrap();
        assert!(!helper.ended());
        drop(played.events);
        played.ended.recv_timeout(HUNG).unwrap();
        woken.recv_timeout(HUNG).unwrap();
        woken.recv_timeout(HUNG).unwrap();
        assert!(helper.ended());
        assert_eq!(
            visual.poll_events(),
            [
                VisualInstanceEvent::Ready,
                VisualInstanceEvent::Failed(HELPER_ENDED.to_owned())
            ]
        );
    }

    #[test]
    fn a_helpers_input_closes_once_it_and_its_visuals_are_dropped() {
        let (helper, mut played) = helper();
        let (visual, _woken) = mount(&helper);
        drop(helper);
        assert!(matches!(
            played.heard(),
            Some((_, HelperRequest::Mount { .. }))
        ));
        drop(visual);
        assert!(matches!(played.heard(), Some((_, HelperRequest::Close))));
        assert!(played.heard().is_none());
    }
}
