# The desktop app's crate

`shaman-desktop` is the desktop app: a Client of this machine's Server in a window, drawn by
[Rune](https://github.com/anomalyco/rune) (ADR-0083). This file says how to draw a scene, take its picture and run the
crate's checks, and what the crate holds to. The spec behind it is jake-tucker/shaman#824, "D. The app's frame" and
"Testing Decisions".

## The checks

The crate is a workspace member but not a default member, so the workspace's own checks (`cargo clippy --all-targets`,
`cargo nextest run --tests`) build none of Rune and none of this crate. Check it by name:

```sh
cargo clippy --locked -p shaman-desktop --all-targets -- -D warnings
cargo nextest run --locked --tests -p shaman-desktop
```

`cargo fmt --check` covers it with the rest of the workspace. The first build of Rune and its graphics stack takes a
few minutes; later ones are quick. On Linux, building needs `libxkbcommon-dev` and `libwayland-dev`.

Two more checks run in CI (`.github/workflows/desktop.yml`) and can be run by hand:

```sh
# The smoke: every scene pictured light and dark by the debug executable, through the GPU (Metal, D3D12, Vulkan).
# Each must exit 0 and write a picture that is not blank.
SHAMAN_DESKTOP_PICTURES=/tmp/desktop-pictures \
  cargo nextest run --locked --tests -p shaman-desktop --run-ignored only -E 'binary(smoke)'

# The argument tests against a release build, which is what ships.
cargo nextest run --locked --tests --release -p shaman-desktop -E 'binary(arguments)'

# Rune's pin agrees with itself. Needs Python 3.11 or newer: `PYTHON=/path/to/python3.12` names one where `python3`
# is older, and without one it checks nothing and exits 3.
crates/shaman-desktop/ci/check-rune-pins.sh
```

When this crate comes to depend on another crate of the workspace, directly or through another, add that crate to
`desktop.yml`'s `paths`: `tests/workflow.rs` fails until you do. It also fails if what ships depends on the root
package. The Server-backed tests take `shaman` as a dev-dependency, so what the root package is built from is among the
paths.

## Running the window

```sh
scripts/desktop-dev.sh            # both executables; on a Mac, target/debug/Shaman Dev.app, signed ad hoc
SHAMAN_CHANNEL=my-channel "$target/debug/Shaman Dev.app/Contents/MacOS/shaman-desktop"   # a Mac
SHAMAN_CHANNEL=my-channel "$target/debug/shaman-desktop"                                 # Windows and Linux
SHAMAN_CHANNEL=my-channel "$target/debug/shaman" server stop                             # when done
```

`$target` is Cargo's target directory, as below. The window starts only the `shaman` it carries (`src/carried.rs`):
`Contents/Helpers/shaman` in its bundle on a Mac, and beside its own executable elsewhere, as on a Mac where it runs
outside a bundle. It is never looked for on `PATH`. So the script builds both together, and an app built alone fails to
start, saying what to build.

A development build is held to the path it runs from as a release is (`src/lasting.rs`): run from a temporary folder
(`/tmp`, `$TMPDIR`, `/var/folders`, `%TEMP%`) or a disk image, a RAM disk among them, it opens saying "Move Shaman to
your Applications folder" (on Windows and Linux, out of the temporary folder) and starts nothing. Where a checkout or
Cargo's target directory is in such a place, build into one that lasts.

The Channel is chosen as `shaman` chooses it (`Channel::chosen` in `shaman-managed-client`): `SHAMAN_CHANNEL`, else
`debug` in a debug build. The app reaches the Channel's Server as the TUI does (`ManagedClientConfig::for_this_user`),
so the two share one Server, and a development build on the `debug` Channel replaces a Server of another build there,
the one its user works in: name a Channel of your own for any run, and stop its Server when done. The executable takes
no argument of its own: anything Rune does not take is refused with exit code 2 before any window opens. A second
launch on the same Channel hands itself to the window already open (`rune::single_instance`) and exits. Closing the
window quits the app and leaves its Server running: Rune ends `App::run` as its one window closes, `main` returns and
lets go of the start, and nothing of the app asks its Server to stop (`tests/source.rs` and `tests/server.rs` hold
both).

## Scenes and pictures

`settings-pending-removal` shows the removal review for a standing invite with no peers paired.

A **scene** is a named state of the window: a function over [`Window`](src/window.rs), listed in `SCENES` in
[`src/scenes.rs`](src/scenes.rs). The same scenes are what `--snap` pictures and what the tests draw, so a state worth
looking at is a scene, and a test that draws it uses it by name (`scenes::scene("mac")`). The module is compiled into
debug and test builds only.

A scene never reaches a Server. A run that names one, headless or in a window (`"$exe" --scene start-failed`, with no
`--snap`), claims no instance and starts nothing (`launch::poses`), so the window stays as the scene set it and no
Server on any Channel is attached to, started or replaced.

