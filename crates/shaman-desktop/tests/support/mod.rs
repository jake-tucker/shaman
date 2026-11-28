//! Running the executable from a test.

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// How long a run that should end of itself may take before it is killed and the test fails: long enough for a debug
/// executable to start and picture a scene on a busy runner, and short of anyone mistaking a held window for a slow
/// one.
pub const DEADLINE: Duration = Duration::from_secs(120);

/// Runs `command` to its end, or kills it at [`DEADLINE`] and fails the test, so a run that opens a window or hangs
/// fails rather than holding the test, and its runner, for good.
pub fn run_to_deadline(command: &mut Command) -> Output {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the executable starts");
    let stdout = drain(child.stdout.take().expect("stdout is piped"));
    let stderr = drain(child.stderr.take().expect("stderr is piped"));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("the executable can be waited on") {
            break status;
        }
        if started.elapsed() >= DEADLINE {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{command:?} was still running after {DEADLINE:?}, so it was killed");
        }
        thread::sleep(Duration::from_millis(10));
    };
    Output {
        status,
        stdout: stdout.join().expect("stdout is read"),
        stderr: stderr.join().expect("stderr is read"),
    }
}

/// Reads a pipe to its end on a thread of its own, so a full pipe never stops the executable.
fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut read = Vec::new();
        let _ = pipe.read_to_end(&mut read);
        read
    })
}
