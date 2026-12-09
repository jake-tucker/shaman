//! Cross-platform Hyper-V / vsock transport seam (`WslTransport`) and thin OS
//! socket shims for bidirectional Windows ↔ WSL2 Pairings (ADR-0103).
//!
//! - On Windows, binds and connects unprivileged `AF_HYPERV` sockets against
//!   `HV_GUID_VSOCK_TEMPLATE(port)` and an explicit per-boot `VmId` (never
//!   `HV_GUID_WILDCARD` and with zero HKLM registry writes).
//! - On Linux inside WSL2, binds `AF_VSOCK` on `VMADDR_CID_ANY` and connects to
//!   `VMADDR_CID_HOST`.
//! - On macOS, iOS, and non-WSL Linux, `can_dial()` is `false` and `bind`/`dial`
//!   return `ErrorKind::Unsupported`.

use std::{fmt, future::Future, io, pin::Pin, str::FromStr, sync::Arc};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{ByteStream, Wanted};

/// Address family for Windows Hyper-V sockets (`AF_HYPERV`).
pub const AF_HYPERV: u16 = 34;

/// Protocol number for raw Hyper-V stream sockets (`HV_PROTOCOL_RAW`).
pub const HV_PROTOCOL_RAW: i32 = 1;

/// Linux `AF_VSOCK` wildcard CID for listening (`VMADDR_CID_ANY`).
pub const VMADDR_CID_ANY: u32 = 0xFFFF_FFFF;

/// Linux `AF_VSOCK` CID for the Windows host (`VMADDR_CID_HOST`).
pub const VMADDR_CID_HOST: u32 = 2;

/// A WSL2 utility VM's per-boot Hyper-V identifier (`SOCKADDR_HV.VmId`),
/// discovered on Windows via `wslinfo --vm-id` and rotated on every VM restart.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VmId(pub Uuid);

impl From<Uuid> for VmId {
    fn from(uuid: Uuid) -> Self {
        Self(uuid)
    }
}

impl From<VmId> for Uuid {
    fn from(vm_id: VmId) -> Self {
        vm_id.0
    }
}

impl fmt::Display for VmId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for VmId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let trimmed = value.trim().trim_matches(|ch| ch == '{' || ch == '}');
        Uuid::parse_str(trimmed).map(Self)
    }
}

/// Win32 `GUID` layout used in `SOCKADDR_HV`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HvGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

/// Win32 `SOCKADDR_HV` layout (`hvsocket.h`, 36 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SockAddrHv {
    pub family: u16,
    pub reserved: u16,
    pub vm_id: HvGuid,
    pub service_id: HvGuid,
}

/// Maps a 32-bit Linux `AF_VSOCK` port into Windows's `HV_GUID_VSOCK_TEMPLATE`
/// (`00000000-facb-11e6-bd58-64006a7986d3`, replacing `Data1` with `port`).
pub const fn hv_vsock_service_id(port: u32) -> HvGuid {
    HvGuid {
        data1: port,
        data2: 0xfacb,
        data3: 0x11e6,
        data4: [0xbd, 0x58, 0x64, 0x00, 0x6a, 0x79, 0x86, 0xd3],
    }
}

/// Converts a [`VmId`] into a Win32 `GUID` matching `SOCKADDR_HV.VmId`.
pub fn vm_id_to_hv_guid(vm_id: VmId) -> HvGuid {
    let (data1, data2, data3, data4) = vm_id.0.as_fields();
    HvGuid {
        data1,
        data2,
        data3,
        data4: *data4,
    }
}

/// Constructs a `SOCKADDR_HV` targeting an explicit `(vm_id, port)` pair.
/// Never constructs `HV_GUID_WILDCARD`.
pub fn sockaddr_hv(vm_id: VmId, port: u32) -> SockAddrHv {
    SockAddrHv {
        family: AF_HYPERV,
        reserved: 0,
        vm_id: vm_id_to_hv_guid(vm_id),
        service_id: hv_vsock_service_id(port),
    }
}

/// Whether the given Linux environment and `/proc/version` contents indicate
/// execution inside WSL.
pub fn is_wsl_from(
    wsl_distro_name: Option<&str>,
    wsl_interop: Option<&str>,
    proc_version: Option<&str>,
) -> bool {
    if wsl_distro_name.is_some_and(|value| !value.trim().is_empty()) {
        return true;
    }
    if wsl_interop.is_some_and(|value| !value.trim().is_empty()) {
        return true;
    }
    proc_version.is_some_and(|version| {
        let lower = version.to_ascii_lowercase();
        lower.contains("microsoft") || lower.contains("wsl")
    })
}

/// Whether this Linux process is running inside WSL.
#[cfg(target_os = "linux")]
pub fn is_wsl() -> bool {
    let distro = std::env::var("WSL_DISTRO_NAME").ok();
    let interop = std::env::var("WSL_INTEROP").ok();
    let proc_version = std::fs::read_to_string("/proc/version").ok();
    is_wsl_from(
        distro.as_deref(),
        interop.as_deref(),
        proc_version.as_deref(),
    )
}

