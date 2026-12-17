//! Main-thread Linux visual host capability, fallback, scrolling/clipping,
//! overlay, theme, and isolation smoke verification (`#1230`).
//!
//! Mirrors `tests/macos_visual_webview.rs` and `tests/windows_visual_webview.rs`
//! using `harness = false` so the Linux smoke check runs directly on `fn main()`
//! on Linux debug builds — while answering nextest's and `cargo test`'s
//! `--list --format terse` / `--exact` protocol and listing zero tests on macOS,
//! Windows, and release builds.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;

#[cfg(all(target_os = "linux", debug_assertions))]
const TESTS: &[(&str, fn())] = &[(
    "linux_visual_host_checks_capabilities_clipping_overlays_isolation_and_fallback",
    linux_visual_host_checks_capabilities_clipping_overlays_isolation_and_fallback,
)];

#[cfg(not(all(target_os = "linux", debug_assertions)))]
const TESTS: &[(&str, fn())] = &[];

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    run(&arguments)
}

/// What a run of the tests was asked for, as libtest takes it.
#[derive(Default)]
struct Asked<'a> {
    list: bool,
    ignored: bool,
    exact: bool,
    filters: Vec<&'a str>,
}

/// Reads what nextest and `cargo test` pass, refusing anything unknown rather than silently
/// running nothing and succeeding.
fn asked(arguments: &[String]) -> Result<Asked<'_>, String> {
    let mut asked = Asked::default();
    let mut arguments = arguments.iter().map(String::as_str);
    while let Some(argument) = arguments.next() {
        let (flag, attached) = match argument.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (argument, None),
        };
        let mut value = || attached.or_else(|| arguments.next());
        match flag {
            "--list" => asked.list = true,
            "--ignored" => asked.ignored = true,
            "--exact" => asked.exact = true,
            "--include-ignored" | "--nocapture" | "--quiet" | "-q" | "--show-output" => {}
            "--format" => match value() {
                Some("terse") => {}
                other => return Err(format!("--format {other:?} is not one this harness writes")),
            },
            "--test-threads" => match value().map(str::parse::<usize>) {
                Some(Ok(_)) => {}
                other => return Err(format!("--test-threads takes a number, not {other:?}")),
            },
            filter if !filter.starts_with('-') => asked.filters.push(filter),
            unknown => return Err(format!("this harness does not take {unknown:?}")),
        }
    }
    Ok(asked)
}

/// Lists or runs the tests as libtest would. On Linux debug builds, every test runs directly on
/// `fn main()`; on macOS, Windows, and release builds `TESTS` is empty so `--list` prints nothing
/// and exits 0.
fn run(arguments: &[String]) -> ExitCode {
    let asked = match asked(arguments) {
        Ok(asked) => asked,
        Err(refused) => {
            eprintln!("{refused}");
            return ExitCode::from(2);
        }
    };
    if asked.list {
        if !asked.ignored {
            for (name, _) in TESTS {
                println!("{name}: test");
            }
        }
        return ExitCode::SUCCESS;
    }
    if asked.ignored {
        return ExitCode::SUCCESS;
    }
    let chosen = |name: &str| {
        asked.filters.is_empty()
            || asked.filters.iter().any(|filter| {
                if asked.exact {
                    name == *filter
                } else {
                    name.contains(filter)
                }
            })
    };
    let mut failed = Vec::new();
    for (name, test) in TESTS.iter().filter(|(name, _)| chosen(name)) {
        println!("test {name} ...");
        if catch_unwind(AssertUnwindSafe(test)).is_err() {
            failed.push(*name);
        }
    }
    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        println!("failed: {failed:?}");
        ExitCode::from(101)
    }
}

#[cfg(all(target_os = "linux", debug_assertions))]
fn solid_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("write PNG header");
    let pixels: Vec<u8> = rgb
        .into_iter()
        .cycle()
        .take((width * height * 3) as usize)
        .collect();
    writer.write_image_data(&pixels).expect("write PNG pixels");
    drop(writer);
    bytes
}

#[cfg(all(target_os = "linux", debug_assertions))]
fn linux_visual_host_checks_capabilities_clipping_overlays_isolation_and_fallback() {
    let png = solid_png(4, 4, [0x22, 0x77, 0xcc]);
    if let Err(err) = shaman_desktop::verify_linux_visual_host_on_main_thread(&png) {
        panic!("Linux visual host smoke verification failed: {err}");
    }
}
