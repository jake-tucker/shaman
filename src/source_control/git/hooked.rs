//! A Git command that runs the user's hooks, watched as it runs. Git itself
//! says when each of its hooks starts and ends, through the events it traces
//! (`GIT_TRACE2_EVENT`) to a file of the command's own, read as it grows; what
//! a hook writes comes down the command's own output between the two.
use super::*;
use crate::{
    process_tree::{Descendants, ProcessTree},
    protocol::GitHookStream,
    source_control::{HookEvent, HookWatch},
};
use tokio::io::{AsyncRead, AsyncReadExt as _};

/// How often the file Git traces its hooks to is read, where nothing the
/// command writes has it read sooner.
const TRACE_READ_EVERY: Duration = Duration::from_millis(20);
/// How long nothing more must come of a hook that ended before it is said to
/// have: what it wrote may still be on its way.
const HOOK_SETTLES: Duration = Duration::from_millis(15);
/// How long what a command left running may hold its output open past its own
/// end before it is read no further.
const OUTPUT_LINGERS: Duration = Duration::from_millis(250);
/// How long Git is given to end at a Ctrl-C before its hooks are asked to.
#[cfg(windows)]
const GIT_HEEDS_WITHIN: Duration = Duration::from_millis(500);
/// How long Git is waited for once it has been taken down.
const ENDS_WITHIN: Duration = Duration::from_secs(5);
/// The longest one line of output is kept.
const LINE_BYTES: usize = 8 * 1024;
/// How much of what Git itself said is kept, of its last lines.
const SAID_BYTES: usize = 8 * 1024;

/// How a command watched came out.
pub(super) struct Watched {
    /// Whether Git succeeded; none where it was stopped before it ended.
    pub(super) success: bool,
    pub(super) stopped: Option<Stopped>,
    /// What it wrote to its standard output, whole up to a bound.
    pub(super) stdout: String,
    /// The end of what it said on standard error.
    pub(super) said: String,
    /// The last hook that failed, and the code it ended with.
    pub(super) failed_hook: Option<(String, i64)>,
    /// The lock files it was stopped before it, or what it started, put away.
    pub(super) locks_left: Vec<PathBuf>,
}

/// Why a command was stopped before it ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Stopped {
    Cancelled,
    TimedOut,
}

/// Bytes read into lines, each handed on as it ends. A carriage return
/// begins the line again, as a terminal shows a progress bar.
#[derive(Default)]
struct Lines {
    line: Vec<u8>,
    /// Whether the line outgrew [`LINE_BYTES`], so the rest of it is let go.
    cut: bool,
    /// Whether the last byte was a carriage return, which what comes next
    /// says the meaning of: part of a line break, or the line begun again.
    returned: bool,
}

impl Lines {
    fn take(&mut self, bytes: &[u8], mut each: impl FnMut(String)) {
        for byte in bytes {
            let returned = std::mem::replace(&mut self.returned, *byte == b'\r');
            match byte {
                b'\n' => each(self.end()),
                b'\r' => {}
                byte => {
                    if returned {
                        self.line.clear();
                        self.cut = false;
                    }
                    if self.line.len() < LINE_BYTES {
                        self.line.push(*byte);
                    } else {
                        self.cut = true;
                    }
                }
            }
        }
    }

    fn end(&mut self) -> String {
        let mut line = std::mem::take(&mut self.line);
        if std::mem::take(&mut self.cut) {
            // A secret cut in half is none a reader would know as one, so the
            // word it was cut in goes whole.
            let word = line
                .iter()
                .rposition(u8::is_ascii_whitespace)
                .unwrap_or_default();
            line.truncate(word);
            line.extend_from_slice(" …".as_bytes());
        }
        String::from_utf8_lossy(&line).into_owned()
    }

    /// The line left without an end, where one was.
    fn rest(&mut self) -> Option<String> {
        (!self.line.is_empty() || self.cut).then(|| self.end())
    }
}

/// One thing Git traced of a hook.
#[derive(Debug, Eq, PartialEq)]
enum Traced {
    Started(String),
    Finished(String, i64),
}

/// The file Git traces its events to, read as it grows.
struct Trace {
    path: PathBuf,
    read: u64,
    partial: Vec<u8>,
    /// The hook each of Git's children is, by the number Git gives it.
    hooks: HashMap<i64, String>,
}