To add one, push `("name", |w| …)` onto `SCENES`, setting only what the window holds. What a scene's Server would
say, it lands in the window's model directly: [`src/fixtures.rs`](src/fixtures.rs), compiled where the scenes are,
holds Sessions with no Server behind them and puts them in the model as their Server would (`settled`, `listing`,
`open`); `sessions` and `transcript` are the first window's scenes, a Transcript's states are scenes of their own
(`fold-shut`, `fold-open`, `compact-progress`, `group-open`, `activity-open`, `command-colours`, `transcript-markdown-copy`, `mermaid`, `mermaid-viewer`, `visual-viewer`, `visual-viewer-live`, `visual-viewer-capture-failed`, `visual-source`, `visual-placed`, `visual-interactive`, `visual-on-demand`, `opening-loading`, `opening-failed`), the
Sidebar is pictured at each row density (`sidebar-detailed`, `sidebar-balanced`, `sidebar-compact`) with the card a one-line row shows
(`sidebar-card`), a row's menu (`sidebar-menu`, `sidebar-menu-working`, `sidebar-menu-unreadable`), and Remote Outlook / Everywhere / Unreachable states (`sidebar-remote`, `sidebar-outlook-menu`, `sidebar-everywhere`, `sidebar-unreachable`), each state of beginning a Session is one (`landing`, `landing-remote`,
`provisional`, `provisional-worktree`, `provisional-refused`), queued Prompt cards (`queued-prompts`,
`queued-prompts-refused-steer`), composer completions and pills (`composer-completions-commands`, `composer-completions-skills`, `composer-completions-references`, `composer-skill-pill`, `composer-model-mentions`) and the pills a sent Prompt keeps (`transcript-skill-invocations`), composer Attachments, Collapsed Pastes, and main-view drop veils (`composer-attachments`, `drop-veil`, `drop-veil-landing`, `drop-veil-unreachable`), Approval states (`approval-file-change`,
`approval-paths-only`, `approval-command`, `approval-dismissed`), Questionnaire states (`questionnaire`,
`questionnaire-dismissed`), reconnect and notice strip states
(`reconnecting`, `reconnecting-failed`, `reconnecting-over-sheet`, `notice-strip`,
`notice-strip-action`, `notice-strip-visual-capture-failed`, `notice-strip-shell-fallback`,
`notice-strip-shell-failed`, `notice-strip-pairing-ended`, `notice-strip-remote-incompatible`, `notice-strip-identity`, `notice-strip-relay`, `unreachable-different-accounts`, `unreachable-wrong-identity`, `starting-reading-environment`, `restart-confirm`,
`restart-confirm-remote`, `restart-reading`, `restarting`), the software update's band pill, popover, split sheet, confirmation, applying overlay, rollback Notice and settings card (`update-pill`, `update-pill-downloading`, `update-popover`, `update-popover-available`, `update-popover-manual`, `update-popover-failed`, `update-sheet`, `update-sheet-downloading`, `update-confirm`, `update-confirm-remote`, `update-applying`, `update-applying-rolling-back`, `update-updated`, `update-rollback-notice`, `settings-update-card`), the desktop onboarding flow (`onboarding-providers`, `onboarding-registry`, `onboarding-derivation`, `onboarding-roots`), experimental interactive pairing (`interactive-send-ready`, `interactive-sending`, `interactive-receive-ready`, `interactive-receiving`, `interactive-sender-first`, `interactive-sender-second`, `interactive-recipient-first`, `interactive-recipient-second`, `interactive-uncertain`, `interactive-invalid`, `interactive-submitted`, `interactive-wrong-code`, `interactive-sent`, `interactive-timed-out`, `interactive-recipient-submitted`, `interactive-busy`), the offline invitation review (`invite-entry`, `invite-discovery`, `invite-mismatch`, `invite-login`, `invite-missing`, `invite-review`, `invite-error`, `invite-verifying`, `invite-verified`, `invite-offer-available`, `invite-offer-no-way`, `invite-offer-overflow`, `invite-offer-changed`, `invite-offer-existing`, `invite-offer-waiting`, `invite-replacement`, `invite-uncertain`, `invite-retry-saving`, `invite-refused`), the Windows WSL2 surfaces (`wsl-look-into-setup`, `wsl-look-into-distros`, `wsl-onboarding-escape`, `wsl-sheet-distros`, `wsl-sheet-setup-progress`, `wsl-sheet-identity-consent`, `wsl-sheet-confirm`, `wsl-sheet-handoff`), the Command Palette (`palette`, `palette-query`), the usage metrics view (`metrics`, `metrics-cadence`, `metrics-reliability`, `metrics-bucket`, `metrics-empty`, `metrics-error`), the desktop network map (`network-map`, `network-map-list`, `network-map-empty`, `network-map-unavailable`, `network-map-discovery`, `network-map-discovery-list`, `network-map-discovery-inferred`, `network-map-discovery-inferred-list`, `network-map-connections`, `network-map-connection-inspector`, `network-map-handoff`, `network-map-connection-ended`, `network-map-aggregate-backup`, `network-map-stale`, `network-map-connection-performance`, `network-map-remote-topology`, `network-map-remote-topology-list`, `network-map-discovered-inspector`, `network-map-remote-handoff`, `network-map-remote-latency-history`, `network-map-reconciled`, `network-map-remote-details-revealed`, `network-map-remote-details-unavailable`, `network-map-recent-changes`, `network-map-evidence-inspector`, `network-map-evidence-revealed`, `network-map-tailscale-match`, `network-map-tailscale-denied`, `network-map-tailscale-likely`, `network-map-tailscale-subnet-router`, `network-map-tailscale-exit-node`, `network-map-crowded-26`, `network-map-crowded-26-list`, `network-map-crowded-100`), the settings view (`settings`, `settings-medium`, `settings-narrow`, `settings-diagnostics`, `settings-source-control`, `settings-orchestration`, `settings-remote-access`, `settings-wsl`, `settings-remote-saving`, `settings-remote-icons`, `settings-connection-details`, `settings-remote-edit`, `settings-remote-invalid`, `settings-serving-confirm`, `settings-serving-starting`, `settings-serving-partial`, `settings-serving-running`, `settings-invite-permissions`, `settings-invite-handoff`, `settings-invite-qr`, `settings-invite-qr-overflow`, `settings-invite-replacement`, `settings-invite-ways`, `settings-invite-addresses`, `settings-invite-address-error`, `settings-invite-empty`, `settings-invite-wsl`, `settings-invite-unreachable`, `settings-invite-lapsed`, `settings-invite-expanded`, `settings-relays`, `settings-relay-pinned`, `settings-relay-serving`, `settings-relay-removal`, `settings-relay-expired`, `settings-relay-login`, `settings-relay-browser-failed`, `settings-identity-setup`, `settings-identity-recovery`, `settings-experimental`) and its Providers tab (`settings-providers`, `settings-providers-native`, `settings-providers-manual`, `settings-providers-unavailable`, `settings-providers-detected`, `settings-providers-narrow`, `settings-providers-diagnostics`, `settings-providers-loading`, `settings-provider-removal`, `settings-provider-removal-conflict`, `settings-provider-update-quarantine`) with its ACP registry browser (`settings-registry`, `settings-registry-offline`, `settings-registry-quarantine`, `settings-registry-narrow`) and manual ACP form (`settings-manual-form`, `settings-manual-form-edit`, `settings-manual-form-narrow`) and its Integrations tab (`settings-integrations`, `settings-integrations-token`, `settings-integrations-narrow`), its "Paired machines" and "Network sharing" under Remote access (`settings-peers`, `settings-peer-edit`, `notice-strip-offer`, `settings-peer-offer-review`, `settings-peer-offer-waiting`, `settings-peer-offer-redeeming`, `settings-peer-offer-paused`, `settings-peer-offer-check`, `settings-peer-offer-withdraw`, `settings-peer-offer-decline`, `settings-peer-offer-cancel`, `settings-peer-offer-error`, `settings-peer-resume`, `settings-peer-confirm`, `settings-access-discard`, `settings-peer-removal`, `settings-remote-removal`, `settings-wsl-removal`, `settings-end-invite`, `settings-peers-removal`, `settings-peer-sharing-review`, `settings-peer-sharing-warning`, `settings-peer-sharing-refusal`, `settings-peer-network-read-review`, `settings-network-sharing`, `settings-network-sharing-bulk-read`, `settings-network-sharing-bulk-share`, `settings-network-sharing-refusal`), what a Remote does not allow this side (`access-read-only`, `access-read-only-landing`, `access-paused`, `access-paused-landing`, `access-outlook-menu`, `access-above-ceiling`, `access-landing-capped`, `access-model-picker`, `access-model-picker-mode`, `access-unknown-limit`, `access-no-browsing`, `access-no-metrics`, `access-subagent-capped`, `access-forbidden-beginning`; [`src/scenes/access.rs`](src/scenes/access.rs)), the Issues browser (`issues-browser`, `issues-browser-narrow`, `issues-rate-limited`, `issues-read-only`, `issues-filters`, `issues-views`, `issues-labels`, `issues-edit`, `issues-comment-failed`), the dialog an issue is filed in (`issues-create-template`, `issues-create-form`) and the Landing an issue begins a Session on (`landing-issue`), the work on pull requests (`session-pr-band`, `sidebar-pr-balanced`, `sidebar-pr-card`, `session-links-watches-popover`, `session-link-form`, `git-stacked-actions-modal`, `git-stacked-actions-refused`, `git-stacked-actions-too-small`, `git-stacked-actions-running`, `git-stacked-actions-finished`, `git-stacked-actions-failed`, `pr-checkout-modal`) and the Landing a pull request checked out begins a Session on (`landing-pull-request`), a Subagent tree spanning Workspaces and Servers (`subagent-remote-tree`, `subagent-remote-open`, `subagent-remote-management`, `subagent-remote-unreachable`, `subagent-from-peer`), the Session, Move, Context, and Icon dialogs (`rename-dialog`, `rename-dialog-error`, `delete-dialog`, `delete-dialog-working`, `icon-picker`, `workspace-row-menu`, `move-picker`, `move-waiting`, `move-applied`, `context-breakdown`, `context-unsupported`), and each layout of the panes is one (`landing`,
`band-remote`, `aside-shut`, `sidebar-shut`, `sidebar-peek`, `opened-hidden`), each platform's scene drawing a Session
open with its header in the band. The OS's form (light or dark) is
not part of a scene: it is `--theme` on the command line and `Opening::os` in a test, and the window paints in
it unless the Settings a scene sets pin a form (`pinned-light`, `pinned-dark`, a form pinned against `--theme`'s). Nor
is the theme: it is the window's own (`Window::theme`), and a test draws a scene in another with
`Opening::theme`, as `theme::tests` draws one in its second theme, `ODD`, which exists only in tests.

Rune's tooling is built into every debug build. Build, then find the executable under Cargo's target directory (which
may not be `./target`; `cargo metadata --format-version 1 --no-deps` names it as `target_directory`):

```sh
cargo build -p shaman-desktop
target=$(cargo metadata --format-version 1 --no-deps |
    python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
exe="$target/debug/shaman-desktop"
"$exe" --list-scenes                                    # the scenes' names
"$exe" --snap out.png --scene windows --theme dark --scale 2   # one picture, 2560 by 1600 pixels
"$exe" --snap out.png --scene mac --theme light --size 960x720  # another size, in points
"$exe" --tree tree.json --scene linux                   # every element: key, role, label, text, rect, colours
"$exe" --snap out.png --scene mac --size 760x800 --settle  # the panes given way to a narrow window
```

How the panes give way to a window short of room is not a scene's but the window's size's: the panes are fitted to the
window as it is laid out, which a picture takes only with `--settle`. Where each pane gives way follows from
`src/layout.rs`, the main view's floor beside the panes' widths: a window narrower than all three need closes the Aside,
and one narrower than the main view and the Sidebar need closes the Sidebar too, as `760x800` above does.

A picture needs a GPU adapter (on Linux, `mesa-vulkan-drivers` is one) and no display. Open the PNG to look at it (an
agent reads it as an image). The smoke above takes every scene in both forms into `SHAMAN_DESKTOP_PICTURES` at once,
which is how to look at everything before and after a change. No picture is ever compared with another, in CI or
anywhere: text renders differently on each OS, so pictures are for looking at, and tests assert on elements.

## Tests

A test drives Rune's headless `Runtime`, which needs no GPU and no display, and asserts what a reader would see: an
element found by its key, its text, where it stands against another, and what an input did to the state. Keys are part
of the view's contract; a control is also checked for its role and label, which is what a screen reader is told. No
tree is stored and compared. What the tests share is in [`src/testing.rs`](src/testing.rs): `Opening` builds the
runtime from the window as it opens (on a Channel, in a theme, under an OS in a form) and frames it once, `pose` sets
a scene, and `element(&rt, key)` finds what was drawn:

```rust
let mut rt = Opening::new().os(Form::Dark).open().rt; // also its start's requests, and what the OS was asked
pose(&mut rt, Platform::Windows.name());
let title = element(&rt, "band-title"); // its rect, text, role, label, colours
```

To act on what is drawn, `rt.find(key)` gives an element's centre to press with `rt.pointer_down(x, y)` and
`rt.pointer_up(x, y)`, and `rt.frame(1.0 / 60.0)` moves time on: time in a test is the `dt` it passes, so nothing
sleeps.

`pose` sets a scene through `rt.update(|window, _| scene(window))`, as any change a test makes to state the view reads
must go: Rune draws again only for a change it is told of. An element that has left the view
is still reported while it animates out, with `exiting` set; a test asking what is drawn passes it over.

`App::headless_runtime` builds the runtime as the executable's window is built, from `window::app`, so a test runs the
app's real spec. Rune's own guide to it is "Testing an app headless" in `crates/rune/README.md` of Rune's checkout
(Cargo keeps one under `~/.cargo/git/checkouts/rune-*/<rev>/`).

### Where the window's Server comes from, and how what it says reaches the model

The Server's start belongs to the process (`src/start.rs`): a tokio runtime on a thread of its own connects through
`shaman-managed-client` and hands each `StartEvent` to the window by `AppHandle::update`, into `Window::land`, the one
function every event reaches the window through. A test calls `land` itself, through `testing::land`, feeding the window
what a start would say; `whole_window`'s tests are the shape. The window asks for a start again through the
`StartRequests` it holds, and a test keeps the receiving end to see what was asked. A path that does not last
(`src/lasting.rs`, through `os::Paths`) is decided before any start, and starts none.

As its client attaches, the start hands it to the run ([`src/run.rs`](src/run.rs)): `shaman-client-runtime`'s
`Runtime`, on the start's thread, driving the model the window holds in Rune's state (`Window::model`,
`shaman-client-model`'s `ClientModel`, the TUI's too). The run lands `StartEvent::Running` first, carrying the one
`Replier` every reply of the window's goes back through, then each event it hands out as `StartEvent::Handed`, the
Server's first answer and its Settings among them, so the runtime does at the first attach what it does at every one.
Until the Server has answered and its Settings have arrived the window is in a whole-window state
(`src/whole_window.rs`), each a case of `WholeWindow`, and the start is still a start, bounded by
`StartConfig::with_attach_limit`: the run judges each event it hands out against it (`run::judged`). The start retries
nothing, but a Server lost between answering and its first Settings is followed through the client's own recovery,
which may launch the carried `shaman` again for one that crashed, within that limit; one still not attached at the
limit fails, the client let go of with its recovery. A Manual stop (`StartEvent::Stopped`) and a Server of another
release (`StartEvent::AnotherRelease`) are not failures: either ends the run whenever it lands, starting or attached,
lets go of the client, and stands the window in its own state. A run that fails once attached stands the window in a
failure of its own words, with "Try again": where its client stopped, "Shaman lost its connection to its server", and
the next run attaches the Session the model still has open again; where the open Session's own stream sent what this
app cannot read, "Shaman couldn't go on reading this session", and "Try again" leaves that Session for the list, from
which the reader may open it again. When a start has attached is decided once, by `run::Attaching`, which the run and
the window both ask. `run`'s tests drive it over a client whose lifecycle they feed
(`ManagedClient::fed_by`). Every timing the window waits on is in its `Timings`, and a test passes time as the `dt` of
its frames.

[`src/model.rs`](src/model.rs) is how a handed event lands in the model and is answered, and what a reader's act asks;
its head says what of the runtime's contract it keeps, and what it leaves to later surfaces. What the window draws reads
the model in place: the Sidebar ([`src/sessions.rs`](src/sessions.rs)), whose shelves, their order and a row's words
are the model's `sidebar::shelves` and `sidebar::words`, the TUI's too, laid out at the density `sidebar.rowDensity`
chooses; the open Session's Transcript as the rows the model keeps, one a unit with a key and a revision but for a Turn
Fold's work, which opens into the fold's row and into a row for each later run of it, there open or shut
([`src/transcript.rs`](src/transcript.rs), whose head says how each unit is drawn, together with the Working Indicator);
and the composer over the model's draft for the Session in view, whose keys its field's own hook takes
([`src/composer.rs`](src/composer.rs)). With none open, the main view is the Landing, the composer in its middle, or the
Provisional Session its first Prompt shows until the Server answers ([`src/landing.rs`](src/landing.rs), whose head says
where the Landing stands and how the window asks its Server for it). What a Remote does not allow this side, and the
words for it, are the model's too (`ClientModel::access_on`); [`src/restricted.rs`](src/restricted.rs) draws the line
in the composer's place and the marks that say so, for every view to use. A command's chord is the one the model's command
catalog declares for a window, matched by [`src/chords.rs`](src/chords.rs) wherever the keys are. When a Session on its
way open
says it is loading is the model's too: the window wants the runtime to wake it as that Session's quiet time ends
(`Wants::opening_loading`), and a test hands it `RuntimeEvent::OpeningLoadingDelayElapsed` itself, setting the quiet
time to pass at once (`ClientModel::set_opening_loading_delay`) where it waits on none. They stand in the window's three
panes ([`src/layout.rs`](src/layout.rs)), on Rune's `SplitView`: the Sidebar, the main view under the band, which holds
the open Session's header from the model ([`src/band.rs`](src/band.rs)), and the Aside ([`src/aside.rs`](src/aside.rs)).
What the window opens with, its frame, both panes' widths, which show and the form it paints in, is one value made by
one function, `layout::opening`, from the Settings and the OS; the window takes what it makes of the Server's Settings
as they first arrive (`Window::take_opening`), and nothing else sets any of it at start.

A fixture-fed test drives all of that with no Server and no tokio: `testing::running` begins a run on a `Replier` of
the test's own, `testing::hand` lands an event as the run would hand it (`Handed::for_tests`, the runtime's
`test-support`), and `testing::asked` reads what the window replied. `src/transcript/tests.rs` is the shape.

