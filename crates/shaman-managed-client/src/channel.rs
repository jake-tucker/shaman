//! A Channel's directories and the files in them that its Server and its
//! Clients both read: where its state, data and Config Documents are, its
//! runtime descriptor, its election lock and its last Manual stop.

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use shaman_private_files::{protect_current_user_directory, protect_current_user_file};

const RUNTIME_FILE: &str = "runtime.json";
const LOCK_FILE: &str = "server.lock";
const LAST_STOP_FILE: &str = "last-stop.json";

/// The build variant whose Sessions and runtime state are kept apart from every other's: `release`, or a development
/// one. Its name holds only letters, digits, `.`, `-` and `_`, so it is safe in a path and in any id made from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel(String);

impl Channel {
    /// The Channel a release build serves where none is named, and the one a Client says nothing of.
    pub const RELEASE: &str = "release";

    /// The environment variable that names a Channel.
    pub const ENVIRONMENT_VARIABLE: &str = "SHAMAN_CHANNEL";

    pub fn new(channel: impl Into<String>) -> Result<Self> {
        let channel = channel.into();
        let is_safe = !channel.is_empty()
            && channel != "."
            && channel != ".."
            && channel
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if !is_safe {
            bail!("channel must contain only letters, numbers, '.', '-', or '_'");
        }
        Ok(Self(channel))
    }

    /// The Channel every Shaman executable serves: the one `named` (what [`Self::ENVIRONMENT_VARIABLE`] holds, where
    /// it is set), else `debug` in a debug build and `release` in a release one.
    pub fn chosen(named: Option<String>) -> Result<Self> {
        Self::new(named.unwrap_or_else(|| {
            if cfg!(debug_assertions) {
                "debug".to_owned()
            } else {
                Self::RELEASE.to_owned()
            }
        }))
    }

    /// [`Self::chosen`] from this process's environment.
    pub fn from_environment() -> Result<Self> {
        Self::chosen(std::env::var(Self::ENVIRONMENT_VARIABLE).ok())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_release(&self) -> bool {
        self.0 == Self::RELEASE
    }

    fn resolve_root(&self, base_dir: &Path) -> PathBuf {
        if self.is_release() {
            base_dir.to_path_buf()
        } else {
            base_dir.join(&self.0)
        }
    }
}

/// What names a Channel to a configuration: a [`Channel`] already checked, or a name it checks as [`Channel::new`]
/// does.
pub trait ChannelName {
    fn into_channel(self) -> Result<Channel>;
}

impl ChannelName for Channel {
    fn into_channel(self) -> Result<Channel> {
        Ok(self)
    }
}

impl ChannelName for &str {
    fn into_channel(self) -> Result<Channel> {
        Channel::new(self)
    }
}

impl ChannelName for String {
    fn into_channel(self) -> Result<Channel> {
        Channel::new(self)
    }
}

/// A Channel already chosen, or why none could be, as [`Channel::from_environment`] answers: a
/// configuration made from it fails for the reason only once every other variable it reads has been
/// read.
impl ChannelName for Result<Channel> {
    fn into_channel(self) -> Result<Channel> {
        self
    }
}

impl ChannelName for &String {
    fn into_channel(self) -> Result<Channel> {
        Channel::new(self.as_str())
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    state_base_dir: PathBuf,
    data_base_dir: PathBuf,
    state_dir: PathBuf,
    data_dir: PathBuf,
    config_dir: Option<PathBuf>,
    channel: Channel,
    /// Whether this process makes the state and data directories where they
    /// are missing, or only uses them as it finds them. See
    /// [`RuntimeConfig::launched_into_existing_dirs`].
    makes_dirs: bool,
    /// The Manual stop the Channel had last seen when this Server was
    /// launched, where its launcher read one. See
    /// [`RuntimeConfig::launched_after`].
    launched_after: Option<LastStop>,
    /// The store a new identity key is kept in whatever the build, where
    /// `SHAMAN_IDENTITY_STORE` names one. See
    /// [`RuntimeConfig::with_identity_store`].
    identity_store: Option<IdentityStoreChoice>,
    /// Explicit `--identity hardware|hybrid|software` strategy forwarded to a
    /// launched Server for first-use identity creation.
    identity_strategy: Option<shaman_protocol::IdentityStrategyChoice>,
    /// The home this Server reads `~` from and abbreviates paths to, where it
    /// is given rather than discovered. See [`RuntimeConfig::with_home_dir`].
    home_dir: Option<PathBuf>,
    /// The directory this Server reads a relative path against where a
    /// Client gives no base, where it is given rather than the process's
    /// own. See [`RuntimeConfig::with_current_dir`].
    current_dir: Option<PathBuf>,
}

impl RuntimeConfig {
    pub fn new(state_base_dir: impl AsRef<Path>, channel: impl ChannelName) -> Result<Self> {
        let channel = channel.into_channel()?;
        let state_base_dir = state_base_dir.as_ref().to_path_buf();
        let state_dir = channel.resolve_root(&state_base_dir);
        Ok(Self {
            state_base_dir: state_base_dir.clone(),
            data_base_dir: state_base_dir,
            data_dir: state_dir.clone(),
            state_dir,
            config_dir: None,
            channel,
            makes_dirs: true,
            launched_after: None,
            identity_store: None,
            identity_strategy: None,
            home_dir: None,
            current_dir: None,
        })
    }

