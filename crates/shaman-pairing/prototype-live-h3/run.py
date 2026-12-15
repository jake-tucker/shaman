"""Throwaway only. Build isolated instrumented copies from the locked dependencies."""
import json
from pathlib import Path
import shutil
import subprocess
import os
import sys

os.chdir(Path(__file__).resolve().parent)
os.environ["CARGO_TARGET_DIR"] = str(Path("target").absolute())
run = subprocess.check_call
host = next(x.split()[1] for x in subprocess.check_output(["rustc", "-vV"],text=True).splitlines() if x.startswith("host:"))
packages = json.loads(subprocess.check_output(["cargo","metadata","--locked","--format-version","1","--filter-platform",host]))["packages"]
lab = Path(".lab")
lab.mkdir(exist_ok=True)
manifest = Path("Cargo.toml").read_text().replace('path = "..','path = "../..')
manifest += '\n[[bin]]\nname="prototype-live-h3"\npath="../src/main.rs"\n\n[patch.crates-io]\n'
def edit(file, src, dst):
    text = file.read_text()
    assert text.count(src)==1, (file,src)
    file.write_text(text.replace(src,dst))

for name in ("rustls","h3-quinn","noq-proto"):
    pkg, = [p for p in packages if p["name"]==name]
    dest = lab/name
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(Path(pkg["manifest_path"]).parent,dest)
    manifest += f'{name} = {{path="{name}"}}\n'
    if name=="rustls":
        # Only change the missing Initial fallback. No changes to TLS selection.
        edit(dest/"src/crypto/mod.rs",'''Err(Error::General(
            "a QUIC-compatible TLS13_AES_128_GCM_SHA256 is required for initial packets".into(),
        ))''','''Ok(ring::cipher_suite::TLS13_AES_128_GCM_SHA256.tls13().unwrap().quic_suite().unwrap())''')
        continue
    if name=="h3-quinn":
        edit(dest/"Cargo.toml",'version = "0.11.7"\nfeatures = ["futures-io"]','package = "noq"\nversion = "=1.7.0"\nfeatures = ["runtime-tokio","rustls-ring"]')
        lib=dest/"src/lib.rs"
        edit(lib,"Option<quinn::Chunk>", "Option<Bytes>")
        edit(lib,"read_chunk(usize::MAX, true)", "read_chunk(usize::MAX)")
        edit(lib,".map(|c| c.bytes)", "")
        edit(lib,'ReadError::IllegalOrderedRead => panic!("h3-quinn only performs ordered reads"),', "")
        # The stock future owns the stream while a read is pending. Compare a
        # borrowed cancel-safe poll so STOP_SENDING can reach it before drop.
        edit(lib,'if let Some(mut stream) = self.stream.take() {',"""if !std::env::args().any(|arg|arg=="baseline") {
            let read=self.stream.as_mut().unwrap().read_chunk(usize::MAX);
            return std::pin::pin!(read).poll(cx).map_err(convert_read_error_to_stream_error);
        }
        if let Some(mut stream) = self.stream.take() {""")
        continue
    tls = dest/"src/crypto/rustls.rs"
    # Assert facts at the point where the app retrieves the peer's chain.
    edit(tls,'self.inner.peer_certificates().map', '''assert!(!self.inner.is_handshaking());
        assert!(self.inner.zero_rtt_keys().is_none());
        if let Connection::Client(client)=&self.inner { assert_eq!(client.tls13_tickets_received(),0); }
        assert_eq!(self.inner.protocol_version(), Some(rustls::ProtocolVersion::TLSv1_3));
        assert_eq!(self.inner.handshake_kind(), Some(rustls::HandshakeKind::Full));
        assert_eq!(self.inner.negotiated_key_exchange_group().unwrap().name(),rustls::NamedGroup::X25519MLKEM768);
        assert_eq!(self.inner.alpn_protocol(),Some(&b"h3"[..]));
        let suite=self.inner.negotiated_cipher_suite().unwrap().suite();
        assert!(matches!(suite, CipherSuite::TLS13_AES_256_GCM_SHA384 | CipherSuite::TLS13_CHACHA20_POLY1305_SHA256));
        std::println!("facts {:?} TLS13 Full X25519MLKEM768 h3 {suite:?}", self.side());
        self.inner.peer_certificates().map''')
    edit(tls,'                    to_vec(params),','''                    {
                        let mut bytes=to_vec(params);
                        if !std::env::args().any(|arg|arg=="two" || arg=="strict") {
                            // Reserved QUIC transport parameter 31*N+27, N=1000.
                            bytes.extend_from_slice(&(31027u32 | 0x80000000).to_be_bytes());
                            bytes.extend_from_slice(&(1100u16 | 0x4000).to_be_bytes());
                            bytes.resize(bytes.len()+1100,0);
                        }
                        bytes
                    },''')
    paths=dest/"src/connection/paths.rs"
    edit(paths,"self.total_sent = self.total_sent.saturating_add(inc);", """self.total_sent = self.total_sent.saturating_add(inc);
        if !self.validated && server {
            std::println!("before-validation received={} sent={} credit={} excess={}",self.total_recvd,self.total_sent,3*self.total_recvd,self.total_sent.saturating_sub(3*self.total_recvd));
        }""")
    edit(paths, "fn inc_total_sent(&mut self, inc: u64)", "fn inc_total_sent(&mut self, inc: u64, server: bool)")
    mod = dest/"src/connection/mod.rs"
    edit(mod, "self.path_data_mut(path_id)\n            .inc_total_sent(transmit.len() as u64);", "let server=self.side().is_server(); self.path_data_mut(path_id).inc_total_sent(transmit.len() as u64,server);")
    edit(mod, "anti_amplification_blocked(transmit.len() as u64 + 1)", """anti_amplification_blocked(transmit.len() as u64 +
                    if std::env::args().any(|arg|arg=="strict") {transmit.segment_size() as u64} else {1})""")
    line = next(x for x in mod.read_text().splitlines() if '"blocked by anti-amplification"' in x)
    edit(mod,line,line+'\n            std::println!("amplification-blocked");')

(lab/"Cargo.toml").write_text(manifest)
shutil.copyfile("Cargo.lock",lab/"Cargo.lock")
run(["cargo","build","--offline","--manifest-path",".lab/Cargo.toml"])
exe = Path("target/debug/prototype-live-h3"+(".exe" if os.name=="nt" else ""))
if "buildonly" not in sys.argv:
    for case in sys.argv[1:] or ["baseline","live","cold","loss","retry","recover","expire","pressure","spare","stall","two","strict","proxy","boundary","revoke"]:
        run([exe,case])
