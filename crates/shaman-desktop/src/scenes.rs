//! The window's scenes: named states that `--snap` pictures and the tests draw, one catalogue for both.
//!
//! Compiled into debug and test builds only, so a released executable holds no scenes and no fake state. A scene sets
//! the window's state and nothing else: the form it paints in is `--theme light|dark` on the command line and
//! `Env::new(dark, scale)` in a test. `--list-scenes` names them.

use crate::platform::Platform;
use crate::window::Scene;
#[cfg(test)]
use crate::window::Window;

/// Every scene, by name. A platform's scene is named by the platform.
pub(crate) const SCENES: &[Scene] = &[
    (Platform::Mac.name(), |w| w.platform = Platform::Mac),
    (Platform::Windows.name(), |w| w.platform = Platform::Windows),
    (Platform::Linux.name(), |w| w.platform = Platform::Linux),
];

/// The scene that lays the window out for `platform`.
#[cfg(test)]
pub(crate) fn lay_out_for(platform: Platform) -> fn(&mut Window) {
    scene(platform.name())
}

/// The scene named `name`.
#[cfg(test)]
pub(crate) fn scene(name: &str) -> fn(&mut Window) {
    SCENES
        .iter()
        .find(|(scene, _)| *scene == name)
        .map(|(_, set)| *set)
        .unwrap_or_else(|| panic!("no scene named {name:?}"))
}