    pub fn with_data_dir(mut self, data_base_dir: impl AsRef<Path>) -> Self {
        self.data_base_dir = data_base_dir.as_ref().to_path_buf();
        self.data_dir = self.channel.resolve_root(&self.data_base_dir);
        self
    }

    /// Points the server at the Config Document root. Unlike state and data,
    /// the config root is shared across Channels, so no Channel suffix is
    /// applied. Without this, no Config Documents load and every Setting
    /// keeps its built-in default.
    pub fn with_config_dir(mut self, config_dir: impl AsRef<Path>) -> Self {
        self.config_dir = Some(config_dir.as_ref().to_path_buf());
        self
    }

    /// Configures a Server that a launcher started, having made its state and
    /// data directories just before: such a Server makes neither, and ends
    /// rather than starting where either is missing.
    ///
    /// A directory missing by then was removed since the launch — the
    /// temporary directory of a test that has finished, say, or a user's
    /// state cleared away — and a Server that made it again would run on in
    /// a directory nobody expects it in, and that its launcher may already
    /// have finished with. Nothing else a Server writes makes either
    /// directory, launched or not: what it makes within them it makes only
    /// beneath a root that is still there (the `shaman` package's
    /// `paths::create_dir_beneath`), and a Server elected in a directory that
    /// is removed while it waits for the channel's lock finds that out once
    /// it holds the lock, and ends then (see that package's
    /// `server::election`).
    pub fn launched_into_existing_dirs(mut self) -> Self {
        self.makes_dirs = false;
        self
    }

    /// Whether this process may make the state and data directories, rather
    /// than only using them as it finds them.
    pub fn makes_dirs(&self) -> bool {
        self.makes_dirs
    }

    /// Configures a Server whose launcher read `last_stop` as the Channel's
    /// last Manual stop just before launching it. A Manual stop is final for
    /// every Server launched before it, so one recorded since — however long
    /// this Server took to reach the election, and however long it then
    /// waited in it — ends this Server once it is elected, rather than
    /// letting it serve the Channel its user just stopped. Without this, a
    /// Server takes the last stop recorded as its launch is asked for, when
    /// the `shaman` package's `server::spawn` or any of its kin is called.
    pub fn launched_after(mut self, last_stop: LastStop) -> Self {
        self.launched_after = Some(last_stop);
        self
    }

    /// The Manual stop this Server's launcher saw before launching it, if it
    /// was launched having read one.
    pub fn launched_after_stop(&self) -> Option<LastStop> {
        self.launched_after
    }

