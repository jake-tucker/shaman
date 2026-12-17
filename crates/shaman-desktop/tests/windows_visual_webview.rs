//! UI-thread native Windows WebView2 visual isolation verification (`#1229`).
//!
//! Libtest always runs `#[test]` functions on worker threads even with `--test-threads=1`,
//! whereas Windows UI windows and WebView2 COM STA apartments belong on the thread owning the
//! Win32 message loop. This `harness = false` integration test binary runs directly on
//! `fn main()` on Windows debug builds — while answering nextest's and `cargo test`'s
//! `--list --format terse` / `--exact` protocol and listing zero tests on macOS and Linux.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;

#[cfg(all(target_os = "windows", debug_assertions))]
const TESTS: &[(&str, fn())] = &[
    (
        "webview2_renders_interactive_visual_handles_focus_clipping_scaling_theme_and_isolation",
        webview2_renders_interactive_visual_handles_focus_clipping_scaling_theme_and_isolation,
    ),
    (
        "webview2_live_png_capture_reflects_mutated_controls_svg_canvas_webgl_and_excludes_chrome",
        webview2_live_png_capture_reflects_mutated_controls_svg_canvas_webgl_and_excludes_chrome,
    ),
];

#[cfg(not(all(target_os = "windows", debug_assertions)))]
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

/// Lists or runs the tests as libtest would. On Windows debug builds, every test runs directly on
/// `fn main()`; on macOS, Linux, and release builds `TESTS` is empty so `--list` prints nothing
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

#[cfg(all(target_os = "windows", debug_assertions))]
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

#[cfg(all(target_os = "windows", debug_assertions))]
fn webview2_renders_interactive_visual_handles_focus_clipping_scaling_theme_and_isolation() {
    let png = solid_png(4, 4, [0x22, 0x77, 0xcc]);
    if let Err(err) = shaman_desktop::verify_windows_webview2_on_ui_thread(&png) {
        panic!("Windows WebView2 visual verification failed: {err}");
    }
}

#[cfg(all(target_os = "windows", debug_assertions))]
fn decode_rgba_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().expect("decode captured PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("PNG buffer size")];
    let info = reader.next_frame(&mut buf).expect("decode captured PNG");
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
            .collect(),
        other => panic!("unexpected captured PNG color type: {other:?}"),
    };
    (info.width, info.height, rgba)
}

#[cfg(all(target_os = "windows", debug_assertions))]
fn sample_rgb(width: u32, height: u32, rgba: &[u8], fx: f32, fy: f32) -> [u8; 3] {
    let x = ((width as f32) * fx).clamp(0.0, (width - 1) as f32) as usize;
    let y = ((height as f32) * fy).clamp(0.0, (height - 1) as f32) as usize;
    let idx = (y * width as usize + x) * 4;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2]]
}

#[cfg(all(target_os = "windows", debug_assertions))]
fn assert_rgb_near(label: &str, actual: [u8; 3], expected: [u8; 3]) {
    let diff = actual
        .iter()
        .zip(expected.iter())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0);
    assert!(
        diff <= 20,
        "{label}: expected RGB near {expected:?}, got {actual:?} (max channel diff {diff})"
    );
}

#[cfg(all(target_os = "windows", debug_assertions))]
fn assert_no_chrome_magenta(label: &str, rgba: &[u8]) {
    let chrome_pixels = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 235 && px[1] < 20 && px[2] > 235)
        .count();
    assert_eq!(
        chrome_pixels, 0,
        "{label}: captured PNG must exclude surrounding Shaman chrome (found {chrome_pixels} magenta chrome pixels)"
    );
}

#[cfg(all(target_os = "windows", debug_assertions))]
fn webview2_live_png_capture_reflects_mutated_controls_svg_canvas_webgl_and_excludes_chrome() {
    let samples = shaman_desktop::verify_windows_webview2_live_capture_on_ui_thread()
        .unwrap_or_else(|err| panic!("Windows WebView2 live capture verification failed: {err}"));

    assert!(
        samples.webgl_active,
        "expected WebView2 WebGL context to be active during live PNG capture verification"
    );

    let (iw, ih, init_rgba) = decode_rgba_png(&samples.initial_png);
    let (mw, mh, mut_rgba) = decode_rgba_png(&samples.mutated_png);
    let (w2w, w2h, win2_rgba) = decode_rgba_png(&samples.window2_png);

    assert!(iw >= 300 && ih >= 200, "unexpected initial size {iw}x{ih}");
    assert_eq!((iw, ih), (mw, mh), "mutated capture kept viewport size");
    assert_eq!(
        (iw, ih),
        (w2w, w2h),
        "window 2 capture matched viewport size"
    );

    // Quadrant centers: top-left (filter control), top-right (SVG), bottom-left (2D canvas), bottom-right (WebGL/fallback).
    assert_rgb_near(
        "initial filter control",
        sample_rgb(iw, ih, &init_rgba, 0.25, 0.25),
        [220, 40, 40],
    );
    assert_rgb_near(
        "initial SVG",
        sample_rgb(iw, ih, &init_rgba, 0.75, 0.25),
        [32, 96, 208],
    );
    assert_rgb_near(
        "initial 2D canvas",
        sample_rgb(iw, ih, &init_rgba, 0.25, 0.75),
        [32, 200, 208],
    );
    assert_rgb_near(
        "initial WebGL/fallback canvas",
        sample_rgb(iw, ih, &init_rgba, 0.75, 0.75),
        [25, 140, 130],
    );

    // Mutated live state reflects changed filter, SVG, 2D Canvas, and WebGL/fallback without replaying JS.
    assert_rgb_near(
        "mutated filter control",
        sample_rgb(mw, mh, &mut_rgba, 0.25, 0.25),
        [30, 190, 60],
    );
    assert_rgb_near(
        "mutated SVG",
        sample_rgb(mw, mh, &mut_rgba, 0.75, 0.25),
        [230, 200, 32],
    );
    assert_rgb_near(
        "mutated 2D canvas",
        sample_rgb(mw, mh, &mut_rgba, 0.25, 0.75),
        [238, 120, 32],
    );
    assert_rgb_near(
        "mutated WebGL/fallback canvas",
        sample_rgb(mw, mh, &mut_rgba, 0.75, 0.75),
        [145, 45, 200],
    );

    // Window 2 independently captures the unmutated initial state.
    assert_rgb_near(
        "window 2 filter control stays initial",
        sample_rgb(w2w, w2h, &win2_rgba, 0.25, 0.25),
        [220, 40, 40],
    );
    assert_rgb_near(
        "window 2 SVG stays initial",
        sample_rgb(w2w, w2h, &win2_rgba, 0.75, 0.25),
        [32, 96, 208],
    );
    assert_rgb_near(
        "window 2 2D canvas stays initial",
        sample_rgb(w2w, w2h, &win2_rgba, 0.25, 0.75),
        [32, 200, 208],
    );
    assert_rgb_near(
        "window 2 WebGL/fallback stays initial",
        sample_rgb(w2w, w2h, &win2_rgba, 0.75, 0.75),
        [25, 140, 130],
    );

    assert_no_chrome_magenta("initial", &init_rgba);
    assert_no_chrome_magenta("mutated", &mut_rgba);
    assert_no_chrome_magenta("window 2", &win2_rgba);
    eprintln!(
        "windows_visual_webview live capture verified ({iw}x{ih}, webgl_active={})",
        samples.webgl_active
    );
}