/// Whether this process is running inside WSL on Linux (`false` on every other
/// operating system).
pub fn running_in_wsl() -> bool {
    #[cfg(target_os = "linux")]
    {
        is_wsl()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Future returned by [`WslListener::accept`].
pub type WslAccept<'a> = Pin<Box<dyn Future<Output = io::Result<Box<dyn ByteStream>>> + Send + 'a>>;

/// Future returned by [`WslTransport::dial`].
pub type WslDial = Pin<Box<dyn Future<Output = io::Result<Box<dyn ByteStream>>> + Send>>;

/// An open Hyper-V / vsock listener accepting incoming byte streams.
pub trait WslListener: Send + Sync {
    /// Accepts the next incoming connection on this listener.
    fn accept(&self) -> WslAccept<'_>;

    /// The 32-bit vsock port this listener is bound to.
    fn port(&self) -> u32;

    /// The VM identifier this listener is bound to on Windows (`None` on Linux
    /// where `AF_VSOCK` binds `VMADDR_CID_ANY`).
    fn vm_id(&self) -> Option<VmId>;
}

/// Cross-platform seam for bidirectional Hyper-V (`AF_HYPERV`) and Linux
/// (`AF_VSOCK`) connections carrying ordinary Shaman pinned-key TLS 1.3.
pub trait WslTransport: Send + Sync {
    /// Whether this transport can dial `Way::Wsl` on this platform/environment.
    fn can_dial(&self) -> bool;

    /// The active WSL2 VM identifier currently tracked on Windows, if any.
    fn current_vm_id(&self) -> Option<VmId> {
        None
    }

    /// Updates the active WSL2 VM identifier tracked by this transport (Windows).
    fn set_vm_id(&self, _vm_id: Option<VmId>) {}

    /// Binds a listener on `(vm_id, port)`.
    fn bind(&self, vm_id: Option<VmId>, port: u32) -> io::Result<Box<dyn WslListener>>;

    /// Dials `(vm_id, port)` while `wanted` still holds.
    fn dial(&self, vm_id: Option<VmId>, port: u32, wanted: Wanted) -> WslDial;
}

/// The platform's real [`WslTransport`]:
/// - `AF_HYPERV` on Windows
/// - `AF_VSOCK` on Linux (with `can_dial() == is_wsl()`)
/// - unsupported stub on macOS, iOS, and other targets (`can_dial() == false`)
pub fn platform_wsl_transport() -> Arc<dyn WslTransport> {
    #[cfg(windows)]
    {
        Arc::new(windows_hv::WindowsHvTransport::new())
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux_vsock::LinuxVsockTransport::new())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Arc::new(UnsupportedWslTransport)
    }
}

/// A [`WslTransport`] for platforms that cannot dial or bind WSL sockets
/// (macOS, iOS, and tests simulating non-WSL environments).
#[derive(Clone, Copy, Debug, Default)]
pub struct UnsupportedWslTransport;

impl WslTransport for UnsupportedWslTransport {
    fn can_dial(&self) -> bool {
        false
    }

    fn bind(&self, _vm_id: Option<VmId>, _port: u32) -> io::Result<Box<dyn WslListener>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "WSL transport is only supported on Windows and WSL2 Linux",
        ))
    }

    fn dial(&self, _vm_id: Option<VmId>, _port: u32, _wanted: Wanted) -> WslDial {
        Box::pin(async {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "WSL transport is only supported on Windows and WSL2 Linux",
            ))
        })
    }
}

#[cfg(windows)]
mod windows_hv {
    use std::{
        io,
        mem::size_of,
        pin::Pin,
        sync::{
            Arc, Mutex as StdMutex, OnceLock,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll},
    };

    use tokio::io::{
        AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream, ReadBuf,
    };
    use windows_sys::Win32::Networking::WinSock::{
        INVALID_SOCKET, SD_BOTH, SD_SEND, SOCK_STREAM, SOCKADDR, SOCKET, SOCKET_ERROR, SOMAXCONN,
        WSADATA, WSAGetLastError, WSAStartup, accept, bind, closesocket, connect, listen, recv,
        send, shutdown, socket,
    };

    use super::{
        AF_HYPERV, HV_PROTOCOL_RAW, SockAddrHv, VmId, WslAccept, WslDial, WslListener,
        WslTransport, sockaddr_hv,
    };
    use crate::{ByteStream, Wanted, no_longer_wanted};

    const BRIDGE_BUFFER_BYTES: usize = 64 * 1024;

    fn ensure_winsock() -> io::Result<()> {
        static INIT: OnceLock<Result<(), i32>> = OnceLock::new();
        let result = *INIT.get_or_init(|| {
            let mut data: WSADATA = unsafe { std::mem::zeroed() };
            let code = unsafe { WSAStartup(0x0202, &raw mut data) };
            if code == 0 { Ok(()) } else { Err(code) }
        });
        result.map_err(io::Error::from_raw_os_error)
    }

    fn last_wsa_error() -> io::Error {
        let code = unsafe { WSAGetLastError() };
        io::Error::from_raw_os_error(code)
    }

    /// Thread-safe ownership of a Winsock `SOCKET` that closes at most once
    /// and can be shut down or closed from another thread to unblock a pending
    /// `accept`, `connect`, `recv`, or `send`.
    struct HvSocketHandle {
        raw: AtomicUsize,
    }

    impl HvSocketHandle {
        fn new(sock: SOCKET) -> Self {
            Self {
                raw: AtomicUsize::new(sock),
            }
        }

        fn load(&self) -> Option<SOCKET> {
            let sock = self.raw.load(Ordering::Acquire);
            (sock != INVALID_SOCKET).then_some(sock)
        }

