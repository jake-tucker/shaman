"""Throwaway only. Build the locked baseline, then isolated instrumented copies."""
import json
from pathlib import Path
import shutil
import subprocess
import os
import sys

os.chdir(Path(__file__).resolve().parent)
os.environ["CARGO_TARGET_DIR"] = str(Path("target").absolute())
run = subprocess.check_call
run(["cargo", "run", "--locked", "--quiet", "--", "baseline"])
if "newer" in sys.argv:
    temp=Path(".lab/newer")
    temp.mkdir(parents=True,exist_ok=True)
    manifest=Path("Cargo.toml").read_text().replace('path = "..','path = "../../..')
    manifest=manifest.replace('0.11.11','0.11.12').replace('0.11.16','0.11.19')
    (temp/"Cargo.toml").write_text(manifest+'\n[[bin]]\nname="prototype-quic"\npath="../../src/main.rs"\n')
    shutil.copyfile("Cargo.lock",temp/"Cargo.lock")
    run(["cargo","run","--manifest-path",str(temp/"Cargo.toml"),"--","baseline"])
    sys.exit(0)
if "baseline" in sys.argv:
    sys.exit(0)

host = next(x.split()[1] for x in subprocess.check_output(["rustc", "-vV"],text=True).splitlines() if x.startswith("host:"))
packages = json.loads(subprocess.check_output(["cargo","metadata","--locked","--format-version","1","--filter-platform",host]))["packages"]
lab = Path(".lab")
lab.mkdir(exist_ok=True)
manifest = Path("Cargo.toml").read_text().replace('path = "..','path = "../..')
manifest += '\n[[bin]]\nname="prototype-quic"\npath="../src/main.rs"\n\n[patch.crates-io]\n'
def edit(file, src, dst):
    text = file.read_text()
    assert text.count(src)==1, (file,src)
    file.write_text(text.replace(src,dst))

for name in ("rustls","quinn-proto","noq-proto"):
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
    edit(tls,'let keys = match self.inner.write_hs(buf)? {','''let n=buf.len();
        let change=self.inner.write_hs(buf);
        if buf.len()>n {
            std::println!("tls {:?} {}", self.side(),buf.len()-n);
            if self.side()==Side::Server && buf[n]==8 && std::env::args().any(|x|x=="finished") {
                // Corrupt server Finished in the TLS plaintext before QUIC packet protection.
                *buf.last_mut().unwrap()^=1;
                std::println!("corrupted Finished");
            }
        }
        let keys = match change? {''')
    edit(tls,'                    to_vec(params),','''                    {
                        let mut bytes=to_vec(params);
                        if std::env::args().any(|x|x=="extra") {
                            // Reserved QUIC transport parameter 31*N+27, N=1000.
                            bytes.extend_from_slice(&(31027u32 | 0x80000000).to_be_bytes());
                            bytes.extend_from_slice(&(1100u16 | 0x4000).to_be_bytes());
                            bytes.resize(bytes.len()+1100,0);
                        }
                        bytes
                    },''')
    packet = dest/"src/connection/packet_builder.rs"
    pad = 'self.min_size - buffer.len()' if name=='quinn-proto' else 'padding'
    edit(packet,'trace!("PADDING * {}", '+pad+');','std::println!("pad {:?} {}", conn.side(), '+pad+');')
    mod = dest/"src/connection/mod.rs"
    line = next(x for x in mod.read_text().splitlines() if '"blocked by anti-amplification"' in x)
    edit(mod,line,line+'\n            std::println!("amplification-blocked");')

(lab/"Cargo.toml").write_text(manifest)
shutil.copyfile("Cargo.lock",lab/"Cargo.lock")
run(["cargo","build","--offline","--manifest-path",".lab/Cargo.toml"])
exe = Path("target/debug/prototype-quic"+(".exe" if os.name=="nt" else ""))
for case in sys.argv[1:] or ["matrix","extra","retry","loss","negative","finished","blocked","race","separate"]:
    if case != "buildonly": run([exe,case])