The Issues browser's fixture-fed tests ([`src/issues/tests.rs`](src/issues/tests.rs)) answer what the window asks from a
[`World`](src/fixtures/issues.rs) of issues, which its scenes are posed from too: a test changes the world, presses what
is drawn, and reads what was asked and what is then drawn.

The work on pull requests ([`src/pr.rs`](src/pr.rs), whose head says where each part of it stands) is tested the same
way ([`src/pr/tests.rs`](src/pr/tests.rs)), from a [`World`](src/fixtures/pr.rs) of its own. A git action is begun only
where its reader was shown all it would do: the dialog's foot reports as Rune draws the plan whole
(`Window::plan_seen`), and the window tells the model no sooner. Whatever is added to that foot stands inside what is
measured (`actions::has_room`), so a window too small for it says so and begins nothing.

[`src/served.rs`](src/served.rs) runs the window against a real Server in the test's own process, on a Channel of its
own, whose one Provider is scripted: the start attaches and hands its client to the run, and each event lands in a
headless window on the test's thread, from a Session listed to a Prompt the Agent answers drawn at the foot. It is a
test of the library's own rather than beside `tests/server.rs` because it drives the window, its model and its test
helpers, which are the crate's alone and would otherwise be made public for it. Its issues test
([`src/served/issues.rs`](src/served/issues.rs)) stands the suites' fake GitHub (`tests/support/fake_github.rs`, in the
repo's root) behind that Server. Its pull requests test
([`src/served/pull_requests.rs`](src/served/pull_requests.rs)) does too, over a real clone of a bare repository. Linking a Server into the library's
test executable makes macOS's linker note the size of its unwind tables, which `src/lib.rs` allows there alone, with
its reason.