impl Trace {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            read: 0,
            partial: Vec::new(),
            hooks: HashMap::new(),
        }
    }

    /// What was traced of hooks since it was last read.
    async fn read(&mut self) -> Vec<Traced> {
        use tokio::io::{AsyncSeekExt as _, SeekFrom};
        let mut grown = Vec::new();
        let read = async {
            let mut file = tokio::fs::File::open(&self.path).await?;
            file.seek(SeekFrom::Start(self.read)).await?;
            file.read_to_end(&mut grown).await
        };
        // Nothing is there before Git makes it, nor at all from one too old to
        // trace: its hooks run all the same.
        if read.await.is_err() {
            return Vec::new();
        }
        self.read += grown.len() as u64;
        self.partial.extend(grown);
        let Some(whole) = self.partial.iter().rposition(|byte| *byte == b'\n') else {
            return Vec::new();
        };
        let rest = self.partial.split_off(whole + 1);
        let lines = std::mem::replace(&mut self.partial, rest);
        lines
            .split(|byte| *byte == b'\n')
            .filter_map(|line| self.traced(line))
            .collect()
    }

    fn traced(&mut self, line: &[u8]) -> Option<Traced> {
        // Nearly every line is of something else: told apart without parsing.
        let is = |what: &[u8]| line.windows(what.len()).any(|window| window == what);
        if !is(b"\"child_start\"") && !is(b"\"child_exit\"") {
            return None;
        }
        let event: serde_json::Value = serde_json::from_slice(line).ok()?;
        // A Git the hook itself runs traces here too, under this one's name
        // and its own.
        if event["sid"].as_str()?.contains('/') {
            return None;
        }
        let child = event["child_id"].as_i64()?;
        match event["event"].as_str()? {
            "child_start" if event["child_class"] == "hook" => {
                let hook = event["hook_name"].as_str()?.to_owned();
                self.hooks.insert(child, hook.clone());
                Some(Traced::Started(hook))
            }
            "child_exit" => Some(Traced::Finished(
                self.hooks.remove(&child)?,
                event["code"].as_i64().unwrap_or(-1),
            )),
            _ => None,
        }
    }
}

/// One of a command's outputs, until it ends.
struct Piped<R> {
    pipe: Option<R>,
    buffer: Vec<u8>,
    lines: Lines,
}

impl<R: AsyncRead + Unpin> Piped<R> {
    fn new(pipe: Option<R>) -> Self {
        Self {
            pipe,
            buffer: vec![0; 8 * 1024],
            lines: Lines::default(),
        }
    }

    /// How many bytes came next, into its buffer; never, once it ended. No
    /// byte is lost where the wait is given up.
    async fn next(&mut self) -> usize {
        match &mut self.pipe {
            Some(pipe) => match pipe.read(&mut self.buffer).await {
                Ok(read) if read > 0 => read,
                _ => {
                    self.pipe = None;
                    0
                }
            },
            None => std::future::pending().await,
        }
    }
}

/// What a watched command has said so far.
struct Watching<'a> {
    watch: &'a HookWatch<'a>,
    trace: Trace,
    /// The hooks under way.
    under_way: Vec<String>,
    stdout: Vec<u8>,
    said: String,
    failed_hook: Option<(String, i64)>,
}

impl Watching<'_> {
    fn line(&mut self, stream: GitHookStream, line: String) {
        if !self.under_way.is_empty() {
            (self.watch.tell)(HookEvent::Output { stream, line });
            return;
        }
        if stream == GitHookStream::Stderr && !line.trim().is_empty() {
            self.said.push_str(&line);
            self.said.push('\n');
            // Let go of a line at a time, since half a credential reads as
            // none.
            while self.said.len() > SAID_BYTES
                && let Some(end) = self.said.find('\n')
                && end + 1 < self.said.len()
            {
                self.said.drain(..=end);
            }
        }
    }

    fn started(&mut self, hook: String) {
        (self.watch.tell)(HookEvent::Started { hook: hook.clone() });
        self.under_way.push(hook);
    }

    fn finished(&mut self, hook: String, exit_code: i64) {
        if let Some(at) = self.under_way.iter().position(|running| *running == hook) {
            self.under_way.remove(at);
        }
        if exit_code != 0 {
            self.failed_hook = Some((hook.clone(), exit_code));
        }
        (self.watch.tell)(HookEvent::Finished { hook, exit_code });
    }
}

