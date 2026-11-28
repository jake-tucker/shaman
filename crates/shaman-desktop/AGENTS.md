# The desktop app's crate

`shaman-desktop` is the desktop app: a Client of this machine's Server in a window, drawn by
[Rune](https://github.com/anomalyco/rune) (ADR-0083). This file says how to draw a scene, take its picture and run the
crate's checks, and what the crate holds to. The spec behind it is jake-tucker/shaman#824, "D. The app's frame" and
"Testing Decisions".

## The checks

The crate is a workspace member but not a default member, so the workspace's own checks (`cargo clippy --all-targets`,
`cargo nextest run`) build none of Rune and none of this crate. Check it by name:

```sh
cargo clippy --locked -p shaman-desktop --all-targets -- -D warnings
cargo nextest run --locked -p shaman-desktop
```

`cargo fmt --check` covers it with the rest of the workspace. The first build of Rune and its graphics stack takes a
few minutes; later ones are quick. On Linux, building needs `libxkbcommon-dev` and `libwayland-dev`.

Two more checks run in CI (`.github/workflows/desktop.yml`) and can be run by hand:

```sh
# The smoke: every scene pictured light and dark by the debug executable, through the GPU (Metal, D3D12, Vulkan).
# Each must exit 0 and write a picture that is not blank.
SHAMAN_DESKTOP_PICTURES=/tmp/desktop-pictures \
  cargo nextest run --locked -p shaman-desktop --run-ignored only -E 'binary(smoke)'

# The argument tests against a release build, which is what ships.
cargo nextest run --locked --release -p shaman-desktop -E 'binary(arguments)'

# Rune's pin agrees with itself. Needs Python 3.11 or newer: `PYTHON=/path/to/python3.12` names one where `python3`
# is older.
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

The Channel is chosen as `shaman` chooses it (`Channel::chosen` in `shaman-managed-client`): `SHAMAN_CHANNEL`, else
`debug` in a debug build. The app reaches the Channel's Server as the TUI does (`ManagedClientConfig::for_this_user`),
so the two share one Server, and a development build on the `debug` Channel replaces a Server of another build there,
the one its user works in: name a Channel of your own for any run, and stop its Server when done. The executable takes
no argument of its own: anything Rune does not take is refused with exit code 2 before any window opens. A second
launch on the same Channel hands itself to the window already open (`rune::single_instance`) and exits.

## Scenes and pictures

A **scene** is a named state of the window: a function over [`Window`](src/window.rs), listed in `SCENES` in
[`src/scenes.rs`](src/scenes.rs). The same scenes are what `--snap` pictures and what the tests draw, so a state worth
looking at is a scene, and a test that draws it uses it by name (`scenes::scene("mac")`). The module is compiled into
debug and test builds only.

A scene never reaches a Server. A run that names one, headless or in a window (`"$exe" --scene start-failed`, with no
`--snap`), claims no instance and starts nothing (`launch::poses`), so the window stays as the scene set it and no
Server on any Channel is attached to, started or replaced.

To add one, push `("name", |w| …)` onto `SCENES`, setting only what the window holds. The OS's form (light or dark) is
not part of a scene: it is `--theme` on the command line and `Env::new(dark, scale)` in a test, and the window paints in
it unless the Settings a scene sets pin a form (`pinned-light`, `pinned-dark`, a form pinned against `--theme`'s). Nor
is the theme: it is the window's own (`Window::theme`), and a test draws a scene in another by setting it, as
`theme::tests` draws one in `ODD`.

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
```

A picture needs a GPU adapter (on Linux, `mesa-vulkan-drivers` is one) and no display. Open the PNG to look at it (an
agent reads it as an image). The smoke above takes every scene in both forms into `SHAMAN_DESKTOP_PICTURES` at once,
which is how to look at everything before and after a change. No picture is ever compared with another, in CI or
anywhere: text renders differently on each OS, so pictures are for looking at, and tests assert on elements.

