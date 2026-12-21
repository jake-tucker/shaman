//! Keep the socket path short even for long database paths. Check peer
//! credentials in both directions, including on macOS where relying on
//! socket file permissions alone is insufficient.
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};
use tokio::net::{UnixListener, UnixStream};

fn uid() -> u32 {
    // SAFETY: geteuid takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

fn path(database: &Path) -> PathBuf {
    let key = &blake3::hash(database.as_os_str().as_encoded_bytes()).to_hex()[..32];
    let name = format!(".shaman-relay-{}-{key}.sock", uid());
    let beside = database.with_file_name(&name);
    // macOS has 104 bytes including the terminating NUL. Long paths
    // need a short rendezvous point shared by both processes.
    if beside.as_os_str().len() < 104 {
        beside
    } else {
        Path::new("/tmp").join(name)
    }
}

// Tokio also asks for the peer PID on macOS. That lookup fails with
// ENOTCONN once the writer closes, even with its reply still buffered.
// The kernel retains the effective IDs we need on the connected socket.
#[cfg(target_os = "macos")]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let (mut user, mut group) = (0, 0);
    // SAFETY: the borrowed stream keeps the fd open and both outputs are valid.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(user)
}

#[cfg(not(target_os = "macos"))]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    Ok(stream.peer_cred()?.uid())
}

fn authorize(stream: UnixStream, expected: u32) -> io::Result<UnixStream> {
    if peer_uid(&stream)? != expected {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(stream)
}

pub(super) struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub(super) fn bind(key: &Path) -> io::Result<Self> {
        let path = path(key);
        // Only the process holding the database lock may clean up a socket
        // left behind by a crash. Never follow links or remove other files.
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if metadata.uid() != uid() || !metadata.file_type().is_socket() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            fs::remove_file(&path)?;
        }
        let socket = UnixListener::bind(&path)?;
        let listener = Self { socket, path };
        fs::set_permissions(&listener.path, fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    pub(super) async fn accept(&mut self) -> io::Result<UnixStream> {
        let (stream, _) = self.socket.accept().await?;
        authorize(stream, uid())
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(super) async fn connect(key: &Path) -> io::Result<UnixStream> {
    authorize(UnixStream::connect(path(key)).await?, uid())
}

#[cfg(test)]
#[tokio::test]
async fn status_requires_the_same_user_even_with_an_open_socket() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("relay.db");
    let mut listener = Listener::bind(&key).unwrap();
    assert_eq!(fs::metadata(&listener.path).unwrap().mode() & 0o777, 0o600);
    let client = connect(&key).await.unwrap();
    let stream = listener.accept().await.unwrap();
    drop(client);
    assert_eq!(
        authorize(stream, uid().wrapping_add(1)).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[cfg(test)]
#[tokio::test]
async fn status_reader_can_verify_the_writer_after_it_closes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("relay.db");
    let mut listener = Listener::bind(&key).unwrap();
    let reader = UnixStream::connect(&listener.path).await.unwrap();
    let mut writer = listener.accept().await.unwrap();
    writer.write_all(b"{}").await.unwrap();
    drop(writer);

    let mut reply = Vec::new();
    authorize(reader, uid())
        .unwrap()
        .read_to_end(&mut reply)
        .await
        .unwrap();
    assert_eq!(reply, b"{}");
}
