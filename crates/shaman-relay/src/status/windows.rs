//! Reject remote clients in the kernel. Grant pipe access only to the
//! process token's user SID, even with a permissive default DACL.
use std::{
    ffi::{CStr, CString},
    io,
    mem::size_of,
    path::Path,
    ptr,
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{
            ConvertSidToStringSidA, ConvertStringSecurityDescriptorToSecurityDescriptorA,
        },
        GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_USER, TokenUser,
    },
};

fn user_sid() -> io::Result<String> {
    // GetCurrentProcessToken() is the non-owning pseudo-handle -4.
    // A TOKEN_USER followed by its SID fits in this aligned buffer
    // (SECURITY_MAX_SID_SIZE is 68 bytes). Fail closed on any error.
    let mut buffer = [0usize; 64];
    let mut used = 0;
    let mut sid = ptr::null_mut();
    // SAFETY: the token and SID remain in the aligned buffer until converted.
    // Windows allocates the NUL-terminated ASCII string for LocalFree.
    unsafe {
        let token = buffer.as_mut_ptr().cast::<TOKEN_USER>();
        if GetTokenInformation(
            (-4isize) as _,
            TokenUser,
            token.cast(),
            size_of_val(&buffer) as u32,
            &mut used,
        ) == 0
            || ConvertSidToStringSidA((*token).User.Sid, &mut sid) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let text = CStr::from_ptr(sid.cast()).to_string_lossy().into_owned();
        LocalFree(sid.cast());
        Ok(text)
    }
}

fn path(database: &Path) -> String {
    let key = &blake3::hash(database.as_os_str().as_encoded_bytes()).to_hex()[..32];
    format!(r"\\.\pipe\shaman-relay-{key}")
}

fn pipe(path: &str, user: &str, first: bool) -> io::Result<NamedPipeServer> {
    let acl = CString::new(format!("D:P(A;;GA;;;{user})")).unwrap();
    let mut descriptor = ptr::null_mut();
    // SAFETY: ACL text is NUL terminated. CreateNamedPipe copies the
    // descriptor synchronously. Release it even when creation fails.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorA(
            acl.as_ptr().cast(),
            1,
            &mut descriptor,
            ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = ServerOptions::new()
            .reject_remote_clients(true)
            .first_pipe_instance(first)
            .access_inbound(false)
            .create_with_security_attributes_raw(path, ptr::addr_of_mut!(attributes).cast());
        LocalFree(descriptor);
        result
    }
}

pub(super) struct Listener {
    path: String,
    user: String,
    next: NamedPipeServer,
}

impl Listener {
    pub(super) fn bind(key: &Path) -> io::Result<Self> {
        let path = path(key);
        let user = user_sid()?;
        let next = pipe(&path, &user, true)?;
        Ok(Self { path, user, next })
    }

    pub(super) async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        let connected = self.next.connect().await;
        // A client may close before ConnectNamedPipe completes. Replace
        // even a broken instance while keeping the pipe name claimed.
        let next = pipe(&self.path, &self.user, false)?;
        let client = std::mem::replace(&mut self.next, next);
        connected.map(|()| client)
    }
}

pub(super) async fn connect(key: &Path) -> io::Result<NamedPipeClient> {
    ClientOptions::new().write(false).open(path(key))
}

#[cfg(test)]
#[tokio::test]
async fn another_sid_cannot_read_status() {
    let key = std::env::temp_dir().join(format!("denied-{}", std::process::id()));
    let _server = pipe(&path(&key), "S-1-0-0", true).unwrap();
    assert_eq!(
        connect(&key).await.unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}