    /// Configures a Server to keep a new identity key in `store`, as
    /// `SHAMAN_IDENTITY_STORE` names one, whatever the build. Without this, a
    /// release build keeps it in the platform credential store, and a debug
    /// build, or any build Cargo runs, in an owner-only file in the data
    /// directory.
    pub fn with_identity_store(mut self, store: IdentityStoreChoice) -> Self {
        self.identity_store = Some(store);
        self
    }

    /// The store a new identity key is kept in whatever the build, where one
    /// is named.
    pub fn identity_store(&self) -> Option<IdentityStoreChoice> {
        self.identity_store
    }

    /// Configures a Server to request an exact strategy (`hardware`, `hybrid`
    /// or `software`) when creating its identity key at first use.
    pub fn with_identity_strategy(
        mut self,
        strategy: shaman_protocol::IdentityStrategyChoice,
    ) -> Self {
        self.identity_strategy = Some(strategy);
        self
    }

    /// The explicit `--identity` strategy forwarded for first-use creation, if any.
    pub fn identity_strategy(&self) -> Option<shaman_protocol::IdentityStrategyChoice> {
        self.identity_strategy
    }

    /// Configures a Server to take `home_dir` as its home: the directory `~`
    /// names in a path its Clients send it, and the one it abbreviates to `~`
    /// in the paths it names Workspaces by. Without this, the Server takes
    /// the platform's home for the user it runs as.
    pub fn with_home_dir(mut self, home_dir: impl AsRef<Path>) -> Self {
        self.home_dir = Some(home_dir.as_ref().to_path_buf());
        self
    }

    /// This Server's home, given or discovered; none where the platform
    /// knows none.
    pub fn home_dir(&self) -> Option<PathBuf> {
        self.home_dir.clone().or_else(dirs::home_dir)
    }

    /// Configures a Server to take `current_dir` as its current directory:
    /// the one a relative path a Client sends without a base is read
    /// against, in resolving a Workspace or listing a directory. Without
    /// this, the Server takes its process's own. A Server running inside
    /// another program's process, as a test's does, is given one, since that
    /// process's directory is wherever the program happens to stand, which
    /// for a test is the developer's own checkout.
    pub fn with_current_dir(mut self, current_dir: impl AsRef<Path>) -> Self {
        self.current_dir = Some(current_dir.as_ref().to_path_buf());
        self
    }

    /// This Server's current directory, given or its process's own.
    pub fn current_dir(&self) -> io::Result<PathBuf> {
        match &self.current_dir {
            Some(current_dir) => Ok(current_dir.clone()),
            None => std::env::current_dir(),
        }
    }

    pub fn state_base_dir(&self) -> &Path {
        &self.state_base_dir
    }

