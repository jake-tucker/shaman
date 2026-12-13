# Keep and replace an identity as one unit

Amending ADRs 0081, 0096 and 0097, prefer hardware ML-DSA-87, then hardware 65, then hybrid, then software 87. This preserves hardware participation on machines that cannot sign ML-DSA in hardware. Use the Secure Enclave on Apple devices. The phone stops if neither hardware scheme works. Keep TPM signing to P-256 within a hybrid pending physical validation of native ML-DSA. A software key sealed at rest still signs in software.

Probe on first use. Only confirmed lack of support permits moving down automatically. Give the strongest hardware ML-DSA option alone where available. Otherwise offer hybrid as an ordinary choice when possible. Software alone requires warned, machine-local consent per storage tier on release builds. Explicit CLI selection can request a weaker strategy. Storage preference alone never consents. Debug and Cargo-run builds keep the private file default.

One strict marker covers all components. Verify a fresh local challenge on creation and load since there is no longer a self-signature. Check each Apple blob's envelope, tags and checksum before choosing the native initializer because the wrong initializer can terminate the process. A permanent signing failure invalidates the whole loaded identity. Preserve relationships until explicit recovery. Locks, uncertain failures and lost OS support warrant retry. Never repair a hybrid by minting one half.

After ADR-0117, replacement is always voluntary. Remember dismissal per fingerprint and best available upgrade. No identity vouches for its successor because anyone who compromised it could install their own. Verify a replacement first, clear local trust before installing its marker and keep addresses and preferences. Reset abandons the identity until first use. Only live rotation tries withdrawal and login removal under the old identity, in parallel for at most two seconds. Old authority can survive elsewhere indefinitely. For suspected compromise, remove the old records wherever they remain.

## Signing under load

Serving has to sign before it can authenticate an arrival. Bound simultaneous handshakes across ways and bound Relay verification separately. Keep one dedicated worker per loaded hardware identity and schedule a hybrid as one job. Bound CPU parallelism for software. Reserve four of sixteen waiting places for local work, reclaimable from the newest waiting inbound jobs. Give two local jobs per inbound job when both wait, FIFO within each class. A Relay-requested join is inbound even where we dial out.

Count queueing, retries and a single reopen against one five-second deadline or the enclosing deadline if earlier. Cancel queued work and discard late results. A stalled call cannot justify another worker or a weaker proof. Shed arrivals, preserve existing traffic and trust, and back off automatic retries with jitter. Measure before tuning.

See the [implementation spec](https://github.com/jake-tucker/shaman/issues/1130).
