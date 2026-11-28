//! The colours and type the window is drawn in: Rune's neutral kit, in the form the window paints in.
//!
//! This is the one module that builds a kit or a colour; views take what they draw in from here.

use rune_kit::Kit;

/// The kit a view draws in, in its dark form or its light one.
pub(crate) fn kit(dark: bool) -> Kit {
    Kit::neutral(dark)
}