`tests/server.rs` runs the start against real Servers, each on a Channel of the test's own and never `debug` or the
release Channel. Its executable is also the `shaman` the start launches: given `__server` it serves the Channel it is
named, as `shaman __server` does, which is why it has a harness of its own (`harness = false`) answering what nextest
and `cargo test` ask. A Server one of its tests starts is stopped as the test ends. The harness refuses any argument
it does not take, so a run it cannot honour fails rather than passing by running nothing.

`tests/macos_visual_webview.rs`, `tests/windows_visual_webview.rs`, and `tests/linux_visual_webview.rs` use the same
`harness = false` pattern so the native macOS `WKWebView`, Windows WebView2, and Linux visual host capability,
isolation, focus, clipping, overlay, scaling, live `--shaman-*` theme update, live viewport PNG capture (including
mutated controls, SVG, Canvas, WebGL, independent windows, and chrome exclusion), fallback, and restart verifications
run directly on `fn main()` (the real AppKit main thread on macOS, the Win32 UI STA thread on Windows, or the Linux
main thread) — and in `desktop.yml` on their respective runners — while listing zero tests on other platforms.

## What the crate holds to

- **No Rune type appears outside this crate**, and there is no layer over Rune inside it: views use Rune and its kit
  directly.
- **The platform is a value** ([`Platform`](src/platform.rs)) the view reads, taken from the build by default and set
  by a scene or a test, so every machine draws and tests all three layouts. `cfg` is kept for where an OS is called.
  Where the platform laid out for is the one running, the room the window's controls take is what Rune reports
  (`Cx::chrome_insets`, which a test sets with `Runtime::set_chrome_insets`); for another platform it is that
  platform's room at rest, which a test on each platform holds to Rune's report there.
