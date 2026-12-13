# Throwaway iPhone scan trial

Run `cargo run --locked --manifest-path crates/shaman-tui/prototype-iphone-scan/Cargo.toml` from this branch. Append `-- --report` for the exact expected strings and software results. Everything is synthetic. No invite is issued, no server is contacted and no scan is logged.

Start at 80 × 24. Number keys select a fixture. Up and down cycle correction level and light margin in modules. The sizes below include the caption.

| Key | Fixture | Bytes | Characters | L2 | L4 | M2 | M4 |
| --- | --- | ---: | ---: | --- | --- | --- | --- |
| 1 | LAN + relay | 110 | 186 | 45×24 | 49×26 | 53×28 | 57×30 |
| 2 | LAN only | 77 | 134 | 41×22 | 45×24 | 45×24 | 49×26 |
| 3 | Four direct addresses + relay | 146 | 244 | 53×28 | 57×30 | 57×30 | 61×32 |
| 4 | Beyond QR capacity | 3467 | 5558 | copy | copy | copy | copy |

Use iPhone Camera or Code Scanner to copy the decoded text. With Universal Clipboard, press **v** in the prototype to compare the Mac clipboard against the fixture locally. Alternatively paste via bracketed paste. **c** replaces the clipboard with the expected string, so reserve it for checking fallback after the scan trials. **q** exits.

Try five independent acquisitions per case, pointing away between attempts. Start with 1 and 2 at L2, then enlarge to at least 80 × 28 for 3. Record phone, iOS, scanner, display scaling, terminal, font, successes within two seconds, slower reads, misses and mismatches. Verify exact text at least once per case and retain any unexpected synthetic output. Repeat with another font or terminal if available. For misses compare L4 then M2 with the same setup and enough rows. Record the trade-off before choosing a default.

The software reader reconstructs ideal square pixels from half blocks. It cannot assess glyph seams, display scaling, physical camera focus or the iOS app's VisionKit scanner.
