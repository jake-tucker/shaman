# Pin and prove the whole identity

A non-exportable key protects against copying the key from its store. It cannot protect us if an attacker can derive it from the public key. We will stop relying on P-256 alone for any trust between machines. One identity serves both pairing and Relay login. Every verifier accepts hardware ML-DSA-87 or ML-DSA-65, a hybrid of software ML-DSA-65 and hardware P-256, and software ML-DSA-87. The hybrid uses [RFC 10073](https://www.rfc-editor.org/rfc/rfc10073.html) so we can use published vectors and existing hardware. We give up the margin of 87 in this case because its standard ECDSA combination requires P-384.

Amending ADRs 0017, 0064, 0066 and 0090, pin the full domain-separated BLAKE3-256 fingerprint of the format byte, declared strategy byte and canonical DER SubjectPublicKeyInfo together. Use it for references, including discovery, revocation, pair-back binding, attribution and Relay routing. This keeps large public keys out of QR codes and account listings. A verifier still needs the whole identity. Verify a single proof over the declaration and key material, requiring both hybrid signatures even on first contact. Store the algorithm and declaration with each pairing. A remote strategy is a claim by its holder. We have no attestation.

Each side sends one [unsigned leaf](https://www.rfc-editor.org/rfc/rfc9925.html) containing the declaration and proves possession in TLS 1.3 CertificateVerify. This saves a redundant large signature on each side. Keep ADR-0108's fresh handshake on every connection. Before sending its leaf the client checks the serving pin, proof and Finished. Only the enrolment client's leaf carries the token. Prepare and Commit each recheck it and the proven identity on a fresh connection. Only Commit can spend it, atomically. Preserve revocation and stale-token responses after proof.

A Relay compares the opening hint with the fingerprint of the complete Hello identity before challenging. Bind its proof to a new domain, protocol, Relay address, fresh connection nonce and that identity. Only then may the Relay recognise a login or admit a request. Discovery confers no trust.

Require X25519MLKEM768 alone for pairing on every transport and for HTTPS to Relays, including at a terminating proxy. A classical retry would let interference undo this decision. Ordinary web certificate validation and local HTTP exceptions stand. Future QUIC shares the proofs and admission budgets even if larger flights cost another round trip.

See the [implementation spec](https://github.com/jake-tucker/shaman/issues/1130).