- **Each OS service the app calls goes through an interface of its own** in [`src/os.rs`](src/os.rs), with the one
  implementation that calls Rune or the OS and a recording stand-in a test hands the app instead, then asks what was
  requested of it. A stand-in is compiled where the scenes are, in debug and test builds and never in a release, so a
  scene whose handlers reach a service can be handed one too. The single-instance claim, the App icon handed to Rune,
  revealing a file, saving exported files through a native Save dialog (`SaveFile`), the clipboard (text and PNG images
  via `Clipboard::copy_image`), opening a link in the system's browser, the OS's light or dark appearance (read for
  "system", and forced on the native frame for a pinned form), quitting, updating the macOS menu bar (`MenuBar`),
  posting and withdrawing Notifications (through one process-wide `NotificationPoster` keyed by top-level Session,
  behind `OsNotifications`), hosting isolated interactive HTML visuals inside Rune `NativeView` slots (`VisualHost`,
  backed by `WKWebView` on macOS in `src/visuals/macos.rs`, WebView2 on Windows in `src/visuals/windows.rs`, and
  `LinuxVisualHost` on Linux in `src/visuals/linux.rs`, failing closed to the stored still and text alternative on
  unavailable or unsafe hosts — on the pinned Rune, Linux `NativeView` uses an unbacked stub so all Wayland
  (`WAYLAND_DISPLAY` / `WAYLAND_SOCKET`), XWayland, X11 (`DISPLAY`), and headless Linux configurations currently use
  still/text fallback, and `src/visuals/linux.rs` additionally enforces Wayland clipped-subsurface, WebKitGTK 6.0 / 4.1
  runtime, and bubblewrap + `xdg-dbus-proxy` + user-namespace sandbox checks while unconditionally refusing
  `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS` whenever set to anything other than `"0"`), and what the OS says of
  the path the app runs from are there (`Services` holds the ones a window reaches); files dropped in join them. A menu
  a
  secondary press opens is Rune's own (`Tx::popup_menu`), which a headless runtime holds open for a test to read
  (`Runtime::popup_menu`) and answer (`Runtime::resolve_popup`); its "Copy" writes through the app's clipboard. ⌘C
  (Ctrl+C off a Mac) on a selection in the Transcript does too while the composer's field holds the keys, as it does
  whenever nothing is over the window: a focused field takes the chord before Rune's own copy of a selection would, so
  the composer's key hook copies the Transcript's selection, its text, where the field has none of its own selected
  (`src/composer.rs` says why its HTML is not copied beside it). With no field focused Rune copies a selection on that
  chord itself, joining its texts as a selection group joins them; an app taking the chord in its own `on_key` would
  take it from every text field too. A headless runtime never writes the system clipboard, and a test reads what a
  selection copies with `Runtime::selected_text`, or what the composer's hook copied from the recording clipboard. What the OS says of a
  path is only read, so its stand-in, `PosedPaths`, answers as a test poses it and records nothing.
