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
# Each must exit 0 and write a picture that is not blank. Needs a GPU adapter; on Linux, `mesa-vulkan-drivers` does.
SHAMAN_DESKTOP_PICTURES=/tmp/desktop-pictures \
  cargo nextest run --locked -p shaman-desktop --run-ignored only -E 'binary(smoke)'

# The release executable refuses every argument, Rune's own flags included (its `tooling` feature is off).
cargo nextest run --locked --release -p shaman-desktop -E 'binary(arguments)'

# Rune's pin agrees with itself (Python 3.11 or newer).
crates/shaman-desktop/ci/check-rune-pins.sh
```

`desktop.yml` runs on a pull request touching this crate, a crate it depends on, the root `Cargo.toml`, `Cargo.lock`
or `rust-toolchain.toml`. When this crate comes to depend on another crate of the workspace, add that crate to the
workflow's `paths`: `tests/workflow.rs` fails until you do.

## Running the window

```sh
cargo run -p shaman-desktop
```

A debug build serves the `debug` Channel, as `shaman` does, and `SHAMAN_CHANNEL` names another. The executable takes no
argument of its own: anything Rune does not take is refused with exit code 2 before any window opens, and a release
build, where Rune takes nothing, refuses every argument. A second launch on the same Channel hands itself to the window
already open (`rune::single_instance`) and exits.

## Scenes and pictures

A **scene** is a named state of the window: a function over [`Window`](src/window.rs), listed in `SCENES` in
[`src/scenes.rs`](src/scenes.rs). The same scenes are what `--snap` pictures and what the tests draw, so a state worth
looking at is a scene, and a test that draws it uses it by name (`scenes::scene("mac")`). The module is compiled into
debug and test builds only, so a released executable holds no scene and no fake state.

To add one, push `("name", |w| …)` onto `SCENES`, setting only what the window holds. The form (light or dark) is not
part of a scene: it is `--theme` on the command line and `Env::new(dark, scale)` in a test.

Rune's tooling is built into every debug build. Build, then find the executable under Cargo's target directory (which
may not be `./target`; `cargo metadata --format-version 1 --no-deps` names it as `target_directory`):

```sh
cargo build -p shaman-desktop
exe="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/debug/shaman-desktop"
"$exe" --list-scenes                                    # the scenes' names
"$exe" --snap out.png --scene windows --theme dark --scale 2   # one picture, 2560 by 1600 pixels
"$exe" --snap out.png --scene mac --theme light --size 960x720  # another size, in points
"$exe" --tree tree.json --scene linux                   # every element: key, role, label, text, rect, colours
```

A picture needs a GPU adapter and no display. Open the PNG to look at it (an agent reads it as an image). The smoke
above takes every scene in both forms into `SHAMAN_DESKTOP_PICTURES` at once, which is how to look at everything before
and after a change. No picture is ever compared with another, in CI or anywhere: text renders differently on each OS,
so pictures are for looking at, and tests assert on elements.

## Tests

A test drives Rune's headless `Runtime`, which needs no GPU and no display, and asserts what a reader would see: an
element found by its key, its text, where it stands against another, and what an input did to the state. Keys are part
of the view's contract; a control is also checked for its role and label, which is what a screen reader is told. No
tree is stored and compared. See `window::tests` for the shape:

```rust
let mut rt = app(Window::opening("debug".to_owned())).headless_runtime(SIZE, Env::new(dark, 2.0));
scenes::scene("windows")(&mut rt.state);
rt.frame(0.0);                                          // builds and lays out the view
let title = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("band-title")).unwrap();
let (x, y) = rt.find("band").unwrap();                  // an element's centre, to press or point at
rt.pointer_down(x, y);
rt.pointer_up(x, y);
rt.frame(1.0 / 60.0);                                   // time in a test is the dt it passes; nothing sleeps
```

`App::headless_runtime` builds the runtime as the executable's window is built, from `window::app`, so a test runs the
app's real spec. Rune's own guide to it is "Testing an app headless" in `crates/rune/README.md` of Rune's checkout
(Cargo keeps one under `~/.cargo/git/checkouts/rune-*/<rev>/`).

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
  requested of it. The single-instance claim is the first; Notifications, files dropped in, the App icon, revealing a
  file and opening a link join it.
- **Nothing a window shows is held in a static** or in the process: it is in `Window`, Rune's state for the window.
- **Colours and type come from [`src/theme.rs`](src/theme.rs)**; views build none of their own.
- **A released executable** has Rune's `tooling` feature off, holds no scenes and takes no argument. A debug build is a
  console executable on Windows so `--snap` and `--tree` print; a release build is a windows-subsystem one.

## Rune's pin

Shaman stays on one git revision of Rune's `dev` branch: the `rune` and `rune-kit` lines in this crate's `Cargo.toml`
and the eight `[patch.crates-io]` entries in the workspace's root `Cargo.toml` (`winit`, `sctk-adwaita`,
`parley_engine`, `wgpu-hal`, `naga` and three `accesskit_*` crates), which Rune needs because Cargo does not inherit a
dependency's patches. Every one names the same revision, and the patches are exactly the list in Rune's root
`Cargo.toml` at that revision; `ci/check-rune-pins.sh` checks both with `ci/check_rune_pins.py`, a copy of Rune's own
`scripts/check_rune_pins.py`. Shaman never adds a `[patch]` entry of its own beside Rune's, and nobody edits
`Cargo.lock` by hand: a resolve that would need it is fixed at its cause or with `cargo update --precise`.

The pin moves to the newest commit on Rune's `dev` whose own CI passed (`gh run list -R anomalyco/rune --branch dev
--event push`). Where Rune breaks or lacks something, work around it here if that is cheap, with a comment naming what
removes the workaround; anything more is a person's to decide.
