# Issue #1142: Compact Terminal QR Scanner Fixtures and Physical Validation Pass

Recorded for [issue #1142](https://github.com/jake-tucker/shaman/issues/1142) (part of [Spec #1130](https://github.com/jake-tucker/shaman/issues/1130), ADR-0118, decisions [#1114](https://github.com/jake-tucker/shaman/issues/1114#issuecomment-7645939724) and [#1127](https://github.com/jake-tucker/shaman/issues/1127#issuecomment-7670248270)).

## Synthetic fixtures (zero real secrets)

All four fixtures are deterministically generated from public dummy bytes (`blake3("fake fingerprint")` for the 32-byte serving pin and `blake3("fake token")` for the 32-byte token) through `shaman_pairing::invite_v2::encode_invite_v2` and rendered with the production `shaman_tui::InviteQrCode` Compact renderer (`EcLevel::L`, explicit 10-byte prefix byte segment + uppercase Base32 alphanumeric segment, 2-module light margin, fixed 256-colour black/white, upper module as background, `▄` or space, odd last row padded light, single caption row). No server is contacted and no real credential appears in fixtures or screenshots.

| # | Fixture | Hostname & ways | Binary bytes | Characters | QR symbol | Cells (with caption) | 80 × 24 behaviour |
| ---: | --- | --- | ---: | ---: | --- | ---: | --- |
| 1 | LAN + relay | `office-workstation`, `192.168.1.20:7777`, `https://relay.example.com` | 110 | 186 | 6-L (41 modules) | 45 × 24 | Fits and scans |
| 2 | LAN only | `desk`, `192.168.1.20:7777` | 77 | 134 | 5-L (37 modules) | 41 × 22 | Fits and scans |
| 3 | Multi-address | `office-workstation`, 3 IPv4 + 1 IPv6 + `https://relay.example.com` | 146 | 244 | 8-L (49 modules) | 53 × 28 | Shows required size (`53 × 28`) + copy fallback; enlarge to ≥ 80 × 28 |
| 4 | Above QR capacity | Multi-address + 15 long relays | 3,467 | 5,558 | Beyond 40-L | Copy only | Shows capacity fallback + copy complete string |

### Confirmed expected strings (fixtures 1–3)

1. **LAN + relay** (186 chars):
   ```text
   shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGASN5TGM2LDMUWXO33SNNZXIYLUNFXW4AIGYCUACFA6MEBRC4TFNRQXSLTFPBQW24DMMUXGG33N
   ```
2. **LAN only** (134 chars):
   ```text
   shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGAEMRSXG2YBA3AKQAIUDZQQ
   ```
3. **Multi-address** (244 chars):
   ```text
   shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGASN5TGM2LDMUWXO33SNNZXIYLUNFXW4AIGYCUACFA6MEAQMZDFMZTR4YIBAYFAAAAIDZQQEEX5PIIVZIPAAAAAAAAAAAJDIVTYDZQQGELSMVWGC6JOMV4GC3LQNRSS4Y3PNU
   ```

Expected full 64-hex pin for all four fixtures:
`9cd6556dbc60a710d378a3011d01d7ed1579705742bce1dc9daaac79dfe006b0`

## Running the fixture harness

Verify dimensions, exact strings, and software round-trip decoding without an interactive terminal:

```sh
cargo run --locked -p shaman-tui --example invite_qr_fixtures -- --report
```

Launch the interactive Compact QR display for physical iPhone scanning:

```sh
cargo run --locked -p shaman-tui --example invite_qr_fixtures
```

Controls: `1`–`4` or `←`/`→` select fixture, `c` copies the complete synthetic string to the clipboard, `q` or `Esc` exits.

## Physical validation pass procedure (for #1147)

Automated software decoding (`rqrr`, simulated glyph-gap raster, and Core Image `CIDetector`) does **not** substitute for the physical iPhone scanner pass.

Before release (#1147), run the five-acquisition check using the installed iOS app's VisionKit scanner against a real terminal:

1. Open a terminal sized to **80 × 24** and launch `cargo run --locked -p shaman-tui --example invite_qr_fixtures`.
2. For **Fixture 1 (`LAN + relay`, 45 × 24)** and **Fixture 2 (`LAN only`, 41 × 22)**:
   - Perform **5 fresh acquisitions** per fixture, pointing the phone away between attempts, with no zoom or manual adjustment.
   - Require **5/5 exact reads** displaying the expected hostname (`office-workstation` / `desk`), full 64-hex pin (`9cd6556d…dfe006b0`), and offered ways.
3. With the terminal still at **80 × 24**, select **Fixture 3 (`Multi-address`, 53 × 28)**:
   - Confirm the terminal shows the required size (`53 × 28`) and copy fallback, and `c` copies the complete 244-character invite.
   - Enlarge the terminal to at least **80 × 28** and perform **5 fresh acquisitions**, requiring **5/5 exact reads** showing all 5 ways.
4. Select **Fixture 4 (`Above QR capacity`, 5,558 chars)**:
   - Confirm the capacity fallback is shown and `c` copies all 5,558 characters cleanly.
5. Repeat with a second terminal emulator or font where available.
6. Record phone model, iOS version, terminal emulator, font, display scaling, window size, per-fixture success counts, latencies, and any misses in `docs/validation/0987-hardware-identity.md` under #1147.