## Tests

A test drives Rune's headless `Runtime`, which needs no GPU and no display, and asserts what a reader would see: an
element found by its key, its text, where it stands against another, and what an input did to the state. Keys are part
of the view's contract; a control is also checked for its role and label, which is what a screen reader is told. No
tree is stored and compared. `window::tests` has the shape: `drawn(platform, dark)` builds the runtime from the window
as it opens, lays it out for a platform with that platform's scene and frames it once, and `element(&rt, key)` finds
what was drawn:

```rust
fn drawn(platform: Platform, dark: bool) -> Runtime<Window> {
    let (start, _) = StartRequests::channel();
    let window = Window::opening(Channel::new("debug").unwrap(), start, Services::recording().0);
    let size = window.size;
    let mut rt = app(window).headless_runtime(size, Env::new(dark, 2.0));
    scenes::lay_out_for(platform)(&mut rt.state);
    rt.frame(0.0); // builds and lays out the view
    rt
}

let rt = drawn(Platform::Windows, false);
let title = element(&rt, "band-title"); // its rect, text, role, label, colours
```

To act on what is drawn, `rt.find(key)` gives an element's centre to press with `rt.pointer_down(x, y)` and
`rt.pointer_up(x, y)`, and `rt.frame(1.0 / 60.0)` moves time on: time in a test is the `dt` it passes, so nothing
sleeps.

A scene applied once the runtime has framed goes through `rt.update(|window, _| scene(window))`, as does any change a
test makes to state the view reads: Rune draws again only for a change it is told of. An element that has left the view
is still reported while it animates out, with `exiting` set; a test asking what is drawn passes it over.

`App::headless_runtime` builds the runtime as the executable's window is built, from `window::app`, so a test runs the
app's real spec. Rune's own guide to it is "Testing an app headless" in `crates/rune/README.md` of Rune's checkout
(Cargo keeps one under `~/.cargo/git/checkouts/rune-*/<rev>/`).

### Where the window's Server comes from

The Server's start belongs to the process (`src/start.rs`): a tokio runtime on a thread of its own connects through
`shaman-managed-client` and hands each `StartEvent` to the window by `AppHandle::update`, into `Window::land`, the one
function every event reaches the window through. A test calls `land` itself, through `rt.update`, feeding the window
what a start would say; `whole_window`'s tests are the shape. The window asks for a start again through the
`StartRequests` it holds, and a test keeps the receiving end to see what was asked. Until the Server has answered and
its Settings have arrived the window is in a whole-window state (`src/whole_window.rs`); a later state joins as a case
of `WholeWindow`. Until then the start is still a start, and nothing recovers by itself: a Server stopped, lost or quiet
for `StartConfig::with_attach_limit` before its Settings fails it, and the client is let go of with its recovery.
`follow` reads the Server through `Events`, so `start`'s tests drive it with a scripted stand-in. Every timing the
window waits on is in its `Timings`, and a test passes time as the `dt` of its frames.

`tests/server.rs` runs the start against real Servers, each on a Channel of the test's own and never `debug` or the
release Channel. Its executable is also the `shaman` the start launches: given `__server` it serves the Channel it is
named, as `shaman __server` does, which is why it has a harness of its own (`harness = false`) answering what nextest
and `cargo test` ask. A Server one of its tests starts is stopped as the test ends. The harness refuses any argument
it does not take, so a run it cannot honour fails rather than passing by running nothing.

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
  scene whose handlers reach a service can be handed one too. The single-instance claim, revealing a file, the
  clipboard and the OS's light or dark appearance (read for "system", and forced on the native frame for a pinned form)
  are there (`Services` holds the ones a window reaches); Notifications, files dropped in, the App icon and opening a
  link join them.
- **Nothing a window shows is held in a static** or in the process: it is in `Window`, Rune's state for the window. The
  process holds only what there is one of however many windows are open, such as the Server's start.
