//! Throwaway probe for issue #982:
//! Verifies `swtpm 0.7.3` Unix-socket wire framing and full `tpm2-protocol` 1.2.5
//! round-trip (hybrid SRK, Create/Load/Sign/FlushContext, restart persistence,
//! post-clear `TPM_RC_INTEGRITY`, and persistent `0x81000001` SRK) on Ubuntu 24.04.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ring::digest::{SHA256, digest};
use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use tpm2_protocol::basic::{TpmHandle, TpmUint16};
use tpm2_protocol::data::{
    Tpm2bAuth, Tpm2bData, Tpm2bDigest, Tpm2bEccParameter, Tpm2bNonce, Tpm2bPrivate, Tpm2bPublic,
    Tpm2bSensitiveCreate, Tpm2bSensitiveData, TpmAlgId, TpmEccCurve, TpmRc, TpmRcBase, TpmRh,
    TpmSt, TpmaObject, TpmaSession, TpmlPcrSelection, TpmsAuthCommand, TpmsEccParms, TpmsEccPoint,
    TpmsSchemeHash, TpmsSensitiveCreate, TpmtEccScheme, TpmtKdfScheme, TpmtPublic, TpmtSigScheme,
    TpmtSymDefObject, TpmtTkHashcheck, TpmuAsymScheme, TpmuPublicId, TpmuPublicParms,
    TpmuSigScheme, TpmuSignature, TpmuSymKeyBits, TpmuSymMode,
};
use tpm2_protocol::frame::{
    TpmCreateCommand, TpmCreatePrimaryCommand, TpmCreatePrimaryResponse, TpmCreateResponse,
    TpmEvictControlCommand, TpmEvictControlResponse, TpmFlushContextCommand,
    TpmFlushContextResponse, TpmFrame, TpmLoadCommand, TpmLoadResponse, TpmReadPublicCommand,
    TpmReadPublicResponse, TpmResponse, TpmSignCommand, TpmSignResponse, TpmUnmarshalBody,
    tpm_marshal_command,
};
use tpm2_protocol::{TpmSized, TpmWriter};

const PERSISTENT_SRK: u32 = 0x8100_0001;
const TPM_RH_OWNER: u32 = 0x4000_0001;
const TPM_RS_PW: u32 = 0x4000_0009;

/// Exact framing mode spoken by `swtpm socket --server type=unixio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    /// Raw TPM 2.0 command bytes (identical to `/dev/tpmrm0`).
    Raw,
    /// `tcti-swtpm` / `mssim` data socket framing:
    /// request = u32_be(8 = TPM_SEND_COMMAND) || u8(locality=0) || u32_be(len) || cmd
    /// response = u32_be(len) || resp || u32_be(0)
    Mssim,
}

trait TpmTransport {
    fn transmit(&mut self, cmd: &[u8]) -> io::Result<Vec<u8>>;
}

struct SwtpmTransport {
    sock_path: PathBuf,
    framing: Framing,
    stream: Option<UnixStream>,
}

impl SwtpmTransport {
    fn new(sock_path: PathBuf, framing: Framing) -> Self {
        Self {
            sock_path,
            framing,
            stream: None,
        }
    }

    fn connect(&mut self) -> io::Result<&mut UnixStream> {
        if self.stream.is_none() {
            let s = UnixStream::connect(&self.sock_path)?;
            s.set_read_timeout(Some(Duration::from_secs(3)))?;
            s.set_write_timeout(Some(Duration::from_secs(3)))?;
            self.stream = Some(s);
        }
        Ok(self.stream.as_mut().unwrap())
    }
}

impl TpmTransport for SwtpmTransport {
    fn transmit(&mut self, cmd: &[u8]) -> io::Result<Vec<u8>> {
        let framing = self.framing;
        let stream = self.connect()?;
        match framing {
            Framing::Raw => {
                stream.write_all(cmd)?;
                let mut hdr = [0u8; 10];
                stream.read_exact(&mut hdr)?;
                let total_len = u32::from_be_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
                if total_len < 10 || total_len > 8192 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid raw TPM response length {total_len} (hdr={hdr:02x?})"),
                    ));
                }
                let mut resp = vec![0u8; total_len];
                resp[..10].copy_from_slice(&hdr);
                stream.read_exact(&mut resp[10..])?;
                Ok(resp)
            }
            Framing::Mssim => {
                let mut framed = Vec::with_capacity(9 + cmd.len());
                framed.extend_from_slice(&8u32.to_be_bytes()); // TPM_SEND_COMMAND
                framed.push(0u8); // locality 0
                framed.extend_from_slice(&(cmd.len() as u32).to_be_bytes());
                framed.extend_from_slice(cmd);
                stream.write_all(&framed)?;

                let mut len_buf = [0u8; 4];
                stream.read_exact(&mut len_buf)?;
                let resp_len = u32::from_be_bytes(len_buf) as usize;
                if resp_len < 10 || resp_len > 8192 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid mssim response length {resp_len}"),
                    ));
                }
                let mut resp = vec![0u8; resp_len];
                stream.read_exact(&mut resp)?;
                let mut ack = [0u8; 4];
                stream.read_exact(&mut ack)?;
                Ok(resp)
            }
        }
    }
}