    pub fn data_base_dir(&self) -> &Path {
        &self.data_base_dir
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn config_dir(&self) -> Option<&Path> {
        self.config_dir.as_deref()
    }

    pub fn channel(&self) -> &str {
        self.channel.as_str()
    }

    pub fn descriptor_path(&self) -> PathBuf {
        self.state_dir.join(RUNTIME_FILE)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.state_dir.join(LOCK_FILE)
    }

    /// Where the Channel's last Manual stop is recorded, beside its election
    /// lock and runtime descriptor.
    pub fn last_stop_path(&self) -> PathBuf {
        self.state_dir.join(LAST_STOP_FILE)
    }

    /// The Channel's last Manual stop as it is recorded now: none where no
    /// stop has been, and an error where the record cannot be read whole and
    /// decoded. It is only ever replaced whole, so an error is never a record
    /// caught half written.
    pub fn last_stop(&self) -> io::Result<LastStop> {
        LastStop::read(&self.last_stop_path())
    }

    /// Makes the state and data directories readable by the current user
    /// alone, making them first where they are missing — as a launcher does
    /// before it launches a Server, and an in-process Server does as it
    /// starts. A Server [launched into existing
    /// directories](RuntimeConfig::launched_into_existing_dirs) makes
    /// neither, and fails here instead where either is missing.
    pub fn create_private_runtime_dir(&self) -> Result<PathBuf> {
        let runtime_dir = &self.state_dir;
        self.ensure_dir(runtime_dir, "runtime")?;
        protect_current_user_directory(runtime_dir)?;
        self.ensure_dir(&self.data_dir, "data")?;
        protect_current_user_directory(&self.data_dir)?;
        Ok(runtime_dir.to_path_buf())
    }

    fn ensure_dir(&self, dir: &Path, role: &str) -> Result<()> {
        if self.makes_dirs {
            return fs::create_dir_all(dir)
                .with_context(|| format!("create {role} directory {dir:?}"));
        }
        match fs::metadata(dir) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => bail!("{role} directory {dir:?} is not a directory"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => bail!(
                "{role} directory {dir:?} is gone: a launched server uses the directories its \
                 launcher made, and never makes them again"
            ),
            Err(error) => Err(error).with_context(|| format!("inspect {role} directory {dir:?}")),
        }
    }
}

/// The Manual stop last recorded on a Channel — a `shaman server stop`, or
/// the operating system's signal answered as one — naming the Server it
/// stopped, or none where the Channel has never been stopped so.
///
/// A Manual stop is final for every Server launched before it (ADR 0002).
/// Servers that lose an election wait out the winner's hold on the
/// Channel's lock, and one still waiting when the winner is stopped would
/// otherwise take the Channel over the moment it is let go, undoing the stop
/// it was never told of. So a stopping Server records its stop here before
/// it lets the lock go, and a launch carries the last stop it saw: elected,
/// a Server finding a later stop recorded than its launch saw ends instead
/// of serving. Only a Manual stop is recorded. A Server replaced by another
/// build hands the Channel to whichever waiting Server takes it, and one
/// that no longer stands for its Channel speaks for no Channel at all.
///
/// A stop asked for with no Server there to answer it, one having just crashed
/// say, names an id of its own instead ([`stop_with_no_server`]). So the id is
/// what tells one stop from another, and need not name a Server that ever ran.
///
/// On a launch's command line it is written `none`, or as the id the stop names.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LastStop(Option<Uuid>);

/// The record of a Manual stop, as it is written to a Channel's state
/// directory.
#[derive(Deserialize, Serialize)]
struct StopRecord {
    instance_id: Uuid,
}

impl LastStop {
    /// The last stop recorded at `path`.
    fn read(path: &Path) -> io::Result<Self> {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self(None)),
            Err(error) => return Err(error),
        };
        let record: StopRecord = serde_json::from_reader(io::BufReader::new(file))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Self(Some(record.instance_id)))
    }

    /// The Server instance this stop stopped, or none where no stop has been
    /// recorded.
    pub fn stopped_instance(&self) -> Option<Uuid> {
        self.0
    }

    /// The stop recorded in `now` that a launch that saw `self` must yield
    /// to: the instance it stopped, where `now` names a stop other than the
    /// one seen. A record gone missing since names nothing — Shaman never
    /// removes one, so it was cleared from outside along with whatever else
    /// was — and is no reason to end a launch.
    pub fn superseded_by(&self, now: LastStop) -> Option<Uuid> {
        now.0.filter(|_| now != *self)
    }
}

impl std::fmt::Display for LastStop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(instance_id) => write!(formatter, "{instance_id}"),
            None => formatter.write_str("none"),
        }
    }
}

impl std::str::FromStr for LastStop {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == "none" {
            return Ok(Self(None));
        }
        value.parse().map(|instance_id| Self(Some(instance_id)))
    }
}

/// A software store a Server may keep a software-only identity key in, as
/// `SHAMAN_IDENTITY_STORE` names it: `system`, the platform credential store,
/// or `file`, an owner-only file in the Server's data directory. Controls
/// software storage alone and never bypasses hardware/hybrid selection or
/// grants software consent by itself (ADR-0116, Spec #1130).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityStoreChoice {
    System,
    File,
}