- **Only [`src/theme.rs`](src/theme.rs) builds a kit or a colour.** The view builds what it draws in, `Styles` (Rune's
  kit whole, the syntax theme, the Markdown style and the 16 ANSI colours), with `theme::styles` from the window's
  theme and form each time it runs, and views read Rune's role names off it (`kit.c.text_muted`). Taking a theme's
  colour at an alpha (`.alpha(0.5)`) is not building one. A test in `theme::tests` reads every file of `src` and
  `tests` and fails on any but the theme's that builds a kit or a colour, and on any that reads the OS's accent colour,
  which the app does not follow; its doc names the ways of building one it knows. A second theme, `theme::tests::ODD`,
  exists only in tests, so the seam carries two.
- **A released executable** has Rune's `tooling` feature off, so it takes none of Rune's flags and refuses every
  argument, and holds no scenes and no fake state. A debug build is a console executable on Windows so `--snap` and
  `--tree` print; a release build is a windows-subsystem one.

## Rune's pin

Shaman stays on one git revision of Rune's `dev` branch. Every Rune line in this crate's `Cargo.toml` names it, `rune`
and `rune-kit` beside it (so a bump rewrites more lines than the spec counts), and so does every `[patch.crates-io]`
entry in the workspace's root `Cargo.toml`, which Rune needs because Cargo does not inherit a dependency's patches. The
patches are exactly the list in Rune's root `Cargo.toml` at that revision. `ci/check-rune-pins.sh` checks all of this
with `ci/check_rune_pins.py`, a copy of Rune's own `scripts/check_rune_pins.py`. Shaman never adds a `[patch]` entry of
its own beside Rune's, and nobody edits `Cargo.lock` by hand: a resolve that would need it is fixed at its cause or with
`cargo update --precise`.

Rune's manifests understate what it needs, and its own `Cargo.lock` is the truth. So every crate both locks hold is
raised to at least Rune's version, and every crate only Rune brings in is held at Rune's version.

A `cargo update --precise` moves more than the crate it names. Where a crate's requirement spans several lines
(`windows-sys = ">=0.52, <0.62"`, `getrandom = ">=0.3, <0.5"`) and the lock holds more than one of them, Cargo picks
the edge again on every resolve, so an update of one crate can move another crate's edge from one line to the other
with no version changing. Compare the lock's edges, not only its versions: every crate this lock and Rune's both hold
should depend on the same lines as in Rune's lock, and every crate the lock held before should keep its edges unless
Rune's lock asks otherwise. Where one has moved, `cargo update -p <crate>@<version> --precise <version>` on the crate
or on the dependency it moved to makes Cargo pick it again. These stand apart from Rune's lock, each for its reason:

- `unicode-width` stays at 0.2.0 below Rune's 0.2.2, and `codespan-reporting` depends on it there. `ratatui` 0.29, the
  TUI's, requires exactly 0.2.0, as Shaman's own manifest does for the widths the TUI measures with; it moves when
  `ratatui` does.
- `wasm-bindgen` and the crates that pin it exactly (`js-sys`, `web-sys`, `wasm-bindgen-futures` and its macros) stand
  one patch above Rune's 0.2.129, since Cargo can only move them together. Nothing native builds them.
- `rustix` 0.38 depends on `windows-sys` 0.52 where Rune's lock has 0.59: no crate this workspace builds asks for
  0.59, so the lock does not hold it, and `rustix`'s range lands on the 0.52 it already holds.
- `iana-time-zone` depends on `windows-core` 0.62, where Shaman's lock had 0.61 before Rune: 0.61 left the lock with the
  crates raised to Rune's versions, and 0.62 is the one Rune's lock holds.

The pin moves to the newest commit on Rune's `dev` whose own CI passed (`gh run list -R anomalyco/rune --branch dev
--event push`). Where Rune breaks or lacks something, work around it here if that is cheap, with a comment naming what
removes the workaround; anything more is a person's to decide.