struct SwtpmProc {
    child: Child,
    data_sock: PathBuf,
}

impl SwtpmProc {
    fn start(dir: &Path, with_ctrl: bool) -> io::Result<Self> {
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir)?;
        let data_sock = dir.join("swtpm.sock");
        let ctrl_sock = dir.join("swtpm.sock.ctrl");
        let _ = std::fs::remove_file(&data_sock);
        let _ = std::fs::remove_file(&ctrl_sock);

        let mut cmd = Command::new("swtpm");
        cmd.arg("socket")
            .arg("--tpm2")
            .arg("--tpmstate")
            .arg(format!("dir={}", state_dir.display()))
            .arg("--server")
            .arg(format!("type=unixio,path={}", data_sock.display()))
            .arg("--flags")
            .arg("not-need-init,startup-clear");
        if with_ctrl {
            cmd.arg("--ctrl")
                .arg(format!("type=unixio,path={}", ctrl_sock.display()));
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut err);
                }
                return Err(io::Error::other(format!(
                    "swtpm exited early ({status}): {err}"
                )));
            }
            if data_sock.exists() {
                return Ok(Self { child, data_sock });
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "swtpm socket did not appear",
        ))
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for SwtpmProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn empty_pw_auth() -> [TpmsAuthCommand; 1] {
    [TpmsAuthCommand {
        session_handle: TpmHandle::from(TPM_RS_PW),
        nonce: Tpm2bNonce::default(),
        session_attributes: TpmaSession::default(),
        hmac: Tpm2bAuth::default(),
    }]
}

fn exec<C, R>(
    transport: &mut dyn TpmTransport,
    cmd: &C,
    sessions: &[TpmsAuthCommand],
) -> Result<Result<R, TpmRc>, String>
where
    C: TpmFrame,
    R: TpmUnmarshalBody,
{
    let tag = if sessions.is_empty() {
        TpmSt::NoSessions
    } else {
        TpmSt::Sessions
    };
    let mut buf = [0u8; 4096];
    let mut writer = TpmWriter::new(&mut buf);
    tpm_marshal_command(cmd, tag, sessions, &mut writer)
        .map_err(|e| format!("marshal failed: {e:?}"))?;
    let cmd_len = writer.len();
    let resp_bytes = transport
        .transmit(&buf[..cmd_len])
        .map_err(|e| format!("transport error: {e}"))?;
    let resp = TpmResponse::cast(&resp_bytes).map_err(|e| {
        format!(
            "TpmResponse::cast failed: {e:?} (raw len={}, bytes={:02x?})",
            resp_bytes.len(),
            &resp_bytes[..resp_bytes.len().min(32)]
        )
    })?;
    let rc = resp.rc().map_err(|e| format!("rc parse failed: {e:?}"))?;
    if !matches!(rc, TpmRc::Fmt0(TpmRcBase::Success)) {
        return Ok(Err(rc));
    }
    let body = resp
        .unmarshal::<R>()
        .map_err(|e| format!("unmarshal response failed: {e:?}"))?;
    Ok(Ok(body))
}