impl std::str::FromStr for IdentityStoreChoice {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "system" => Ok(Self::System),
            "file" => Ok(Self::File),
            "hardware" => Err(anyhow!(
                "SHAMAN_IDENTITY_STORE=hardware is no longer valid (SHAMAN_IDENTITY_STORE \
                 controls software storage only: use `system` or `file`, or pass \
                 `--identity hardware` to require hardware)"
            )),
            _ => Err(anyhow!(
                "the identity store is `system` or `file`, not {value:?}"
            )),
        }
    }
}

impl std::fmt::Display for IdentityStoreChoice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::System => "system",
            Self::File => "file",
        })
    }
}

/// Opens the Channel's election lock at `path`, making the file — never the
/// directory it is in — where it is missing. Whoever holds it exclusively
/// holds the Channel's election.
pub fn open_election_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
}

/// Records the Manual stop of the Server `instance_id` as the Channel's last,
/// at `path`, replacing whatever stop was recorded before whole, so that
/// nothing reads it half written, and flushing it before it answers, so it
/// outlasts whatever becomes of the stopping Server once it lets its lock
/// go. Written into the state directory as it stands: one that is gone
/// is not made again, and with it went every Server that could have read it.
pub fn record_stop(path: &Path, instance_id: Uuid) -> Result<()> {
    let mut contents =
        serde_json::to_vec(&StopRecord { instance_id }).context("encode the manual stop")?;
    contents.push(b'\n');
    publish_runtime_file(path, "manual stop record", &contents)
}

/// What came of a stop asked for with no Server answering.
#[derive(Debug, Eq, PartialEq)]
pub enum StopWithNoServer {
    /// Nobody held the election, and the stop is recorded.
    Recorded,
    /// Something holds the election, so no stop may be recorded past it: a
    /// Server on its way up, a hung one, or something only looking.
    ServerHolds,
    /// The Channel has no state directory, so no Server has run here to be
    /// stopped, and nothing is on its way.
    NoChannel,
}

/// Records a Manual stop of a Channel with no Server answering, doing what a
/// stopping Server does: it takes the election, so it writes only what its
/// holder may, clears the descriptor a crash left, records the stop under an
/// id of its own, there being no instance to name, and lets the election go.
/// The descriptor is removed before the stop is recorded, so that nothing
/// reading the record while this holds the election finds a descriptor naming
/// some other Server: to a Keeper, that would be a Server standing since the
/// stop.
pub fn stop_with_no_server(config: &RuntimeConfig) -> Result<StopWithNoServer> {
    if !config
        .state_dir()
        .try_exists()
        .context("inspect the channel's state directory")?
    {
        return Ok(StopWithNoServer::NoChannel);
    }
    let lock = open_election_lock(&config.lock_path()).context("open the server election lock")?;
    match lock.try_lock_exclusive() {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            return Ok(StopWithNoServer::ServerHolds);
        }
        Err(error) => return Err(error).context("take the server election lock"),
    }
    match fs::remove_file(config.descriptor_path()) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("remove the stale runtime descriptor"),
    }
    record_stop(&config.last_stop_path(), Uuid::new_v4())?;
    FileExt::unlock(&lock).context("let the server election lock go")?;
    Ok(StopWithNoServer::Recorded)
}

/// Resolves the config root the way the state directory resolves: an explicit
/// `SHAMAN_CONFIG_DIR` wins, then `$XDG_CONFIG_HOME/shaman/`, then the literal
/// `~/.config/shaman/` on every platform — raw XDG, replicating opencode,
/// deliberately not the platform-native dirs used for state and data.
pub fn resolve_config_root(
    shaman_config_dir: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = shaman_config_dir.filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(xdg) = xdg_config_home.filter(|dir| !dir.is_empty()) {
        let xdg = Path::new(xdg);
        // The XDG base-directory spec says a relative XDG_CONFIG_HOME is
        // invalid and must be ignored.
        if xdg.is_absolute() {
            return Some(xdg.join("shaman"));
        }
    }
    home_dir.map(|home| home.join(".config").join("shaman"))
}