impl GitSourceControl {
    /// Runs Git in `directory` as [`Self::run`] does, its hooks watched by
    /// `watch`.
    pub(super) async fn run_watched(
        &self,
        directory: &Path,
        args: &[&str],
        input: Option<&[u8]>,
        environment: &[(&str, &std::ffi::OsStr)],
        watch: &HookWatch<'_>,
    ) -> Result<Watched, String> {
        let unwritten = |error: std::io::Error| format!("Git could not run: {error}");
        // Known for what they are in all that is said until it is over.
        let _held = self.signed_in_with(directory, args).await;
        let traces = tempfile::Builder::new()
            .prefix("shaman-git-")
            .tempdir()
            .map_err(unwritten)?;
        let trace = traces.path().join("trace");
        let mut command = self
            .git_command(directory, args, input)
            .await
            .map_err(String::from)?;
        command
            .envs(environment.iter().copied())
            .env("GIT_TRACE2_EVENT", &trace)
            .env_remove("GIT_TRACE2_PARENT_SID")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // One there already is somebody else's.
        let mut locks = self.locks(directory).await;
        locks.retain(|lock| !lock.exists());
        // What it starts must hear the Ctrl-C it may be asked to end with.
        #[cfg(windows)]
        crate::process_tree::console::let_children_heed_interrupts();
        let started = Instant::now();
        let deadline = tokio::time::sleep(watch.timeout);
        tokio::pin!(deadline);
        let (tree, pipes) = ProcessTree::spawn(&mut command, Descendants::MayOutliveRoot)
            .await
            .map_err(unwritten)?;
        drop(pipes.stdin);
        let mut stdout = Piped::new(pipes.stdout);
        let mut stderr = Piped::new(pipes.stderr);
        let mut watching = Watching {
            watch,
            trace: Trace::new(trace),
            under_way: Vec::new(),
            stdout: Vec::new(),
            said: String::new(),
            failed_hook: None,
        };
        let mut reading = tokio::time::interval(TRACE_READ_EVERY);
        reading.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let outcome = loop {
            // Git traces a hook before it starts it, so what is traced is read
            // before anything the hook wrote is told.
            let event = tokio::select! {
                biased;
                () = watch.cancellation.cancelled() => break Err(Stopped::Cancelled),
                () = &mut deadline => break Err(Stopped::TimedOut),
                read = stdout.next() => Some((GitHookStream::Stdout, read)),
                read = stderr.next() => Some((GitHookStream::Stderr, read)),
                _ = reading.tick() => None,
                status = tree.wait() => break status.map_err(unwritten).map(Ok)?,
            };
            watching.follow(&mut stdout, &mut stderr, event).await;
        };
        let status = match outcome {
            Ok(status) => {
                // Whatever is still to come of it comes at once, unless
                // something it left running holds its output open.
                let lingering = tokio::time::sleep(OUTPUT_LINGERS);
                tokio::pin!(lingering);
                while stdout.pipe.is_some() || stderr.pipe.is_some() {
                    let event = tokio::select! {
                        biased;
                        read = stdout.next() => Some((GitHookStream::Stdout, read)),
                        read = stderr.next() => Some((GitHookStream::Stderr, read)),
                        () = &mut lingering => break,
                    };
                    watching.follow(&mut stdout, &mut stderr, event).await;
                }
                watching.follow(&mut stdout, &mut stderr, None).await;
                Ok(status)
            }
            Err(stopped) => {
                self.end(&tree, &mut watching, &mut stdout, &mut stderr)
                    .await;
                Err(stopped)
            }
        };
        for (stream, rest) in [
            (GitHookStream::Stdout, stdout.lines.rest()),
            (GitHookStream::Stderr, stderr.lines.rest()),
        ] {
            if let Some(rest) = rest {
                watching.line(stream, rest);
            }
        }
        tracing::debug!(
            directory = %directory.display(),
            args = ?Shown(args),
            elapsed_ms = started.elapsed().as_millis(),
            stopped = ?status.err(),
            "watched Git command finished"
        );
        Ok(Watched {
            success: status.is_ok_and(|status| status.success()),
            stopped: status.err(),
            // Both are told in part where it failed, once nothing is held.
            stdout: crate::redaction::shown(&String::from_utf8_lossy(&watching.stdout)),
            said: crate::redaction::shown(watching.said.trim()),
            failed_hook: watching.failed_hook,
            locks_left: if status.is_err() {
                locks.retain(|lock| lock.exists());
                locks
            } else {
                Vec::new()
            },
        })
    }
}