fn srk_ecc_p256_template() -> Tpm2bPublic {
    let attrs = TpmaObject::FIXED_TPM
        | TpmaObject::FIXED_PARENT
        | TpmaObject::SENSITIVE_DATA_ORIGIN
        | TpmaObject::USER_WITH_AUTH
        | TpmaObject::NO_DA
        | TpmaObject::RESTRICTED
        | TpmaObject::DECRYPT;
    assert_eq!(attrs.bits(), 0x0003_0472);

    Tpm2bPublic {
        inner: TpmtPublic {
            object_type: TpmAlgId::Ecc,
            name_alg: TpmAlgId::Sha256,
            object_attributes: attrs,
            auth_policy: Tpm2bDigest::default(),
            parameters: TpmuPublicParms::Ecc(TpmsEccParms {
                symmetric: TpmtSymDefObject {
                    algorithm: TpmAlgId::Aes,
                    key_bits: TpmuSymKeyBits::Aes(TpmUint16::from(128u16)),
                    mode: TpmuSymMode::Aes(TpmAlgId::Cfb),
                },
                scheme: TpmtEccScheme::default(),
                curve_id: TpmEccCurve::NistP256,
                kdf: TpmtKdfScheme::default(),
            }),
            unique: TpmuPublicId::Ecc(TpmsEccPoint {
                x: Tpm2bEccParameter::default(),
                y: Tpm2bEccParameter::default(),
            }),
        },
    }
}

fn child_ecdsa_p256_template() -> Tpm2bPublic {
    let attrs = TpmaObject::FIXED_TPM
        | TpmaObject::FIXED_PARENT
        | TpmaObject::SENSITIVE_DATA_ORIGIN
        | TpmaObject::USER_WITH_AUTH
        | TpmaObject::NO_DA
        | TpmaObject::SIGN_ENCRYPT;
    assert_eq!(attrs.bits(), 0x0004_0472);

    Tpm2bPublic {
        inner: TpmtPublic {
            object_type: TpmAlgId::Ecc,
            name_alg: TpmAlgId::Sha256,
            object_attributes: attrs,
            auth_policy: Tpm2bDigest::default(),
            parameters: TpmuPublicParms::Ecc(TpmsEccParms {
                symmetric: TpmtSymDefObject {
                    algorithm: TpmAlgId::Null,
                    key_bits: TpmuSymKeyBits::Null,
                    mode: TpmuSymMode::Null,
                },
                scheme: TpmtEccScheme {
                    scheme: TpmAlgId::Ecdsa,
                    details: TpmuAsymScheme::Hash(TpmsSchemeHash {
                        hash_alg: TpmAlgId::Sha256,
                    }),
                },
                curve_id: TpmEccCurve::NistP256,
                kdf: TpmtKdfScheme::default(),
            }),
            unique: TpmuPublicId::Ecc(TpmsEccPoint {
                x: Tpm2bEccParameter::default(),
                y: Tpm2bEccParameter::default(),
            }),
        },
    }
}

/// Uncompressed P-256 point (65 bytes: 0x04 || X[32] || Y[32]) + RFC 5480 SPKI prefix (26 bytes) = 91 bytes.
fn encode_p256_uncompressed_point(x: &[u8], y: &[u8]) -> [u8; 65] {
    let mut out = [0u8; 65];
    out[0] = 0x04;
    out[1 + (32 - x.len())..33].copy_from_slice(x);
    out[33 + (32 - y.len())..65].copy_from_slice(y);
    out
}