        fn shutdown_send(&self) {
            if let Some(sock) = self.load() {
                unsafe {
                    shutdown(sock, SD_SEND);
                }
            }
        }

        fn shutdown_both(&self) {
            if let Some(sock) = self.load() {
                unsafe {
                    shutdown(sock, SD_BOTH);
                }
            }
        }

        fn close(&self) {
            let sock = self.raw.swap(INVALID_SOCKET, Ordering::AcqRel);
            if sock != INVALID_SOCKET {
                unsafe {
                    closesocket(sock);
                }
            }
        }
    }

    impl Drop for HvSocketHandle {
        fn drop(&mut self) {
            self.close();
        }
    }

    struct CloseOnDrop(Option<Arc<HvSocketHandle>>);

    impl CloseOnDrop {
        fn disarm(&mut self) {
            self.0 = None;
        }
    }

    impl Drop for CloseOnDrop {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.close();
            }
        }
    }

    /// Async `ByteStream` adapter over a connected Windows `AF_HYPERV` socket.
    struct HvStream {
        io: DuplexStream,
        socket: Arc<HvSocketHandle>,
    }

    impl HvStream {
        fn from_handle(socket: Arc<HvSocketHandle>) -> Self {
            let (client_side, bridge_side) = tokio::io::duplex(BRIDGE_BUFFER_BYTES);
            let (mut bridge_rx, mut bridge_tx) = tokio::io::split(bridge_side);
            let runtime = tokio::runtime::Handle::current();

            let reader_socket = Arc::clone(&socket);
            let reader_runtime = runtime.clone();
            tokio::task::spawn_blocking(move || {
                let mut buf = vec![0u8; 16 * 1024];
                while let Some(sock) = reader_socket.load() {
                    let read = unsafe { recv(sock, buf.as_mut_ptr(), buf.len() as i32, 0) };
                    if read <= 0 {
                        let _ = reader_runtime.block_on(bridge_tx.shutdown());
                        break;
                    }
                    if reader_runtime
                        .block_on(bridge_tx.write_all(&buf[..read as usize]))
                        .is_err()
                    {
                        break;
                    }
                }
            });

            let writer_socket = Arc::clone(&socket);
            tokio::task::spawn_blocking(move || {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    match runtime.block_on(bridge_rx.read(&mut buf)) {
                        Ok(0) => {
                            writer_socket.shutdown_send();
                            break;
                        }
                        Ok(mut remaining) => {
                            let mut offset = 0;
                            while remaining > 0 {
                                let Some(sock) = writer_socket.load() else {
                                    return;
                                };
                                let written = unsafe {
                                    send(sock, buf[offset..].as_ptr(), remaining as i32, 0)
                                };
                                if written == SOCKET_ERROR || written <= 0 {
                                    return;
                                }
                                offset += written as usize;
                                remaining -= written as usize;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                io: client_side,
                socket,
            }
        }
    }

    impl Drop for HvStream {
        fn drop(&mut self) {
            self.socket.shutdown_both();
        }
    }

    impl AsyncRead for HvStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.io).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for HvStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.io).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.io).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.io).poll_shutdown(cx)
        }
    }

    struct HvListener {
        socket: Arc<HvSocketHandle>,
        accept_lock: tokio::sync::Mutex<()>,
        vm_id: VmId,
        port: u32,
    }

    impl Drop for HvListener {
        fn drop(&mut self) {
            self.socket.close();
        }
    }

    impl WslListener for HvListener {
        fn accept(&self) -> WslAccept<'_> {
            Box::pin(async move {
                let _guard = self.accept_lock.lock().await;
                let listener = Arc::clone(&self.socket);
                let accepted = tokio::task::spawn_blocking(move || {
                    let Some(sock) = listener.load() else {
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            "Hyper-V listener closed",
                        ));
                    };
                    let peer = unsafe { accept(sock, std::ptr::null_mut(), std::ptr::null_mut()) };
                    if peer == INVALID_SOCKET {
                        return Err(last_wsa_error());
                    }
                    Ok(Arc::new(HvSocketHandle::new(peer)))
                })
                .await
                .map_err(io::Error::other)??;
                Ok(Box::new(HvStream::from_handle(accepted)) as Box<dyn ByteStream>)
            })
        }

        fn port(&self) -> u32 {
            self.port
        }

        fn vm_id(&self) -> Option<VmId> {
            Some(self.vm_id)
        }
    }

    pub(super) struct WindowsHvTransport {
        vm_id: StdMutex<Option<VmId>>,
    }

    impl WindowsHvTransport {
        pub(super) fn new() -> Self {
            Self {
                vm_id: StdMutex::new(None),
            }
        }
    }

    impl WslTransport for WindowsHvTransport {
        fn can_dial(&self) -> bool {
            true
        }

        fn current_vm_id(&self) -> Option<VmId> {
            *self.vm_id.lock().expect("WSL VmId lock is not poisoned")
        }

        fn set_vm_id(&self, vm_id: Option<VmId>) {
            *self.vm_id.lock().expect("WSL VmId lock is not poisoned") = vm_id;
        }

        fn bind(&self, vm_id: Option<VmId>, port: u32) -> io::Result<Box<dyn WslListener>> {
            let Some(vm_id) = vm_id else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows AF_HYPERV listener requires an explicit WSL2 VmId",
                ));
            };
            ensure_winsock()?;
            let sock = unsafe { socket(AF_HYPERV as i32, SOCK_STREAM, HV_PROTOCOL_RAW) };
            if sock == INVALID_SOCKET {
                return Err(last_wsa_error());
            }
            let handle = Arc::new(HvSocketHandle::new(sock));
            let addr = sockaddr_hv(vm_id, port);
            let bound = unsafe {
                bind(
                    sock,
                    (&raw const addr).cast::<SOCKADDR>(),
                    size_of::<SockAddrHv>() as i32,
                )
            };
            if bound == SOCKET_ERROR {
                return Err(last_wsa_error());
            }
            if unsafe { listen(sock, SOMAXCONN as i32) } == SOCKET_ERROR {
                return Err(last_wsa_error());
            }
            Ok(Box::new(HvListener {
                socket: handle,
                accept_lock: tokio::sync::Mutex::new(()),
                vm_id,
                port,
            }))
        }

        fn dial(&self, vm_id: Option<VmId>, port: u32, wanted: Wanted) -> WslDial {
            let target_vm_id = vm_id.or_else(|| self.current_vm_id());
            Box::pin(async move {
                let Some(vm_id) = target_vm_id else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotConnected,
                        "WSL2 VM is not running (no active VmId)",
                    ));
                };
                if !wanted.still() {
                    return Err(no_longer_wanted());
                }
                ensure_winsock()?;
                let sock = unsafe { socket(AF_HYPERV as i32, SOCK_STREAM, HV_PROTOCOL_RAW) };
                if sock == INVALID_SOCKET {
                    return Err(last_wsa_error());
                }
                let handle = Arc::new(HvSocketHandle::new(sock));
                let mut cancel_guard = CloseOnDrop(Some(Arc::clone(&handle)));
                let connecting_handle = Arc::clone(&handle);
                let connecting = tokio::task::spawn_blocking(move || {
                    let Some(sock) = connecting_handle.load() else {
                        return Err(no_longer_wanted());
                    };
                    let addr = sockaddr_hv(vm_id, port);
                    let result = unsafe {
                        connect(
                            sock,
                            (&raw const addr).cast::<SOCKADDR>(),
                            size_of::<SockAddrHv>() as i32,
                        )
                    };
                    if result == SOCKET_ERROR {
                        return Err(last_wsa_error());
                    }
                    Ok(())
                });
                let mut interest = wanted.0;
                let connected = tokio::select! {
                    biased;
                    () = async { while interest.changed().await.is_ok() {} } => {
                        handle.close();
                        return Err(no_longer_wanted());
                    }
                    result = connecting => result.map_err(io::Error::other)?,
                };
                connected?;
                cancel_guard.disarm();
                Ok(Box::new(HvStream::from_handle(handle)) as Box<dyn ByteStream>)
            })
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_vsock {
    use std::{
        io,
        mem::size_of,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        pin::Pin,
        sync::{Mutex as StdMutex, OnceLock},
        task::{Context, Poll},
    };

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, unix::AsyncFd};

    use super::{
        VMADDR_CID_ANY, VMADDR_CID_HOST, VmId, WslAccept, WslDial, WslListener, WslTransport,
        is_wsl,
    };
    use crate::{ByteStream, Wanted, no_longer_wanted};

    fn make_sockaddr_vm(cid: u32, port: u32) -> libc::sockaddr_vm {
        let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        addr.svm_cid = cid;
        addr.svm_port = port;
        addr
    }

    fn open_vsock() -> io::Result<OwnedFd> {
        let fd = unsafe {
            libc::socket(
                libc::AF_VSOCK,
                libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Registers a socket this side owns into the Tokio reactor.
    fn register(fd: OwnedFd) -> io::Result<AsyncFd<OwnedFd>> {
        // SAFETY: an `OwnedFd` is an open descriptor that only it closes, and
        // its `as_raw_fd` always answers that same descriptor; the `AsyncFd`
        // takes ownership of it, so it stays open for as long as it is
        // registered.
        Ok(unsafe { AsyncFd::register(fd) }?)
    }

    struct VsockStream {
        fd: AsyncFd<OwnedFd>,
    }

    impl AsyncRead for VsockStream {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            loop {
                let mut guard = match self.fd.poll_read_ready(cx) {
                    Poll::Ready(Ok(guard)) => guard,
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    Poll::Pending => return Poll::Pending,
                };
                let unfilled = buf.initialize_unfilled();
                match guard.try_io(|inner| {
                    let read = unsafe {
                        libc::recv(
                            inner.as_raw_fd(),
                            unfilled.as_mut_ptr().cast::<libc::c_void>(),
                            unfilled.len(),
                            0,
                        )
                    };
                    if read < 0 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(read as usize)
                    }
                }) {
                    Ok(Ok(read)) => {
                        buf.advance(read);
                        return Poll::Ready(Ok(()));
                    }
                    Ok(Err(error)) => return Poll::Ready(Err(error)),
                    Err(_would_block) => continue,
                }
            }
        }
    }

    impl AsyncWrite for VsockStream {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            loop {
                let mut guard = match self.fd.poll_write_ready(cx) {
                    Poll::Ready(Ok(guard)) => guard,
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    Poll::Pending => return Poll::Pending,
                };
                match guard.try_io(|inner| {
                    let written = unsafe {
                        libc::send(
                            inner.as_raw_fd(),
                            buf.as_ptr().cast::<libc::c_void>(),
                            buf.len(),
                            libc::MSG_NOSIGNAL,
                        )
                    };
                    if written < 0 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(written as usize)
                    }
                }) {
                    Ok(result) => return Poll::Ready(result),
                    Err(_would_block) => continue,
                }
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let result = unsafe { libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_WR) };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ENOTCONN) {
                    return Poll::Ready(Ok(()));
                }
                return Poll::Ready(Err(error));
            }
            Poll::Ready(Ok(()))
        }
    }

    struct VsockListener {
        /// Lazily registered into the Tokio reactor on first `accept()` so
        /// synchronous `bind()` probes work even outside a Tokio runtime.
        raw: StdMutex<Option<OwnedFd>>,
        async_fd: OnceLock<AsyncFd<OwnedFd>>,
        port: u32,
    }

    impl VsockListener {
        fn reactor_fd(&self) -> io::Result<&AsyncFd<OwnedFd>> {
            if let Some(fd) = self.async_fd.get() {
                return Ok(fd);
            }
            let mut raw = self
                .raw
                .lock()
                .expect("vsock listener lock is not poisoned");
            if let Some(fd) = self.async_fd.get() {
                return Ok(fd);
            }
            let owned = raw.take().ok_or_else(|| {
                io::Error::new(io::ErrorKind::BrokenPipe, "vsock listener already closed")
            })?;
            let registered = register(owned)?;
            let _ = self.async_fd.set(registered);
            Ok(self.async_fd.get().expect("async_fd was just initialized"))
        }
    }

    impl WslListener for VsockListener {
        fn accept(&self) -> WslAccept<'_> {
            Box::pin(async move {
                let async_fd = self.reactor_fd()?;
                loop {
                    let mut guard = async_fd.readable().await?;
                    match guard.try_io(|inner| {
                        let peer = unsafe {
                            libc::accept4(
                                inner.as_raw_fd(),
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                                libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                            )
                        };
                        if peer < 0 {
                            Err(io::Error::last_os_error())
                        } else {
                            Ok(unsafe { OwnedFd::from_raw_fd(peer) })
                        }
                    }) {
                        Ok(Ok(peer)) => {
                            return Ok(Box::new(VsockStream {
                                fd: register(peer)?,
                            }) as Box<dyn ByteStream>);
                        }
                        Ok(Err(error)) => return Err(error),
                        Err(_would_block) => continue,
                    }
                }
            })
        }

        fn port(&self) -> u32 {
            self.port
        }

        fn vm_id(&self) -> Option<VmId> {
            None
        }
    }

    pub(super) struct LinuxVsockTransport;

    impl LinuxVsockTransport {
        pub(super) fn new() -> Self {
            Self
        }
    }

    impl WslTransport for LinuxVsockTransport {
        fn can_dial(&self) -> bool {
            is_wsl()
        }

        fn bind(&self, _vm_id: Option<VmId>, port: u32) -> io::Result<Box<dyn WslListener>> {
            let fd = open_vsock()?;
            let addr = make_sockaddr_vm(VMADDR_CID_ANY, port);
            let bound = unsafe {
                libc::bind(
                    fd.as_raw_fd(),
                    (&raw const addr).cast::<libc::sockaddr>(),
                    size_of::<libc::sockaddr_vm>() as libc::socklen_t,
                )
            };
            if bound < 0 {
                return Err(io::Error::last_os_error());
            }
            if unsafe { libc::listen(fd.as_raw_fd(), 128) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Box::new(VsockListener {
                raw: StdMutex::new(Some(fd)),
                async_fd: OnceLock::new(),
                port,
            }))
        }

        fn dial(&self, _vm_id: Option<VmId>, port: u32, wanted: Wanted) -> WslDial {
            Box::pin(async move {
                if !wanted.still() {
                    return Err(no_longer_wanted());
                }
                let fd = open_vsock()?;
                let addr = make_sockaddr_vm(VMADDR_CID_HOST, port);
                let result = unsafe {
                    libc::connect(
                        fd.as_raw_fd(),
                        (&raw const addr).cast::<libc::sockaddr>(),
                        size_of::<libc::sockaddr_vm>() as libc::socklen_t,
                    )
                };
                if result < 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EINPROGRESS) {
                        return Err(error);
                    }
                    let async_fd = register(fd)?;
                    let mut interest = wanted.0;
                    tokio::select! {
                        biased;
                        () = async { while interest.changed().await.is_ok() {} } => {
                            return Err(no_longer_wanted());
                        }
                        ready = async_fd.writable() => {
                            let _guard = ready?;
                        }
                    }
                    let mut so_error: libc::c_int = 0;
                    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
                    let opt = unsafe {
                        libc::getsockopt(
                            async_fd.as_raw_fd(),
                            libc::SOL_SOCKET,
                            libc::SO_ERROR,
                            (&raw mut so_error).cast::<libc::c_void>(),
                            &raw mut len,
                        )
                    };
                    if opt < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if so_error != 0 {
                        return Err(io::Error::from_raw_os_error(so_error));
                    }
                    return Ok(Box::new(VsockStream { fd: async_fd }) as Box<dyn ByteStream>);
                }
                Ok(Box::new(VsockStream { fd: register(fd)? }) as Box<dyn ByteStream>)
            })
        }
    }
}