/// Publishes `contents` at `path`, in the Channel's state directory, as the
/// `what` it is: written beside it first, readable by the current user
/// alone, then put in place whole, so a reader finds either what was there
/// before or all of `contents` and never part of it, and flushed, with the
/// directory naming it, before this answers. The directory is never made.
pub fn publish_runtime_file(path: &Path, what: &str, contents: &[u8]) -> Result<()> {
    let runtime_dir = path
        .parent()
        .with_context(|| format!("{what} has no directory"))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".runtime-")
        .suffix(".tmp")
        .tempfile_in(runtime_dir)
        .with_context(|| format!("create temporary {what} in {runtime_dir:?}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("protect temporary {what}"))?;
    }
    temporary
        .as_file_mut()
        .write_all(contents)
        .with_context(|| format!("write {what}"))?;
    shaman_private_files::sync_file(temporary.as_file())
        .with_context(|| format!("flush {what}"))?;
    let published = persist_runtime_file(temporary, path, what)?;
    protect_current_user_file(path)?;
    shaman_private_files::sync_file(&published)
        .with_context(|| format!("flush published {what}"))?;
    sync_runtime_directory(runtime_dir)?;
    Ok(())
}

#[cfg(not(windows))]
fn persist_runtime_file(
    temporary: tempfile::NamedTempFile,
    path: &Path,
    what: &str,
) -> Result<File> {
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("publish {what} atomically"))
}

#[cfg(windows)]
fn persist_runtime_file(
    temporary: tempfile::NamedTempFile,
    path: &Path,
    what: &str,
) -> Result<File> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, SetFileAttributesW};

    let temporary_path = temporary.path();
    let temporary_path_utf16 = temporary_path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    // NamedTempFile marks the file temporary; a persistent file must be flushed normally.
    // SAFETY: temporary_path_utf16 is NUL-terminated and remains alive for the call.
    if unsafe { SetFileAttributesW(temporary_path_utf16.as_ptr(), FILE_ATTRIBUTE_NORMAL) } == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("finalize temporary {what}"));
    }
    fs::rename(temporary_path, path).with_context(|| format!("publish {what} atomically"))?;
    Ok(temporary.into_file())
}

#[cfg(unix)]
fn sync_runtime_directory(path: &Path) -> Result<()> {
    if shaman_private_files::durability_sync_skipped() {
        return Ok(());
    }
    File::open(path)
        .with_context(|| format!("open runtime directory {path:?}"))?
        .sync_all()
        .with_context(|| format!("flush runtime directory {path:?}"))
}

