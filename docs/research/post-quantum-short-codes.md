# Post-quantum replacements for the short code's SPAKE2

Research for [#1108](https://github.com/jake-tucker/shaman/issues/1108), under the map [#1105](https://github.com/jake-tucker/shaman/issues/1105). Sources were read on 10 December 2026. The work is on paper and from the literature; nothing was tried against a running exchange.

## In short

- **Today's exchange rests wholly on discrete logarithms, and on fewer than the ticket supposed.** A party standing in for the Serving Server needs the logarithm of SPAKE2's fixed `N`, **once, for every Shaman exchange there will ever be**, and none for each exchange. With it, one attempt by a reader gives that party something to search the 2⁴⁰ codes against, and the code it finds is still live at the real Serving Server. That breaks both of ADR-0065's rules.
- **A passive Relay needs one of the two fixed logarithms, and one more for each exchange.** A party standing in for the *redeemer* gains nothing, however many logarithms it can solve: the redeemer proves first, and that order holds up.
- **One published design fits the ceremony as it is: CPaceOQUAKE**, a hybrid of CPace and an ML-KEM PAKE, in `draft-vos-cfrg-pqpake-04`. A reader does just what they do now, and the exchange keeps four messages, carrying about 2.5 to 3.5 KB more. It is an individual draft that no group has adopted, and we found **no Rust implementation**: choosing it means writing and owning unaudited cryptography from a draft.
- **Wrapping today's PAKE in ML-KEM does not help.** It stops a recording being read later. Our adversary is in the path, and defeats the wrapper by being a party to the exchange.
- **Two designs need no PAKE.** Comparing a string on both machines, as ZRTP and Matrix do, keeps both rules with far simpler cryptography, but needs a press on the Serving machine, which ADR-0065 rejected. A longer code, of 16 to 26 characters, needs only ML-KEM and a MAC, and asks for two to three times the typing.

## What is known of the threat

Three kinds of statement are easily run together, so this report keeps them apart.

**Proven or published.** SPAKE2's proof reduces to the gap Diffie-Hellman assumption ([RFC 9382 §7](https://www.rfc-editor.org/rfc/rfc9382.html#section-7)), and offers nothing once that fails. The best *published* attacks on a curve of this size are generic. In a group of order ℓ, a table of ℓ^(1/3) entries, made once with about ℓ^(2/3) work, brings each later logarithm down to about ℓ^(1/3) ([Bernstein and Lange](https://eprint.iacr.org/2012/458)). For Curve25519 that is about 2¹⁶⁸ and then 2⁸⁴. On published knowledge, then, nothing below can be done.

**Claimed, unpublished.** US agencies cite "recent discoveries that impact the security of some cryptographic systems currently in use", and say recent advances "do not present an immediate and widespread threat". Mozilla says the nature of the discoveries "has not been disclosed" to it, that it understands there has been "a substantial advance in classical cryptanalysis of at least one widely deployed public-key cryptosystem", and that it *assumes* one "could now be within reach of well-resourced state actors" ([Mozilla](https://blog.mozilla.org/en/mozilla/post-quantum-transition/)).

**Inferred by an expert.** That the system is 256-bit elliptic curves, Curve25519 along with P-256, is [Filippo Valsorda's reading](https://words.filippo.io/nsa-advisory/) of which algorithms the advisory leaves out: "likely broken or significantly weaker than we thought". He takes the attack to be classical, and says P-384 "might be fine as an interim solution". Chrome's [distrust of P-256 CA keys](https://blog.google/security/keeping-https-connections-safe-in-chrome/) from March 2027 fits that reading.

So the cost of a logarithm is **unknown**. Two unknowns decide most of what follows: what one logarithm costs, and whether a second on the same curve is much cheaper than the first. Costs are therefore counted here in logarithms, and not in money or hours.

One thing helps. If the attack is classical, as both sources read it, proofs in the ordinary random oracle model apply to the replacements as they stand. Their open questions about quantum adversaries matter for later, not for this.

## 1. What fails today

### The arithmetic

With `P` the base point and `w` the scalar made from the code, the exchange in `src/serving/short_invite.rs` comes to:

```text
pA = xP + wM        K = x(pB - wN) = y(pA - wM)
pB = yP + wN        keys = KDF(H(code), identities, pA, pB, K)
```

All that is ever sent that depends on `K` is the redeemer's MAC and, after it, the Serving side's MAC and the sealed Invite. A guess `w'` is tested by working out `K(w')` and checking one of those. `pA` and `pB` alone are uniformly random whatever `w` is, even to a party that can solve every logarithm. Write `m` and `n` for the logarithms of `M` and `N`, and `a` and `b` for those of `pA` and `pB`. Then:

```text
K(w') = (a - w'm)(pB - w'N) = (b - w'n)(pA - w'M)
```

Each form needs one fixed logarithm and one from the exchange. What matters is who gets the second for free.

### What each party gains

| Party | Logarithms needed | What it can then test against | What it gains |
| --- | --- | --- | --- |
| **Standing in for the Serving Server** (the Relay, or a machine chosen by mistake) | `n`, once ever. It makes `pB`, so it knows `b` | The redeemer's MAC | All 2⁴⁰ codes searched offline from one attempt, and so a code still live at the real Serving Server |
| **Passive Relay** | `m` and `a`, or `n` and `b`: one fixed, and one for each exchange | The redeemer's MAC, or the sealed Invite | The code, already spent, and the Invite, read from the recording |
| **Standing in for the redeemer** | Any number | Nothing: it must prove first, and a wrong proof is answered by `failed` | One guess, as today |
| **Anyone outside the Relay** | It must first break the TLS to the Relay | - | Nothing from this exchange alone |

**The stand-in for the Serving Server is the serious case.** It answers a reader's attempt with a `pB` it made, takes the MAC, and lets the exchange fail. ADR-0065 already notes that a guess on this side spends nothing at the Serving Server, so the code stays live there. What held that party back was having one guess for each attempt, and `n` removes exactly that. Having found the code, it can open an exchange with the real Serving Server as a redeemer, be sent the Invite, and redeem it for what a Peer holds. It has until the code dies: at most ten minutes from when the Invite was issued, and in practice until the reader, told the code is dead, presses for a new one. Searching only some of the codes in that time succeeds in proportion.

**One fixed logarithm serves every use.** `N` is a constant in the crate, the same between every pair of Servers. The work is done once, in advance, with no deadline, and the ten-minute life of a code does nothing against it. The PQ PAKE draft says the same of SPAKE2 and SPAKE2+: an attacker "only needs to compute a single discrete logarithm in advance to recover the code from one protocol run, well within its lifetime" ([§2.2](https://www.ietf.org/archive/id/draft-vos-cfrg-pqpake-04.txt)), and one logarithm is reusable against any server on that group (§11.3). RFC 9382 §5 foresees the concern that a single solved instance breaks SPAKE2's authentication, and offers `M` and `N` hashed from the two identities instead. `spake2` 0.4.0 fixes both as constants, so Shaman does not have that variant.

**A passive Relay is worse placed, and always has the better choice of being active.** It needs a fresh logarithm for each exchange, and gains a Pairing only if it finishes before the Invite is redeemed or expires. The reader's preview leaves a window, and a Relay can stall the honest redeemer, so this is not nothing. Afterwards, a recording gives up only a dead code and a spent Invite: the token is worthless by then, though the hostname, key and ways are disclosed.

**Neither kind of logarithm is enough for a passive Relay alone.** Suppose it knows `m` and `n` but nothing from the exchange. `K(w')` is the Diffie-Hellman value of `pA - w'M` and `pB - w'N`, and every term of that but one can be worked out from `m` and `n`, so having `K(w')` for any `w'` gives the Diffie-Hellman value of `pA` and `pB`. Testing even one guess therefore means solving a fresh instance. In the other direction, a logarithm from the exchange without a fixed one leaves unknown terms in `M` and `N`. So the ticket's "one logarithm per exchange" needs one more, once.

### What the search costs, once a logarithm is had

ADR-0065 puts 2⁴⁰ *hashes* at about eighteen minutes on one graphics card. A guess here costs more: about two scalar multiplications of points fixed for the whole search, then a dozen or more SHA-256 compressions. We did not measure it. **As an estimate only**, that is ten to a hundred times a hash, so hours on one card, or ten minutes on some tens to a few hundred. Only money stands in the way, not mathematics, so it is no safety margin.

Stretching the code through a memory-hard function, which RFC 9382 §3.2 says one SHOULD do, would raise this by a large factor. Shaman does not, since the design allows no offline search. See option F.

### The constants

The crate's `M` and `N` are not RFC 9382's, though both pairs are sound in origin. We derived all four again, and they match:

- `spake2` 0.4.0: `M` = `15cfd18e…81a02312` and `N` = `f04f2e7e…00e583c3` come from python-spake2's `arbitrary_element`, by HKDF from the seeds `"M"` and `"N"`.
- RFC 9382: `M` = `d048032c…a5cecdaf` and `N` = `d3bfb518…f886c4ab` come from the hash chain in its Appendix A.

So there is no reason to think anyone knew their logarithms when they were made. A logarithm found for one pair does not serve the other, but moving to the RFC's points would gain nothing, since they are as fixed.

### Against ADR-0065's reasoning

The ADR says testing any other guess "takes solving Diffie-Hellman". That is right, but reads as a cost for each exchange or each guess. It is one logarithm, once, for everyone. Some of the design survives even that, and is worth keeping in any replacement:

- the redeemer proves first, so a stand-in for it learns nothing;
- a code is spent as an exchange takes it, at the Serving side;
- both keys and the Relay's address are bound into the transcript;
- the version byte lets a new exchange replace this one, and an old one be refused with nothing spent.

## 2. Post-quantum and hybrid PAKEs

### State of standardization

There is **no standard**. NIST has standardized KEMs and signatures and no PAKE. The one active specification is [`draft-vos-cfrg-pqpake`](https://datatracker.ietf.org/doc/draft-vos-cfrg-pqpake/), whose authors are at Apple, Cloudflare and UC Irvine. Revision [-04](https://www.ietf.org/archive/id/draft-vos-cfrg-pqpake-04.txt) is of 17 November 2026. At IETF 127 a poll on adopting it had "many yeses, very few nos", and nine in the room had read it. The question went to the mailing list, along with whether an IETF working group should take it instead ([minutes](https://datatracker.ietf.org/doc/minutes-127-cfrg/)). We found no adoption since.

### CPaceOQUAKE (hybrid)

CPace runs first, and its key goes as a secret input into OQUAKE, which encrypts an ML-KEM public key under the code and that key. Only the final key is ever confirmed or used. The draft claims the whole holds while *either* CPace's or ML-KEM's assumption does (§11.1). It names one-time device codes as a use, with Magic Wormhole as an example (§2.2).

**How it fits our exchange.** This mapping is ours, from the draft's §7 and Appendix D. The redeemer is the draft's client and the Serving Server its server:

```text
R → S  preamble, version, K_R, msg1 (CPace)
S → R  refused at once, or msg2 (CPace, encrypted ML-KEM key)
R → S  msg3 (ciphertext, confirmation), MAC under the final key of our transcript
S → R  failed, or MAC, sealed Invite
```

That is four messages, as today, and the redeemer still proves first. `msg3` carries a confirmation tag, but the draft deliberately reports no error when it does not match: the key just comes out random (§6.3). So our own two MACs stay, under the final key alone.

| Configuration | msg1 | msg2 | msg3 |
| --- | --- | --- | --- |
| X25519, ML-KEM-768 | 34 | 1,303 | 1,120 |
| X25519, ML-KEM-1024 (the draft's preference) | 34 | 1,694 | 1,600 |
| P-384, ML-KEM-1024 | 99 | 1,759 | 1,600 |
| *Today's SPAKE2* | *33* | *33* | *-* |

Sizes are in bytes, from the draft's Table 3. The exchange's last message may already be 32 KB, so none of these is large for it.

**Against the two rules, if logarithms fall:**

- *Offline guess: kept.* A stand-in for the Serving Server can put only one guess into `msg2`. The redeemer answers under its own code, and testing another guess against that answer means breaking ML-KEM. This is the draft's §11.1 claim applied to our roles.
- *One guess: kept*, by the same rule that spends a code as it is taken.
- *One thing weakens.* SPAKE2's `pB` hides the code perfectly, while `msg2` hides it only as long as CPace or ML-KEM stands. A wrong redeemer is thus sent something that depends on the code. It matters little, since that code is spent by then, but ADR-0065's "not one byte derived from the key" would need rewording.

**How well reviewed.** The parts have proofs in the universal composability framework, in the classical random oracle model: the combiner ([Hesse and Rosenberg](https://eprint.iacr.org/2024/1621), and a close variant by [Lyu and Liu](https://eprint.iacr.org/2024/1630)); the KEM-to-PAKE compiler ([NoIC](https://eprint.iacr.org/2025/231), then [Tempo](https://eprint.iacr.org/2025/1399)); and the whole ([Vos et al.](https://eprint.iacr.org/2025/1343)), for a relaxed notion in which an observer learns whether the two codes matched, which our `failed` shows anyway. Against that:

- The draft says of itself that the hybrid "has not yet received significant peer review", though at least three groups have analysed its core composition.
- A timing leak in the design itself was found in 2025, *after* the compiler had been analysed. Tempo is the fix (§§11.6, 11.7.2).
- Against an adversary with quantum access to the hash, the usual composable notion is **proven not to hold** for this family. The draft says no attack on codes or keys follows, and a stand-alone game-based proof exists for a close relative ([Bartusek and Januzelli](https://arxiv.org/abs/2609.39844)).
- At IETF 127 an author said the papers were still being revised so that their proofs match the specification exactly.

**Implementations.** We found none in Rust, on crates.io or by GitHub's code search. Elsewhere, none claims an audit:

- The authors' [proof of concept](https://github.com/chris-wood/draft-pqpake) in Python.
- [`schollz/pqpake`](https://github.com/schollz/pqpake) in Go and TypeScript, created on 7 December 2026. [croc](https://github.com/schollz/croc/blob/main/src/pakekey/PQ.md) released it the same day, in 11.7.0, for short codes through a relay, which is our problem exactly. It chose P-384 with ML-KEM-1024, calls it experimental, and confirms the final key with its own MACs, as above. The library's README says "Do not use it to protect real secrets yet".
- A [Zig](https://github.com/neudinger/CpaceOQUAKEplus) implementation of the augmented variant.

**What we would write ourselves in Rust**, from what is available:

- **CPace:** [`pakery-cpace`](https://crates.io/crates/pakery-cpace) with `pakery-crypto` 0.6.2 offers Ristretto255 and P-256, and neither the X25519 nor the P-384 the draft's configurations name.
- **ML-KEM:** `libcrux-ml-kem` 0.0.12 is already built here for TLS, with only ML-KEM-768 enabled.
- **Kemeleon**, which makes an ML-KEM key look like random bytes, **in constant time over big integers**. The [`kemeleon`](https://crates.io/crates/kemeleon) crate, 0.1.0-rc.1, is from 2024, older than the current draft, says it is under construction and unaudited, and builds on `num-bigint`. This is the hard part, since what leaks here leaks the code.
- **The two-round Feistel, the combiner and the context encoding:** small, and over HKDF.

The draft's test vectors cover only the first configuration of each protocol, X25519 with ML-KEM-1024. Any other choice needs vectors from another implementation.

### OQUAKE alone

This is the same without CPace, in two messages: 1,269 and 1,120 bytes with ML-KEM-768, or 1,660 and 1,600 with ML-KEM-1024. To keep the redeemer proving first, the Serving Server must be the one that starts it, so the exchange still comes to four messages. It is less to write, and rests on no elliptic curve. But if ML-KEM's assumption fails, or our implementation of it does, nothing hides the code (§11.1), and ours would be new. The draft allows it for temporary codes where the PAKE is easily updated and "no long-lived secrets are sent over the channel" (§2.2). An Invite is short-lived, but what it buys is not.

### A classical PAKE inside or beside ML-KEM

[Vazirinejad et al.](https://eprint.iacr.org/2026/1832) (J-PAKE inside a KEM) and Meta's [`pake-kem`](https://crates.io/crates/pake-kem) 0.1.0-pre.7 (CPace, then ML-KEM-768) both aim at recordings, and the paper says outright that it takes the immediate threat to be passive. `pake-kem` is the only Rust crate we found in this space from an established publisher, and its README is plain: "This is NOT a post-quantum PAKE", and active quantum adversaries "can make an unbounded number of password guesses per PAKE session". **It does not serve us**, since the party that matters is in the path. With today's SPAKE2 inside, one logarithm would still break every exchange.

### Other names met, and why they do not serve

- **CPace alone** is classical: see option E.
- **[CAKE and OCAKE](https://eprint.iacr.org/2023/470), [CHIC](https://eprint.iacr.org/2024/308) and NoIC** are the line of papers OQUAKE comes from. We found no byte-level specification of any but through the draft.
- **SPAKE2+, OPAQUE and the draft's `+` variants** are for a server holding a verifier. ADR-0065's reason for rejecting OPAQUE stands.
- **[`nachalo`](https://crates.io/crates/nachalo) 0.1.0** joins CPace, X25519 and ML-KEM-768, with words compared afterwards. It is unaudited, under two months old, and has a symbolic model but no computational proof. Its own findings say a party that sent the first message can later search the code at "one discrete logarithm per guess".
- **`anubis-wormhole` 1.0.0** calls itself post-quantum, and runs its code through this same `spake2` crate.

## 3. Designs needing no PAKE

### Compare a string on both machines

The two machines run an unauthenticated key exchange, both show a short string derived from everything said, and the reader confirms they match. A commitment sent first stops a party in the middle from choosing its values to make the strings collide. Without it, such a party could search for a match; with it, a string of *n* bits gives it one chance in 2ⁿ ([RFC 6189 §4.4.1.1](https://www.rfc-editor.org/rfc/rfc6189.html#section-4.4.1.1)). With ML-KEM, in our own sketch of the usual three-move shape:

```text
R → S  K_R, ML-KEM public key, commitment to n_R
S → R  ciphertext, n_S
R → S  n_R
       both show 40 bits of H(Relay, K_R, K_S, all of the above)
       the reader confirms on R and on S
S → R  sealed Invite
```

- **Offline guess: kept, by construction.** The string is no secret. It is settled only after every value is fixed, so there is nothing to search. This needs the commitment to hide and bind *during* the exchange, which a hash gives.
- **One guess: kept only if the Serving side runs one exchange for each press or each Invite.** Otherwise a party in the middle, having fixed the string on one side, retries on the other until it matches. With that held, its chance is 2⁻⁴⁰, about today's.
- **Review.** The idea is the oldest and best studied here: [Vaudenay (2005)](https://iacr.org/archive/crypto2005/36210303/36210303.pdf); a three-move version that authenticates both sides with one string, proven in the random oracle model ([Pasini and Vaudenay, 2006](https://www.iacr.org/archive/pkc2006/39580401/39580401.pdf)); ZRTP; and Matrix's [SAS verification](https://spec.matrix.org/v1.15/client-server-api/#short-authentication-string-sas-verification). [Post-quantum ZRTP](https://www.maths.ox.ac.uk/system/files/attachments/pqcrypto2024-Ferreira_0.pdf) puts a KEM in this same shape, with an analysis and open-source code. We know of no crate that does it for us, so **we would compose it ourselves**, though from ML-KEM, SHA-256, HKDF and an AEAD, all of which are built already.
- **What it asks of the reader.** Nothing to type: a look at two screens, and a press on each. The risk moves into that press. The exchange cannot tell whether anyone looked, and a reader who presses without comparing gives a party in the middle everything. The Serving machine must be pressed too, since a redeemer that says "it matched" might be the impostor. **That is the "Approve or Deny on the Serving machine" ADR-0065 rejected**, because "one careless press would give a phished Server what a Peer holds". Choosing this reopens that decision.
- **A variant that makes looking compulsory.** The reader types the Serving machine's string into the redeemer, as `nachalo` does with its words, and then presses on the Serving machine. A machine catches the mismatch, but the press remains, and the reader now does both.
- **It changes the order of things.** The string exists only once two machines are connected, so `/serve` cannot show it with the Invite. It appears when someone tries, which also lets any Server under the Account make it appear.

### A longer code, and a MAC

If a code is too long to search, it can go straight into a MAC's key:

```text
R → S  K_R, ML-KEM public key
S → R  ciphertext
R → S  MAC_R               keys = KDF(code, KEM secret, transcript)
S → R  failed, or MAC_S, sealed Invite
```

A stand-in for the Serving Server knows the KEM secret, and gets a MAC to search the code against. [RFC 9257 §4.2](https://www.rfc-editor.org/rfc/rfc9257.html#section-4.2) describes just that of TLS with a weak pre-shared key. So the offline-guess rule is met by length and not by structure, and length is the whole question:

| Characters | Bits | Cards, at ADR-0065's 10⁹ hashes a second, to search in ten minutes |
| --- | --- | --- |
| 8 | 40 | 2 |
| 12 | 60 | about 2 million |
| 16 | 80 | about 2 × 10¹² |
| 26 | 130 | about 2 × 10²⁷ |

- 2⁸⁰ in ten minutes looks out of anyone's reach, and a code is worthless after that. It is still below the 128 bits RFC 9257 §6 asks of a shared key. Meeting that takes 26 characters, which is no longer much of a short code.
- Stretching the code through a memory-hard function would add a good margin cheaply, since each side does it once. By how much was not measured.
- **One guess: kept**, as now. **The reader** does the same thing, with 16 characters (`K7QF-2MXP-9RTW-4HNC`) or 26 in place of eight.
- **Review.** The parts are standard. TLS 1.3 with an external pre-shared key and a hybrid key exchange is the well-reviewed form of the same idea, but rustls has no external pre-shared keys yet ([rustls#174](https://github.com/rustls/rustls/issues/174) is open, with work begun). For now **we would compose this too**, though there is less to get wrong than in any other option here that meets the rules.

### Proving a typed short code by commitments

Could a typed eight-character code be proven by commitments, much as Bluetooth's passkey entry does, with no PAKE? **On our own analysis, no.** Each side commits to the code under a fresh secret, then opens its commitment. Whoever opens first gives the other something to search 2⁴⁰ codes against:

- *Redeemer first:* a stand-in for the Serving Server learns a code still live there.
- *Serving side first:* the code is spent there, but whoever learned it can still stand in for the Serving Server to the redeemer, who is waiting.

Going a bit at a time spreads the same leak over rounds. RFC 9257 §4.2 says as much of weak keys in TLS: they are secure against an active party only with a PAKE.

### Other shapes ruled out

- **A code that is a truncated hash of the Serving key.** A party could search for a key of its own with the same 40 bits, which breaks the offline-guess rule.
- **No short code at all**, keeping the long string and the QR code. This needs no new cryptography. It gives up what ADR-0065 was for, and could be a holding position while a PAKE matures. It is option H below.

## 4. Comparison

"Kept" and "broken" are judged **with logarithms on Curve25519 assumed solvable**.

| Option | Offline guess | One guess | Messages, extra bytes | Asks of the reader | Review | Ours to write |
| --- | --- | --- | --- | --- | --- | --- |
| **Today: SPAKE2** | **Broken** by one logarithm, ever | **Broken** at the redeemer | 4 | 8 characters | RFC and proof; crate unaudited | - |
| **A. CPaceOQUAKE** | Kept while ML-KEM stands, with CPace beneath it | Kept | 4, about 2.5 to 3.5 KB | 8 characters | Individual draft, recent proofs, **no audit** | **Most**: from a draft, in constant time |
| **B. OQUAKE alone** | Kept while ML-KEM stands, with nothing beneath it | Kept | 4, about 2.4 to 3.3 KB | 8 characters | As A, **no audit** | Much of A |
| **C. Compare a string** | Kept, nothing to search | Kept, if one exchange at a time | 4, about 2.4 to 3.2 KB | A comparison, and a press on each machine | Idea well proven; our composition **unaudited** | Little, but **our own composition** |
| **D. Longer code and MAC** | Kept by length: 80 bits in practice, 128 by the book | Kept | 4, about 2.3 to 3.2 KB | 16 to 26 characters | Standard parts; our composition **unaudited** | Least of those that serve, but **our own composition** |
| **E. CPace alone** | **Broken**, at one logarithm for *each guess* | Weakened likewise | 4, about none | 8 characters | CFRG draft -21 and proofs; crates unaudited | Little |
| **F. Today's, with a stretched code** | **Broken**, with far more work for each guess | Weakened likewise | 4, none | 8 characters and a short wait | RFC 9382 recommends it | Very little |
| **G. A PAKE wrapped in ML-KEM** | **Broken** by an active party | **Broken** | 5 or so, 2.3 KB or more | 8 characters | The crate says it is not post-quantum | Little |
| **H. No short code** | - | - | - | The long string or a QR code | - | None |

**On E.** CPace turns the code into its own generator, so nothing can be worked out in advance and each guess takes a logarithm: it is "quantum-annoying". [Eaton and Stebila](https://eprint.iacr.org/2021/696) show this for one CPace variant, in a generic group with a logarithm oracle, and call it first steps in an idealized model. It says nothing of an attack in which a second logarithm on a curve is nearly free, and we cannot rule that out. If each one stays dear, some 2³⁹ in ten minutes is out of reach, and E improves greatly on today. But it rests on elliptic curves alone. On P-384 it would at least leave 256-bit curves, which is no more than the interim advice.

**On F.** One trick is worth noting. Salting the stretch with a nonce in the redeemer's opening stops anyone preparing a table in advance, at no extra message, and the Serving side does that work at most once for each code. It could add margin to D, and is no answer alone.

### For the decision

The choice is between three costs:

1. **Keep eight characters, and own a young PAKE (A).** The hybrid limits the damage: should ML-KEM or our use of it fail, CPace still stands beneath, *provided* the CPace half and the combiner are right. It would want an outside review before it is trusted, and may change before it is an RFC. The exchange's version byte allows for that, and so do the Pairing's version rules.
2. **Keep the cryptography plain, and ask more of the reader (C or D).** D keeps the ceremony and adds typing. C removes the typing and reopens a rejected decision.
3. **Wait (H)**, with the long string and the QR code, until a PAKE has a standard, or a reviewed Rust crate.

**Our reading:** E, F and G do not meet the two rules, and B saves too little over A to give up its fallback. Of the rest, D at 16 characters is the safest we could build ourselves now. A is where the field is going, and the only one that changes nothing for a reader. They combine: D or H first, and A once there is an implementation others have reviewed.

Whichever is chosen:

- **Version 1 must be refused outright, and never offered beside the new one.** A Relay can forge a refusal (ADR-0065), so a redeemer willing to fall back would be talked into it. croc's `auto` mode has this weakness, and [its own review](https://github.com/schollz/croc/blob/main/security/pqpake/README.md) says so.
- **Identity keys grow.** `KEY_FORMS` and `MAX_KEY` in `src/serving/short_invite.rs` hold a key to at most 120 bytes, and an ML-DSA-87 key is 2,592.

## What was read, and what is inferred

**Read, in full or in the parts cited:** ADR-0065 and ADR-0046; the exchange in `src/serving/short_invite.rs`; `spake2` 0.4.0's source; python-spake2's derivation of the constants; RFC 9382; `draft-vos-cfrg-pqpake-04` §§1-7, 9-12 and Appendix D; `draft-irtf-cfrg-cpace-21` §10.12; RFC 6189 §§4.4.1.1 and 7; RFC 9257 §§4.2 and 6; the IETF 127 CFRG minutes and slides; the READMEs of the crates and repositories named, at the versions given; croc's protocol note and review; Matrix's SAS section; Mozilla's, Chrome's and Filippo Valsorda's posts; the opening of Bartusek and Januzelli.

**Read only as an abstract, or as slides:** every ePrint paper cited, since ePrint refused automated downloads of the PDFs; Vaudenay 2005 and Pasini and Vaudenay 2006, whose copies were refused too, though [Pasini's 2005 thesis](https://infoscience.epfl.ch/record/99514) was read in part for its attack model; post-quantum ZRTP, as slides. **We checked no proof.**

**Inferred here, and wanting a second pair of eyes:** the table of what each party gains, though the draft's §§2.2 and 11.3 agree with its central claim; how CPaceOQUAKE maps onto our roles; the sketches of C and D; that commitments cannot prove a typed short code; every estimate of search cost.

**Not settled:**

- What a logarithm on Curve25519 costs, and whether many cost much more than one. Nobody has published it, and E and F cannot be judged without it.
- The NSA advisory and the agencies' joint statement were read only as Mozilla and Filippo Valsorda quote them.
- Whether CFRG or an IETF working group takes the draft up.
- Whether a Rust implementation exists beyond crates.io and what GitHub's search indexes.