impl GitSourceControl {
    /// Ends `tree` — Git, its hooks, and all they started — by asking first,
    /// and once `watch`'s grace has passed, by taking it down. What they say
    /// meanwhile is told as ever.
    async fn end<O, E>(
        &self,
        tree: &ProcessTree,
        watching: &mut Watching<'_>,
        stdout: &mut Piped<O>,
        stderr: &mut Piped<E>,
    ) where
        O: AsyncRead + Unpin,
        E: AsyncRead + Unpin,
    {
        let asked = tree.ask_to_end(self.shaman.as_deref()).await;
        #[cfg(windows)]
        let asked = {
            // A hook asked to end reads to a Git still there as one that
            // passed, and it would go on to make the very commit it is stopped
            // from making, so it is gone first, one way or another.
            let heard = async {
                while asked.is_ok() && !tree.root_has_ended() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                asked
            };
            let asked = tokio::time::timeout(GIT_HEEDS_WITHIN, heard)
                .await
                .unwrap_or_else(|_| Err(std::io::Error::from(std::io::ErrorKind::TimedOut)));
            if let Err(error) = &asked {
                tracing::info!("Git is ended without being asked to: {error}");
                let _ = tree.end_root();
            }
            asked.or(self.ask_hooks(tree).await)
        };
        if let Err(error) = asked {
            tracing::info!("Git is stopped without being asked to: {error}");
        } else {
            let grace = tokio::time::sleep(watching.watch.grace);
            tokio::pin!(grace);
            let mut looking = tokio::time::interval(TRACE_READ_EVERY);
            // Whatever holds its output open is one of them still at it.
            while !tree.root_has_ended() || stdout.pipe.is_some() || stderr.pipe.is_some() {
                let event = tokio::select! {
                    biased;
                    () = &mut grace => break,
                    read = stdout.next() => Some((GitHookStream::Stdout, read)),
                    read = stderr.next() => Some((GitHookStream::Stderr, read)),
                    _ = looking.tick() => None,
                };
                watching.follow(stdout, stderr, event).await;
            }
        }
        if let Err(error) = tree.terminate() {
            tracing::warn!("Git, or a hook it ran, could not be stopped: {error}");
        }
        let ended = async {
            while !tree.root_has_ended() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let _ = tokio::time::timeout(ENDS_WITHIN, ended).await;
    }

    /// Asks the hooks in `tree` to end, with SIGTERM as they would be on Unix.
    /// Git for Windows runs each in a shell of its own making, which takes no
    /// Ctrl-C where it has no terminal, and ships the `kill` that reaches it
    /// and what it runs. That one passes over every process not of its making,
    /// Git itself among them.
    #[cfg(windows)]
    async fn ask_hooks(&self, tree: &ProcessTree) -> std::io::Result<()> {
        // `<Git>/mingw64/libexec/git-core`, beside `<Git>/usr/bin`.
        let commands = self
            .text(Path::new("."), &["--exec-path"])
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        let kill = Path::new(&commands)
            .ancestors()
            .nth(3)
            .map(|git| git.join("usr").join("bin").join("kill.exe"))
            .filter(|kill| kill.is_file())
            .ok_or_else(|| std::io::Error::other("this Git ships no shell of its own"))?;
        let mut command = Command::new(kill);
        command
            .args(["-W", "-TERM"])
            .args(tree.members()?.iter().map(u32::to_string))
            .stdin(Stdio::null());
        // It fails for each it passes over, which says nothing.
        tokio::time::timeout(self.timeout, crate::process_tree::output(&mut command))
            .await
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?
            .map(drop)
    }

    /// The lock files a Git working at `directory` may hold there: one left
    /// behind keeps every other Git out.
    async fn locks(&self, directory: &Path) -> Vec<PathBuf> {
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "index",
            "--git-path",
            "HEAD",
            "--git-path",
            "config",
        ];
        let paths = self.text(directory, &args).await.ok().flatten();
        paths
            .unwrap_or_default()
            .lines()
            .map(|path| PathBuf::from(format!("{path}.lock")))
            .collect()
    }
}