- **Nothing a window shows is held in a static** or in the process: it is in `Window`, Rune's state for the window, its
  model among it. The process holds only what there is one of however many windows are open, such as the Server's
  start and the run it hands its client to.
- **What is not a window's is the model's.** Which rows a Transcript has, what each is keyed by and when it is drawn
  again are `shaman-client-model`'s, where the TUI can read them too; how tall a row is and where the reader is
  scrolled to are Rune's.
- **Only [`src/theme.rs`](src/theme.rs) builds a kit or a colour**, and no code but a test's reads the OS's accent
  colour: its module doc says what a view draws in instead, and [`tests/source.rs`](tests/source.rs) holds every Rust
  file of the crate to it.
- **A released executable** has Rune's `tooling` feature off, so it takes none of Rune's flags and refuses every
  argument, and holds no scenes and no fake state. A debug build is a console executable on Windows so `--snap` and
  `--tree` print; a release build is a windows-subsystem one.

## The App icon

The App icon, Shaman's mark on a fill, and every form of it are in `assets/icon/` in the repo's root, whose
`README.md` says which files are sources and which are derived. Whoever changes the artwork edits only the sources,
runs `scripts/app-icon.sh` on a Mac with Xcode 26 or newer and commits what it wrote; a build only copies them. A run
always rewrites `Assets.car`, and a diff in it alone is not a change. The `.ico` holds seven sizes where the spec lists
five: 64 and 128 px join them so that Rune finds a bitmap at the 128 px it loads for the taskbar and Alt+Tab, as the
script's header says.