#[cfg(not(unix))]
fn sync_runtime_directory(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absolute directory on the platform under test. Absoluteness is
    /// platform-defined — a POSIX `/home/user` is relative to Windows — and
    /// [`resolve_config_root`] turns on exactly that judgement, so the
    /// fixtures have to be rooted the way the running platform roots paths.
    #[cfg(windows)]
    const OVERRIDE_DIR: &str = r"C:\tmp\override";
    #[cfg(windows)]
    const XDG_CONFIG_HOME: &str = r"C:\Users\user\.xdg";
    #[cfg(windows)]
    const HOME_DIR: &str = r"C:\Users\user";

    #[cfg(not(windows))]
    const OVERRIDE_DIR: &str = "/tmp/override";
    #[cfg(not(windows))]
    const XDG_CONFIG_HOME: &str = "/home/user/.xdg";
    #[cfg(not(windows))]
    const HOME_DIR: &str = "/home/user";

    #[test]
    fn shaman_config_dir_overrides_every_other_config_root() {
        let root = resolve_config_root(
            Some(OsStr::new(OVERRIDE_DIR)),
            Some(OsStr::new(XDG_CONFIG_HOME)),
            Some(Path::new(HOME_DIR)),
        );
        assert_eq!(root, Some(PathBuf::from(OVERRIDE_DIR)));
    }

    #[test]
    fn xdg_config_home_hosts_the_shaman_directory() {
        let root = resolve_config_root(
            None,
            Some(OsStr::new(XDG_CONFIG_HOME)),
            Some(Path::new(HOME_DIR)),
        );
        assert_eq!(root, Some(Path::new(XDG_CONFIG_HOME).join("shaman")));
    }

    #[test]
    fn relative_or_empty_xdg_config_home_falls_back_to_the_home_config_directory() {
        for invalid in ["relative/config", ""] {
            let root =
                resolve_config_root(None, Some(OsStr::new(invalid)), Some(Path::new(HOME_DIR)));
            assert_eq!(
                root,
                Some(Path::new(HOME_DIR).join(".config").join("shaman"))
            );
        }
    }

    #[test]
    fn without_any_environment_there_is_no_config_root() {
        assert_eq!(resolve_config_root(None, None, None), None);
    }

    #[test]
    fn a_named_channel_is_served_and_none_named_is_the_builds() {
        assert_eq!(
            Channel::chosen(Some("issue-855".to_owned()))
                .unwrap()
                .as_str(),
            "issue-855"
        );
        let by_build = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        assert_eq!(Channel::chosen(None).unwrap().as_str(), by_build);
        assert!(
            Channel::chosen(Some("release".to_owned()))
                .unwrap()
                .is_release()
        );
    }

    #[test]
    fn a_channel_holding_more_than_a_name_may_is_refused() {
        for named in ["", ".", "..", "a b", "a/b", "ü"] {
            assert!(
                Channel::chosen(Some(named.to_owned())).is_err(),
                "{named:?}"
            );
        }
    }

    fn channel_with_directories(state: &Path) -> RuntimeConfig {
        let config = RuntimeConfig::new(state, "stop-with-no-server").unwrap();
        config.create_private_runtime_dir().unwrap();
        config
    }

    #[test]
    fn a_stop_with_no_server_is_recorded_and_clears_what_the_crash_left() {
        let state = tempfile::tempdir().unwrap();
        let config = channel_with_directories(state.path());
        std::fs::write(config.descriptor_path(), "a crashed server's").unwrap();
        let before = config.last_stop().unwrap();

        assert_eq!(
            stop_with_no_server(&config).unwrap(),
            StopWithNoServer::Recorded
        );
        assert!(!config.descriptor_path().exists());
        let recorded = config.last_stop().unwrap();
        assert!(before.superseded_by(recorded).is_some());
    }

    /// Asked twice, the second is a stop of its own: a launch made between the
    /// two read the first, and must be held to the second.
    #[test]
    fn each_stop_with_no_server_is_later_than_the_last() {
        let state = tempfile::tempdir().unwrap();
        let config = channel_with_directories(state.path());
        stop_with_no_server(&config).unwrap();
        let first = config.last_stop().unwrap();
        stop_with_no_server(&config).unwrap();
        assert!(first.superseded_by(config.last_stop().unwrap()).is_some());
    }

    /// A Server holding the election writes the Channel's record itself.
    #[test]
    fn no_stop_is_recorded_past_an_election_held() {
        let state = tempfile::tempdir().unwrap();
        let config = channel_with_directories(state.path());
        let holder = open_election_lock(&config.lock_path()).unwrap();
        holder.try_lock_exclusive().unwrap();
        std::fs::write(config.descriptor_path(), "the holder's").unwrap();

        assert_eq!(
            stop_with_no_server(&config).unwrap(),
            StopWithNoServer::ServerHolds
        );
        assert!(config.descriptor_path().exists());
        assert_eq!(config.last_stop().unwrap(), LastStop::default());
    }

    #[test]
    fn a_channel_with_no_directory_has_nothing_to_stop_and_is_not_made() {
        let state = tempfile::tempdir().unwrap();
        let config = RuntimeConfig::new(state.path(), "never-run").unwrap();
        assert_eq!(
            stop_with_no_server(&config).unwrap(),
            StopWithNoServer::NoChannel
        );
        assert!(!config.state_dir().exists());
    }
}