impl Watching<'_> {
    /// Takes `event`, what came of one of the outputs, after whatever Git
    /// traced of its hooks by then.
    async fn follow<O, E>(
        &mut self,
        stdout: &mut Piped<O>,
        stderr: &mut Piped<E>,
        event: Option<(GitHookStream, usize)>,
    ) where
        O: AsyncRead + Unpin,
        E: AsyncRead + Unpin,
    {
        let mut event = event;
        for traced in self.trace.read().await {
            match traced {
                Traced::Started(hook) => self.started(hook),
                Traced::Finished(hook, exit_code) => {
                    // The hook's last words may still be on their way.
                    self.take(stdout, stderr, event.take());
                    let until = tokio::time::Instant::now() + OUTPUT_LINGERS;
                    while let Ok(event) = tokio::time::timeout_at(
                        until.min(tokio::time::Instant::now() + HOOK_SETTLES),
                        async {
                            tokio::select! {
                                biased;
                                read = stdout.next() => (GitHookStream::Stdout, read),
                                read = stderr.next() => (GitHookStream::Stderr, read),
                            }
                        },
                    )
                    .await
                    {
                        self.take(stdout, stderr, Some(event));
                        if tokio::time::Instant::now() >= until {
                            break;
                        }
                    }
                    self.finished(hook, exit_code);
                }
            }
        }
        self.take(stdout, stderr, event);
    }

    fn take<O, E>(
        &mut self,
        stdout: &mut Piped<O>,
        stderr: &mut Piped<E>,
        event: Option<(GitHookStream, usize)>,
    ) {
        let Some((stream, read)) = event else {
            return;
        };
        let mut lines = Vec::new();
        if stream == GitHookStream::Stdout {
            let bytes = &stdout.buffer[..read];
            if self.stdout.len() < SAID_BYTES * 8 {
                self.stdout.extend_from_slice(bytes);
            }
            stdout.lines.take(bytes, |line| lines.push(line));
        } else {
            stderr
                .lines
                .take(&stderr.buffer[..read], |line| lines.push(line));
        }
        for line in lines {
            self.line(stream, line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(chunks: &[&[u8]]) -> Vec<String> {
        let mut lines = Lines::default();
        let mut read = Vec::new();
        for chunk in chunks {
            lines.take(chunk, |line| read.push(line));
        }
        read.extend(lines.rest());
        read
    }

    #[test]
    fn output_is_read_line_by_line_however_it_arrives() {
        assert_eq!(lines(&[b"one\ntw", b"o\r\nthree"]), ["one", "two", "three"]);
        assert_eq!(lines(&[b"two\r", b"\nthree\n"]), ["two", "three"]);
        assert_eq!(lines(&[b" 10%\r 50%\r100%\n"]), ["100%"]);
        assert_eq!(lines(&[b" 10%\r", b" 50%\r", b"100%\n"]), ["100%"]);
    }

    #[test]
    fn a_line_too_long_is_cut_before_the_word_it_runs_out_in() {
        let mut long = vec![b'a'; LINE_BYTES - 10];
        long.extend_from_slice(b" ghp_0123456789abcdefghij\nnext\n");
        let read = lines(&[&long]);
        assert_eq!(read.len(), 2);
        assert!(read[0].ends_with("a …"), "{}", &read[0][LINE_BYTES - 40..]);
        assert_eq!(read[1], "next");
    }

    #[tokio::test]
    async fn only_gits_own_hooks_are_read_of_what_it_traces() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("trace");
        let mut trace = Trace::new(path.clone());
        assert_eq!(trace.read().await, []);
        let event = |sid: &str, rest: &str| format!("{{\"sid\":\"{sid}\",{rest}}}\n");
        let written = [
            event("a", r#""event":"start""#),
            event(
                "a",
                r#""event":"child_start","child_id":0,"child_class":"?""#,
            ),
            event(
                "a",
                r#""event":"child_start","child_id":1,"child_class":"hook","hook_name":"pre-commit""#,
            ),
            event(
                "a/b",
                r#""event":"child_start","child_id":1,"child_class":"hook","hook_name":"post-index-change""#,
            ),
            event("a/b", r#""event":"child_exit","child_id":1,"code":0"#),
            event("a", r#""event":"child_exit","child_id":0,"code":0"#),
            event("a", r#""event":"child_exit","child_id":1,"code":3"#),
        ]
        .concat();
        let (first, rest) = written.split_at(written.len() - 5);
        std::fs::write(&path, first).unwrap();
        assert_eq!(trace.read().await, [Traced::Started("pre-commit".into())]);
        std::fs::write(&path, [first, rest].concat()).unwrap();
        assert_eq!(
            trace.read().await,
            [Traced::Finished("pre-commit".into(), 3)]
        );
    }
}