How the app takes them is in the head docs of [`build.rs`](build.rs) (Windows: the `.ico` and
[`windows/app.manifest`](windows/app.manifest) linked in) and [`src/app_icon.rs`](src/app_icon.rs) (what the running
app hands Rune on each platform), in [`linux/ai.shaman.desktop.desktop`](linux/ai.shaman.desktop.desktop) (the Linux
desktop entry), and in `scripts/package-desktop.sh` (which builds the release packages on all three platforms and, on a
Mac, the ad-hoc signed development bundle `scripts/desktop-dev.sh` asks for). The app's lowest macOS is named once, by
[`macos/minimum-version.sh`](macos/minimum-version.sh). Hands-on release and accessibility checks live in
`docs/desktop-walks.md`.

## Rune's pin

Shaman stays on one git revision of Rune's `dev` branch. Every Rune line in this crate's `Cargo.toml` names it, `rune`,
`rune-kit`, and `rune-notify` beside it (so a bump rewrites more lines than the spec counts), and so does every Rune git
entry in `[patch.crates-io]` in the workspace's root `Cargo.toml`, which Rune needs because Cargo does not inherit a
dependency's patches. Rune's git patches are exactly the list in Rune's root `Cargo.toml` at that revision.
`ci/check-rune-pins.sh` checks all of this with `ci/check_rune_pins.py`, a copy of Rune's own
`scripts/check_rune_pins.py`. Beside Rune's git pins, root `[patch.crates-io]` carries only ADR-0121's three maintained
narrow local path patches (`rustls`, `noq-proto`, `noq`; see `docs/quic-dependency-patches.md`), and nobody edits
`Cargo.lock` by hand: a resolve that would need it is fixed at its cause or with `cargo update --precise`.

Rune's manifests understate what it needs, and its own `Cargo.lock` is the truth. So every crate both locks hold is
raised to at least Rune's version, and every crate only Rune brings in is held at Rune's version. A crate only Rune
brings in is one the lock's graph does not reach from a workspace member other than this crate.

### When it moves

Weekly while the first cut is being built, and whenever the app needs a fix of Rune's sooner; once the first cut ships,
only with a reason. A bump is started by hand, to the newest commit on Rune's `dev` whose own CI passed: every workflow
`gh run list -R anomalyco/rune --branch dev --event push` lists for that commit has finished as `success`, and one still
running has not passed. The pin moves only forward. A failed bump is not retried at an older revision and not bisected
unless the user asks.

### The steps