/// Injectable virtual `(vm_id, port)` [`WslTransport`] for cross-platform
/// unit and two-server integration tests on Windows, macOS, and Linux.
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use std::{
        collections::HashMap,
        io,
        sync::{Arc, Mutex as StdMutex},
    };

    use tokio::sync::{Mutex as AsyncMutex, mpsc};

    use super::{VmId, WslAccept, WslDial, WslListener, WslTransport};
    use crate::{ByteStream, Wanted, no_longer_wanted};

    const VIRTUAL_BUFFER_BYTES: usize = 64 * 1024;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Side {
        WindowsHost,
        WslDistro,
    }

    struct BusState {
        /// Active virtual VM ID (`None` simulates a stopped WSL2 VM).
        vm_id: Option<VmId>,
        /// Listeners bound by Windows (`AF_HYPERV` on `(vm_id, port)`).
        windows_listeners: HashMap<(VmId, u32), mpsc::Sender<Box<dyn ByteStream>>>,
        /// Listeners bound by WSL2 distros (`AF_VSOCK` inside the VM on `port`).
        wsl_listeners: HashMap<(VmId, u32), mpsc::Sender<Box<dyn ByteStream>>>,
    }

    /// An in-memory bidirectional Hyper-V / vsock fabric shared between a
    /// simulated Windows host Server and one or more simulated WSL2 distro
    /// Servers.
    #[derive(Clone)]
    pub struct VirtualWslBus {
        state: Arc<StdMutex<BusState>>,
    }

    impl VirtualWslBus {
        pub fn new(initial_vm_id: VmId) -> Self {
            Self {
                state: Arc::new(StdMutex::new(BusState {
                    vm_id: Some(initial_vm_id),
                    windows_listeners: HashMap::new(),
                    wsl_listeners: HashMap::new(),
                })),
            }
        }

        /// The active VM identifier on the virtual bus.
        pub fn vm_id(&self) -> Option<VmId> {
            self.state
                .lock()
                .expect("virtual WSL bus lock is not poisoned")
                .vm_id
        }

        /// Simulates a WSL2 VM restart (or shutdown when `None`), rotating the
        /// active `VmId` seen by WSL2 distros. Existing Windows listeners stay
        /// bound to their previous `VmId` until re-bound, matching Hyper-V.
        pub fn rotate_vm_id(&self, new_vm_id: Option<VmId>) {
            let mut state = self
                .state
                .lock()
                .expect("virtual WSL bus lock is not poisoned");
            state.vm_id = new_vm_id;
            // A WSL2 VM restart drops listeners inside the previous VM instance.
            state.wsl_listeners.clear();
        }

        /// A [`WslTransport`] acting as the Windows host side (`AF_HYPERV`).
        pub fn windows_transport(&self) -> Arc<dyn WslTransport> {
            let initial = self.vm_id();
            Arc::new(VirtualWslTransport {
                bus: self.clone(),
                side: Side::WindowsHost,
                windows_vm_id: StdMutex::new(initial),
            })
        }

        /// A [`WslTransport`] acting as a WSL2 Linux distro (`AF_VSOCK`).
        pub fn wsl_transport(&self) -> Arc<dyn WslTransport> {
            Arc::new(VirtualWslTransport {
                bus: self.clone(),
                side: Side::WslDistro,
                windows_vm_id: StdMutex::new(None),
            })
        }
    }

    struct VirtualWslTransport {
        bus: VirtualWslBus,
        side: Side,
        /// The `VmId` the Windows host side currently knows (updated via
        /// [`WslTransport::set_vm_id`] when Windows detects a VM restart).
        windows_vm_id: StdMutex<Option<VmId>>,
    }

    struct VirtualWslListener {
        bus: VirtualWslBus,
        side: Side,
        key: (VmId, u32),
        incoming: AsyncMutex<mpsc::Receiver<Box<dyn ByteStream>>>,
    }

    impl Drop for VirtualWslListener {
        fn drop(&mut self) {
            let mut state = self
                .bus
                .state
                .lock()
                .expect("virtual WSL bus lock is not poisoned");
            let map = match self.side {
                Side::WindowsHost => &mut state.windows_listeners,
                Side::WslDistro => &mut state.wsl_listeners,
            };
            map.remove(&self.key);
        }
    }

    impl WslListener for VirtualWslListener {
        fn accept(&self) -> WslAccept<'_> {
            Box::pin(async move {
                let mut incoming = self.incoming.lock().await;
                incoming.recv().await.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "virtual WSL listener closed",
                    )
                })
            })
        }

        fn port(&self) -> u32 {
            self.key.1
        }

        fn vm_id(&self) -> Option<VmId> {
            match self.side {
                Side::WindowsHost => Some(self.key.0),
                Side::WslDistro => None,
            }
        }
    }

    impl WslTransport for VirtualWslTransport {
        fn can_dial(&self) -> bool {
            true
        }

        fn current_vm_id(&self) -> Option<VmId> {
            match self.side {
                Side::WindowsHost => *self
                    .windows_vm_id
                    .lock()
                    .expect("virtual Windows VmId lock is not poisoned"),
                Side::WslDistro => None,
            }
        }

        fn set_vm_id(&self, vm_id: Option<VmId>) {
            if self.side == Side::WindowsHost {
                *self
                    .windows_vm_id
                    .lock()
                    .expect("virtual Windows VmId lock is not poisoned") = vm_id;
            }
        }

        fn bind(&self, vm_id: Option<VmId>, port: u32) -> io::Result<Box<dyn WslListener>> {
            let mut state = self
                .bus
                .state
                .lock()
                .expect("virtual WSL bus lock is not poisoned");
            let key_vm_id = match self.side {
                Side::WindowsHost => vm_id.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Windows AF_HYPERV listener requires an explicit WSL2 VmId",
                    )
                })?,
                Side::WslDistro => state.vm_id.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotConnected,
                        "virtual WSL2 VM is not running",
                    )
                })?,
            };
            let map = match self.side {
                Side::WindowsHost => &mut state.windows_listeners,
                Side::WslDistro => &mut state.wsl_listeners,
            };
            if map.contains_key(&(key_vm_id, port)) {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("virtual WSL port {port} is already bound on VM {key_vm_id}"),
                ));
            }
            let (tx, rx) = mpsc::channel(32);
            map.insert((key_vm_id, port), tx);
            Ok(Box::new(VirtualWslListener {
                bus: self.bus.clone(),
                side: self.side,
                key: (key_vm_id, port),
                incoming: AsyncMutex::new(rx),
            }))
        }

        fn dial(&self, vm_id: Option<VmId>, port: u32, wanted: Wanted) -> WslDial {
            let bus = self.bus.clone();
            let side = self.side;
            let resolved_vm_id = match side {
                Side::WindowsHost => vm_id.or_else(|| self.current_vm_id()),
                Side::WslDistro => bus.vm_id(),
            };
            Box::pin(async move {
                if !wanted.still() {
                    return Err(no_longer_wanted());
                }
                let Some(target_vm_id) = resolved_vm_id else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotConnected,
                        "WSL2 VM is not running (no active VmId)",
                    ));
                };
                let listener = {
                    let state = bus
                        .state
                        .lock()
                        .expect("virtual WSL bus lock is not poisoned");
                    let map = match side {
                        // Windows dials a WSL2 distro's listener.
                        Side::WindowsHost => &state.wsl_listeners,
                        // WSL2 dials the Windows host's listener.
                        Side::WslDistro => &state.windows_listeners,
                    };
                    map.get(&(target_vm_id, port)).cloned()
                };
                let Some(listener) = listener else {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionRefused,
                        format!("no virtual WSL listener on ({target_vm_id}, {port})"),
                    ));
                };
                let (client_end, server_end) = tokio::io::duplex(VIRTUAL_BUFFER_BYTES);
                listener.send(Box::new(server_end)).await.map_err(|_| {
                    io::Error::new(io::ErrorKind::ConnectionRefused, "listener gone")
                })?;
                Ok(Box::new(client_end) as Box<dyn ByteStream>)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::watch;

    use super::*;

    #[test]
    fn hv_vsock_service_id_matches_microsoft_template() {
        let port = 0x5348_1234;
        let guid = hv_vsock_service_id(port);
        assert_eq!(guid.data1, 0x5348_1234);
        assert_eq!(guid.data2, 0xfacb);
        assert_eq!(guid.data3, 0x11e6);
        assert_eq!(guid.data4, [0xbd, 0x58, 0x64, 0x00, 0x6a, 0x79, 0x86, 0xd3]);
        assert_eq!(std::mem::size_of::<SockAddrHv>(), 36);
    }

    #[test]
    fn vm_id_parses_with_or_without_braces() {
        let raw = "12345678-1234-5678-9abc-def012345678";
        let plain: VmId = raw.parse().unwrap();
        let braced: VmId = format!("{{{raw}}}").parse().unwrap();
        assert_eq!(plain, braced);
        let addr = sockaddr_hv(plain, 0x5349_0001);
        assert_eq!(addr.family, AF_HYPERV);
        assert_eq!(addr.reserved, 0);
        assert_eq!(addr.vm_id.data1, 0x1234_5678);
        assert_eq!(addr.service_id.data1, 0x5349_0001);
    }

    #[test]
    fn is_wsl_from_detects_env_and_proc_version() {
        assert!(!is_wsl_from(None, None, None));
        assert!(!is_wsl_from(
            Some(""),
            Some("   "),
            Some("Linux version 6.8.0-generic (buildd@lcy02)")
        ));
        assert!(is_wsl_from(Some("Ubuntu"), None, None));
        assert!(is_wsl_from(None, Some("/run/WSL/123_interop"), None));
        assert!(is_wsl_from(
            None,
            None,
            Some("Linux version 6.6.36.3-microsoft-standard-WSL2")
        ));
        assert!(is_wsl_from(
            None,
            None,
            Some("Linux version 5.15.0-WSL-custom")
        ));
    }

    #[tokio::test]
    async fn virtual_wsl_bus_routes_both_directions_and_enforces_vm_id_rotation() {
        let vm1 = VmId(Uuid::new_v4());
        let vm2 = VmId(Uuid::new_v4());
        let bus = testing::VirtualWslBus::new(vm1);
        let windows = bus.windows_transport();
        let wsl = bus.wsl_transport();
        let (_hold, wanted_rx) = watch::channel(());

        // Windows never allows wildcard binding (`vm_id = None`).
        assert_eq!(
            windows.bind(None, 0x5349_0001).err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidInput)
        );

        // Direction 1: Windows -> WSL2
        let wsl_listener = wsl.bind(None, 0x5348_0001).unwrap();
        // Duplicate bind on same vsock port returns AddrInUse.
        assert_eq!(
            wsl.bind(None, 0x5348_0001).err().map(|e| e.kind()),
            Some(io::ErrorKind::AddrInUse)
        );
        let accept = tokio::spawn(async move {
            let mut stream = wsl_listener.accept().await.unwrap();
            let mut buf = [0u8; 4];
            stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ping");
            stream.write_all(b"pong").await.unwrap();
        });
        let mut client = windows
            .dial(Some(vm1), 0x5348_0001, Wanted(wanted_rx.clone()))
            .await
            .unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong");
        accept.await.unwrap();

        // Direction 2: WSL2 -> Windows, then VM restart rotates VmId
        let win_listener_v1 = windows.bind(Some(vm1), 0x5349_0001).unwrap();
        let accept_v1 = tokio::spawn(async move {
            let mut stream = win_listener_v1.accept().await.unwrap();
            stream.write_all(b"v1").await.unwrap();
        });
        let mut from_wsl = wsl
            .dial(None, 0x5349_0001, Wanted(wanted_rx.clone()))
            .await
            .unwrap();
        let mut greeting = [0u8; 2];
        from_wsl.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"v1");
        accept_v1.await.unwrap();

        // Rotate VmId: old listener is unreachable until Windows re-binds to vm2.
        bus.rotate_vm_id(Some(vm2));
        let err = wsl
            .dial(None, 0x5349_0001, Wanted(wanted_rx.clone()))
            .await
            .err()
            .expect("old VmId listener is unreachable after rotation");
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);

        windows.set_vm_id(Some(vm2));
        let win_listener_v2 = windows.bind(Some(vm2), 0x5349_0001).unwrap();
        let accept_v2 = tokio::spawn(async move {
            let mut stream = win_listener_v2.accept().await.unwrap();
            stream.write_all(b"v2").await.unwrap();
        });
        let mut from_wsl_v2 = wsl
            .dial(None, 0x5349_0001, Wanted(wanted_rx))
            .await
            .unwrap();
        from_wsl_v2.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"v2");
        accept_v2.await.unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_af_hyperv_probe_returns_typed_io_errors_without_panicking() {
        let transport = platform_wsl_transport();
        assert!(transport.can_dial());
        // Wildcard bind is explicitly refused without touching Winsock.
        assert_eq!(
            transport.bind(None, 0x5349_FFFE).err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidInput)
        );
        // Binding and dialling a random nonexistent VmId must return clean
        // typed I/O errors without panicking even when WSL2 is absent.
        let missing_vm = VmId(Uuid::new_v4());
        let bind_err = transport
            .bind(Some(missing_vm), 0x5349_FFFE)
            .err()
            .expect("nonexistent VmId cannot be bound");
        assert!(
            bind_err.raw_os_error().is_some() || bind_err.kind() != io::ErrorKind::Other,
            "expected typed OS error from AF_HYPERV bind, got: {bind_err:?}"
        );
        let (_hold, wanted_rx) = watch::channel(());
        let dial_err = transport
            .dial(Some(missing_vm), 0x5348_FFFE, Wanted(wanted_rx))
            .await
            .err()
            .expect("nonexistent VmId cannot be dialled");
        assert!(
            dial_err.raw_os_error().is_some() || dial_err.kind() != io::ErrorKind::Other,
            "expected typed OS error from AF_HYPERV connect, got: {dial_err:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_af_vsock_probe_returns_typed_io_errors_without_panicking() {
        let transport = platform_wsl_transport();
        // Dialing an unused high vsock port either fails with EAFNOSUPPORT /
        // ENODEV when vsock is unavailable or ECONNREFUSED / ETIMEDOUT /
        // ENETUNREACH on a vsock-capable host — never panics.
        let (_hold, wanted_rx) = watch::channel(());
        let result = tokio::time::timeout(
            tokio::time::Duration::from_secs(2),
            transport.dial(None, 0x5349_FFFE, Wanted(wanted_rx)),
        )
        .await;
        if let Ok(Err(error)) = result {
            assert!(
                error.raw_os_error().is_some() || error.kind() != io::ErrorKind::Other,
                "expected typed OS error from AF_VSOCK connect, got: {error:?}"
            );
        }
        // Attempting bind on a high port also either binds cleanly (when vsock
        // kernel support exists) or returns a clean typed OS error.
        if let Err(error) = transport.bind(None, 0x5348_FFFE) {
            assert!(
                error.raw_os_error().is_some() || error.kind() != io::ErrorKind::Other,
                "expected typed OS error from AF_VSOCK bind, got: {error:?}"
            );
        }
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    #[tokio::test]
    async fn non_wsl_platforms_report_unsupported_and_non_diallable() {
        let transport = platform_wsl_transport();
        assert!(!transport.can_dial());
        assert_eq!(
            transport.bind(None, 0x5348_0001).err().map(|e| e.kind()),
            Some(io::ErrorKind::Unsupported)
        );
        let (_hold, wanted_rx) = watch::channel(());
        assert_eq!(
            transport
                .dial(None, 0x5348_0001, Wanted(wanted_rx))
                .await
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::Unsupported)
        );
    }
}
