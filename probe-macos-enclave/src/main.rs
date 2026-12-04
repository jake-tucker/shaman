#[cfg(target_os = "macos")]
fn main() {
    use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

    let avail = shaman_macos_enclave::is_available();
    println!("SecureEnclave.isAvailable = {avail}");

    if !avail {
        println!("Skipping keygen/sign (no Secure Enclave on this runner)");
        return;
    }

    let (key, blob) = shaman_macos_enclave::EnclaveKey::generate().expect("generate SE key");
    let spki = key.public_key_spki_der();
    println!("generated SE key: blob_len={}, spki_len={}", blob.len(), spki.len());
    assert_eq!(spki.len(), 91);

    let reloaded = shaman_macos_enclave::EnclaveKey::load(&blob).expect("reload SE key");
    assert_eq!(reloaded.public_key_spki_der(), spki);

    let msg = b"shaman-probe-982-macos";
    let sig = reloaded.sign(msg).expect("sign with reloaded SE key");
    println!("signed {} B message => DER sig {} B", msg.len(), sig.len());

    // Last 65 bytes of 91-byte RFC 5480 P-256 SPKI are the uncompressed point 0x04 || X || Y.
    let pk = UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &spki[26..]);
    pk.verify(msg, &sig).expect("ring verify SE signature");
    println!("ring ECDSA_P256_SHA256_ASN1 verify => OK");
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("not macOS");
}