1. **Before the pin moves**, on the Mac, at the pin as committed: every scene's picture in both forms, taken with the
   smoke into a directory of its own, and the frame-cost harness's medians, from a release build. The harness is an
   ignored test of this crate's, [`src/frame_cost.rs`](src/frame_cost.rs), that streams a long Message and scrolls a
   long Transcript and a long issue's thread through the headless runtime, as `tests/transcript_perf.rs` is for the TUI:
   `cargo nextest run --release -p shaman-desktop --run-ignored only frame_cost --no-capture`.
2. **`scripts/bump-rune.sh <rev>`.** Its header says what it does, in order, and what each exit status means.
3. **The toolchain.** Where the script says Rune's toolchain is above Shaman's, or that it cannot compare the two,
   `rust-toolchain.toml` is settled first, in a commit of its own.
4. **What it left.** Each line marked `[new]` is a judgement. A crate that would not move, or an edge Cargo did not
   bring back, is picked with Cargo as "The lock" says, and the script run again with the same revision, which marks
   the same things new until they are gone. A difference that stands for a reason joins the list under "The lock",
   with its reason, in the same change.
5. **Read what changed.** Rune's changelog entries say what may move the app's output without a change here. Where the
   script says Rune's `crates/rune/src/platform/preferences.rs` changed, read that `resolve_linux_dark` there still
   resolves a Linux desktop whose portal does not answer to dark: the app's "a Linux desktop with no portal reads dark"
   is Rune's decision, held by Rune's own test of it and nothing of Shaman's.
6. **Build it.** Every check under "The checks", at the new pin. An API break is fixed in this crate in the same change.
7. **After the pin moves**, on the Mac: the pictures and the medians again, as in step 1, and each pair of pictures
   looked at.
8. **The pull request** says the revisions moved from and to, what the script left and why each stands, what the
   pictures showed, and the medians before and after beside those of the previous bump's. It lands once `desktop.yml`
   and `build.yml` pass on every runner they run on.

### Where Rune breaks or lacks something

A cheap workaround in this crate, with a comment naming what removes it. Otherwise the bump is dropped and the pin
stays: an agent stops there and hands over which check failed, on which platform, and a drafted issue with the smallest
reproduction it could make, and opening the issue upstream is a person's to do. Only where it blocks a release and
upstream has not answered: a fork, made by a person, with every one of the pin's lines pointing at it, dropped at the
first upstream revision that carries the fix (the script knows only Rune's own repository, so that person writes the
fork's lines). The choice of framework returns to the user if Rune is archived, changes its licence, or leaves one of
the three platforms broken at every revision for a month.

### The lock

A `cargo update --precise` moves more than the crate it names. Where a crate's requirement spans several lines
(`windows-sys = ">=0.52, <0.62"`, `getrandom = ">=0.3, <0.5"`) and the lock holds more than one of them, Cargo picks
the edge again on every resolve, so an update of one crate can move another crate's edge from one line to the other
with no version changing. Compare the lock's edges, not only its versions: every crate this lock and Rune's both hold
should depend on the same lines as in Rune's lock, and every crate the lock held before should keep its edges unless
Rune's lock asks otherwise. Where one has moved, `cargo update -p <crate>@<version> --precise <version>` on the
dependency it moved to, or on the crate, makes Cargo pick it again; the script searches this way, and lists an edge
Cargo moves between two lines at every pick, as `spellbook`'s to `hashbrown` did while the pin was first made. Crates
that pin each other exactly, as the `wasm-bindgen` family does, move only together.

These stand apart from Rune's lock, each for its reason, and the script lists them on every run:

- `unicode-width` stays at 0.2.0 below Rune's 0.2.2, and `codespan-reporting` depends on it there. `ratatui` 0.29, the
  TUI's, requires exactly 0.2.0, as Shaman's own manifest does for the widths the TUI measures with; it moves when
  `ratatui` does.
- `wasm-bindgen` and the crates that pin it exactly (`js-sys`, `web-sys`, `wasm-bindgen-futures` and its macros) stand
  one patch above Rune's 0.2.129, since Cargo can only move them together. Nothing native builds them.
- `rustix` 0.38 depends on `windows-sys` 0.52 where Rune's lock has 0.59: no crate this workspace builds asks for
  0.59, so the lock does not hold it, and `rustix`'s range lands on the 0.52 it already holds.
- `bstr` stands at 1.14.0 above Rune's 1.13.1: `similar`, the root package's, brings it in through an optional
  dependency the lock holds, so it is a crate the rest of the workspace builds and the floor is all the rule asks.
- `tungstenite` is held at 0.29 alone, where Rune's lock holds 0.28 for `dioxus-devtools`, which nothing here builds.

`iana-time-zone`, which Rune's lock does not hold, depends on `windows-core` 0.62, where Shaman's lock had 0.61 before
Rune: 0.61 left the lock with the crates raised to Rune's versions, and 0.62 is the one Rune's lock holds.