fn encode_p256_spki_der(x: &[u8], y: &[u8]) -> Vec<u8> {
    const PREFIX: [u8; 26] = [
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    let pt = encode_p256_uncompressed_point(x, y);
    let mut der = Vec::with_capacity(91);
    der.extend_from_slice(&PREFIX);
    der.extend_from_slice(&pt);
    der
}

fn encode_der_int(val: &[u8]) -> Vec<u8> {
    let mut s = val;
    while s.len() > 1 && s[0] == 0 {
        s = &s[1..];
    }
    let needs_pad = (s[0] & 0x80) != 0;
    let mut out = Vec::with_capacity(2 + s.len() + usize::from(needs_pad));
    out.push(0x02);
    out.push((s.len() + usize::from(needs_pad)) as u8);
    if needs_pad {
        out.push(0x00);
    }
    out.extend_from_slice(s);
    out
}

fn encode_ecdsa_sig_der(r: &[u8], s: &[u8]) -> Vec<u8> {
    let r_der = encode_der_int(r);
    let s_der = encode_der_int(s);
    let mut out = Vec::with_capacity(2 + r_der.len() + s_der.len());
    out.push(0x30);
    out.push((r_der.len() + s_der.len()) as u8);
    out.extend_from_slice(&r_der);
    out.extend_from_slice(&s_der);
    out
}

fn create_transient_srk(transport: &mut dyn TpmTransport) -> Result<TpmHandle, String> {
    let cmd = TpmCreatePrimaryCommand {
        handles: [TpmHandle::from(TPM_RH_OWNER)],
        in_sensitive: Tpm2bSensitiveCreate {
            inner: TpmsSensitiveCreate {
                user_auth: Tpm2bAuth::default(),
                data: Tpm2bSensitiveData::default(),
            },
        },
        in_public: srk_ecc_p256_template(),
        outside_info: Tpm2bData::default(),
        creation_pcr: TpmlPcrSelection::default(),
    };
    let resp: TpmCreatePrimaryResponse = exec(transport, &cmd, &empty_pw_auth())?
        .map_err(|rc| format!("CreatePrimary failed with {rc:?} (0x{:08x})", rc.value()))?;
    Ok(resp.handles[0])
}

fn sign_and_verify(
    transport: &mut dyn TpmTransport,
    key_handle: TpmHandle,
    out_public: &Tpm2bPublic,
    message: &[u8],
) -> Result<(), String> {
    let hash = digest(&SHA256, message);
    let mut digest_buf = Tpm2bDigest::default();
    digest_buf
        .try_extend_from_slice(hash.as_ref())
        .map_err(|e| format!("digest copy: {e:?}"))?;

    let sign_cmd = TpmSignCommand {
        handles: [key_handle],
        digest: digest_buf,
        in_scheme: TpmtSigScheme {
            scheme: TpmAlgId::Ecdsa,
            details: TpmuSigScheme::Hash(TpmsSchemeHash {
                hash_alg: TpmAlgId::Sha256,
            }),
        },
        validation: TpmtTkHashcheck {
            tag: TpmSt::HashCheck,
            hierarchy: TpmRh::Null,
            digest: Tpm2bDigest::default(),
        },
    };
    let sign_resp: TpmSignResponse = exec(transport, &sign_cmd, &empty_pw_auth())?
        .map_err(|rc| format!("TPM2_Sign failed with {rc:?} (0x{:08x})", rc.value()))?;

    let (r, s) = match &sign_resp.signature.signature {
        TpmuSignature::Ecdsa(sig) => (sig.signature_r.as_ref(), sig.signature_s.as_ref()),
        other => return Err(format!("unexpected signature union: {other:?}")),
    };
    let sig_der = encode_ecdsa_sig_der(r, s);

    let (x, y) = match &out_public.inner.unique {
        TpmuPublicId::Ecc(pt) => (pt.x.as_ref(), pt.y.as_ref()),
        other => return Err(format!("unexpected public unique: {other:?}")),
    };
    let spki = encode_p256_spki_der(x, y);
    assert_eq!(spki.len(), 91);
    let uncompressed = encode_p256_uncompressed_point(x, y);

    let pk = UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &uncompressed);
    pk.verify(message, &sig_der)
        .map_err(|e| format!("ring ECDSA verify failed: {e:?}"))?;
    Ok(())
}

fn flush(transport: &mut dyn TpmTransport, handle: TpmHandle) -> Result<(), String> {
    let cmd = TpmFlushContextCommand {
        handles: [],
        flush_handle: handle,
    };
    let _: TpmFlushContextResponse = exec(transport, &cmd, &[])?
        .map_err(|rc| format!("FlushContext failed: {rc:?} (0x{:08x})", rc.value()))?;
    Ok(())
}

fn probe_framing(base: &Path, framing: Framing, with_ctrl: bool) -> Result<String, String> {
    let dir = base.join(format!("framing-{framing:?}-ctrl-{with_ctrl}"));
    let _ = std::fs::remove_dir_all(&dir);
    let proc = SwtpmProc::start(&dir, with_ctrl).map_err(|e| format!("start swtpm: {e}"))?;
    let mut transport = SwtpmTransport::new(proc.data_sock.clone(), framing);
    let cmd = TpmReadPublicCommand {
        handles: [TpmHandle::from(PERSISTENT_SRK)],
    };
    let res: Result<Result<TpmReadPublicResponse, TpmRc>, String> = exec(&mut transport, &cmd, &[]);
    proc.stop();
    match res {
        Ok(Ok(_)) => Ok("ReadPublic(0x81000001) => Success".into()),
        Ok(Err(rc)) => Ok(format!(
            "ReadPublic(0x81000001) => TpmRc::{rc:?} (0x{:08x})",
            rc.value()
        )),
        Err(e) => Err(e),
    }
}

