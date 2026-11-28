//! The desktop app's executable, `shaman-desktop`. Everything it does is in the library; see its docs.

// A release build on Windows is a windows-subsystem executable, which opens no console beside its window. A debug build
// stays a console one, so Rune's `--snap`, `--tree` and `--list-scenes` still print.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    shaman_desktop::main()
}