fn main() {
    let base = std::env::temp_dir().join(format!("probe-982-swtpm-{}", std::process::id()));
    std::fs::create_dir_all(&base).expect("create temp base");

    println!("=== 1. swtpm version ===");
    if let Ok(out) = Command::new("swtpm").arg("--version").output() {
        println!("{}", String::from_utf8_lossy(&out.stdout).trim());
    }

    println!("\n=== 2. swtpm Unix-socket wire framing matrix ===");
    let mut winning_framing = None;
    let mut winning_ctrl = true;
    for with_ctrl in [true, false] {
        for framing in [Framing::Raw, Framing::Mssim] {
            let res = probe_framing(&base, framing, with_ctrl);
            println!("  with_ctrl={with_ctrl:<5} framing={framing:?}: {res:?}");
            if res.is_ok() && winning_framing.is_none() {
                winning_framing = Some(framing);
                winning_ctrl = with_ctrl;
            }
        }
    }

    let framing = winning_framing.expect("neither Raw nor Mssim framing succeeded!");
    println!("\n=> Winning framing: {framing:?} (with_ctrl={winning_ctrl})");

    println!("\n=== 3. Full tpm2-protocol 1.2.5 lifecycle (transient SRK) ===");
    let run_dir = base.join("lifecycle");
    let proc = SwtpmProc::start(&run_dir, winning_ctrl).expect("start swtpm lifecycle");
    let mut transport = SwtpmTransport::new(proc.data_sock.clone(), framing);

    // 3a. ReadPublic(0x81000001) -> expect TPM_RC_HANDLE
    let rp_cmd = TpmReadPublicCommand {
        handles: [TpmHandle::from(PERSISTENT_SRK)],
    };
    let rp_res: Result<TpmReadPublicResponse, TpmRc> =
        exec(&mut transport, &rp_cmd, &[]).expect("ReadPublic transport");
    println!(
        "  3a. ReadPublic(0x81000001) on fresh swtpm: {:?}",
        rp_res.as_ref().map_err(|rc| (rc, format!("0x{:08x}", rc.value())))
    );
    assert!(rp_res.is_err(), "fresh swtpm should not have 0x81000001");

    // 3b. CreatePrimary transient SRK
    let srk = create_transient_srk(&mut transport).expect("CreatePrimary transient SRK");
    println!("  3b. CreatePrimary(TPM_RH_OWNER) => handle 0x{:08x}", srk.value());

    // 3c. Create child ECDSA P-256 signing key
    let create_cmd = TpmCreateCommand {
        handles: [srk],
        in_sensitive: Tpm2bSensitiveCreate {
            inner: TpmsSensitiveCreate {
                user_auth: Tpm2bAuth::default(),
                data: Tpm2bSensitiveData::default(),
            },
        },
        in_public: child_ecdsa_p256_template(),
        outside_info: Tpm2bData::default(),
        creation_pcr: TpmlPcrSelection::default(),
    };
    let created: TpmCreateResponse = exec(&mut transport, &create_cmd, &empty_pw_auth())
        .expect("Create transport")
        .expect("Create rc");
    println!(
        "  3c. TPM2_Create => out_private={} B, out_public len={}",
        created.out_private.len(),
        created.out_public.inner.unique.len()
    );
    let saved_private: Tpm2bPrivate = created.out_private.clone();
    let saved_public: Tpm2bPublic = created.out_public.clone();

    // 3d. Load child key, flush SRK, Sign, verify with ring
    let load_cmd = TpmLoadCommand {
        handles: [srk],
        in_private: saved_private.clone(),
        in_public: saved_public.clone(),
    };
    let loaded: TpmLoadResponse = exec(&mut transport, &load_cmd, &empty_pw_auth())
        .expect("Load transport")
        .expect("Load rc");
    let child_handle = loaded.handles[0];
    println!("  3d. TPM2_Load => child handle 0x{:08x}", child_handle.value());

    flush(&mut transport, srk).expect("FlushContext(srk)");
    println!("  3e. FlushContext(srk) => OK");

    sign_and_verify(&mut transport, child_handle, &saved_public, b"shaman-probe-982-msg-1")
        .expect("Sign + ring verify #1");
    println!("  3f. TPM2_Sign + ring ECDSA_P256_SHA256_ASN1 verify => OK");

    flush(&mut transport, child_handle).expect("FlushContext(child)");
    proc.stop();

    println!("\n=== 4. Restart swtpm with SAME state dir (deterministic SRK reload) ===");
    let proc2 = SwtpmProc::start(&run_dir, winning_ctrl).expect("restart swtpm same state");
    let mut transport2 = SwtpmTransport::new(proc2.data_sock.clone(), framing);
    let srk2 = create_transient_srk(&mut transport2).expect("CreatePrimary after restart");
    let loaded2: TpmLoadResponse = exec(
        &mut transport2,
        &TpmLoadCommand {
            handles: [srk2],
            in_private: saved_private.clone(),
            in_public: saved_public.clone(),
        },
        &empty_pw_auth(),
    )
    .expect("Load2 transport")
    .expect("Load2 rc");
    flush(&mut transport2, srk2).expect("FlushContext(srk2)");
    sign_and_verify(
        &mut transport2,
        loaded2.handles[0],
        &saved_public,
        b"shaman-probe-982-msg-2",
    )
    .expect("Sign + ring verify after restart");
    println!("  4a. Reload + Sign + ring verify after swtpm restart => OK");

    println!("\n=== 5. Persist SRK at 0x81000001 via EvictControl, probe ReadPublic, Create/Load/Sign ===");
    let srk_for_persist = create_transient_srk(&mut transport2).expect("CreatePrimary for persist");
    let evict_cmd = TpmEvictControlCommand {
        handles: [TpmHandle::from(TPM_RH_OWNER), srk_for_persist],
        persistent_handle: TpmHandle::from(PERSISTENT_SRK),
    };
    let _: TpmEvictControlResponse = exec(&mut transport2, &evict_cmd, &empty_pw_auth())
        .expect("EvictControl transport")
        .expect("EvictControl rc");
    flush(&mut transport2, srk_for_persist).expect("FlushContext(srk_for_persist)");

    let rp2: TpmReadPublicResponse = exec(&mut transport2, &rp_cmd, &[])
        .expect("ReadPublic2 transport")
        .expect("ReadPublic2 rc");
    println!(
        "  5a. ReadPublic(0x81000001) => OK (attrs=0x{:08x})",
        rp2.out_public.inner.object_attributes.bits()
    );
    let created_p: TpmCreateResponse = exec(
        &mut transport2,
        &TpmCreateCommand {
            handles: [TpmHandle::from(PERSISTENT_SRK)],
            in_sensitive: Tpm2bSensitiveCreate {
                inner: TpmsSensitiveCreate {
                    user_auth: Tpm2bAuth::default(),
                    data: Tpm2bSensitiveData::default(),
                },
            },
            in_public: child_ecdsa_p256_template(),
            outside_info: Tpm2bData::default(),
            creation_pcr: TpmlPcrSelection::default(),
        },
        &empty_pw_auth(),
    )
    .expect("Create under persistent SRK transport")
    .expect("Create under persistent SRK rc");
    let loaded_p: TpmLoadResponse = exec(
        &mut transport2,
        &TpmLoadCommand {
            handles: [TpmHandle::from(PERSISTENT_SRK)],
            in_private: created_p.out_private,
            in_public: created_p.out_public.clone(),
        },
        &empty_pw_auth(),
    )
    .expect("Load under persistent SRK transport")
    .expect("Load under persistent SRK rc");
    sign_and_verify(
        &mut transport2,
        loaded_p.handles[0],
        &created_p.out_public,
        b"shaman-probe-982-persistent-srk",
    )
    .expect("Sign under persistent SRK");
    println!("  5b. Create + Load + Sign under persistent 0x81000001 => OK");
    proc2.stop();

    println!("\n=== 6. Wiped state dir (simulated TPM clear) => TPM_RC_INTEGRITY ===");
    let wiped_dir = base.join("wiped");
    let proc3 = SwtpmProc::start(&wiped_dir, winning_ctrl).expect("start wiped swtpm");
    let mut transport3 = SwtpmTransport::new(proc3.data_sock.clone(), framing);
    let srk3 = create_transient_srk(&mut transport3).expect("CreatePrimary on wiped TPM");
    let load3: Result<TpmLoadResponse, TpmRc> = exec(
        &mut transport3,
        &TpmLoadCommand {
            handles: [srk3],
            in_private: saved_private,
            in_public: saved_public,
        },
        &empty_pw_auth(),
    )
    .expect("Load3 transport");
    match load3 {
        Ok(_) => panic!("ERROR: old blob unexpectedly loaded on cleared TPM!"),
        Err(rc) => {
            println!(
                "  6a. TPM2_Load on cleared TPM => {:?} (raw=0x{:08x}, base={:?})",
                rc,
                rc.value(),
                rc.base()
            );
            assert_eq!(rc.base(), TpmRcBase::Integrity, "expected TPM_RC_INTEGRITY");
        }
    }
    proc3.stop();
    let _ = std::fs::remove_dir_all(&base);
    println!("\nALL LINUX SWTPM CHECKS PASSED");
}
