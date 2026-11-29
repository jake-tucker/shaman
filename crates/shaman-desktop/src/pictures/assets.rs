//! Pure-Rust image builders for debug scenes and headless tests: valid PNG,
//! multi-frame animated GIF89a, and multi-frame animated WebP (VP8X + ANIM +
//! ANMF + VP8L) without external asset files.

/// Builds a valid uncompressed RGB PNG of `width × height` pixels filled with
/// `rgb`.
pub(crate) fn solid_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
    push_png_chunk(&mut out, b"IHDR", &ihdr);

    let row_bytes = 1 + (width as usize) * 3;
    let mut scanline = Vec::with_capacity(row_bytes);
    scanline.push(0); // filter type 0 (None)
    for _ in 0..width {
        scanline.extend_from_slice(&rgb);
    }
    let mut raw = Vec::with_capacity(row_bytes * (height as usize));
    for _ in 0..height {
        raw.extend_from_slice(&scanline);
    }
    let zlib = zlib_stored(&raw);
    push_png_chunk(&mut out, b"IDAT", &zlib);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

/// Builds a valid 2-frame animated GIF89a (`width × height`, looping
/// infinitely, 100 ms per frame) alternating between `frame0` and `frame1` RGB
/// colours.
#[cfg(test)]
pub(crate) fn animated_gif(width: u16, height: u16, frame0: [u8; 3], frame1: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    // Global Color Table flag = 1, color resolution = 1, sort = 0, GCT size = 1 (4 entries).
    out.push(0b1001_0001);
    out.push(0); // background color index
    out.push(0); // pixel aspect ratio
    // 4-entry Global Color Table.
    out.extend_from_slice(&frame0);
    out.extend_from_slice(&frame1);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&[255, 255, 255]);

    // NETSCAPE2.0 looping application extension (infinite loop).
    out.extend_from_slice(&[
        0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0', 0x03,
        0x01, 0x00, 0x00, 0x00,
    ]);

    for color_index in [0u8, 1u8] {
        // Graphic Control Extension: delay 10 (100 ms).
        out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04, 10, 0, 0, 0]);
        // Image Descriptor.
        out.push(0x2C);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.push(0); // no local color table

        // LZW stream with min_code_size = 2 (3-bit codes: 0..3 palette, 4 clear, 5 EOI).
        // Emit clear code periodically so code width stays 3 bits for any image size.
        out.push(2);
        let lzw = gif_lzw_solid(color_index, usize::from(width) * usize::from(height));
        for chunk in lzw.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0); // block terminator
    }

    out.push(0x3B); // GIF trailer
    out
}

/// Builds a valid 2-frame animated WebP (VP8X + ANIM + 2 × ANMF with lossless
/// VP8L solid-colour frames, 100 ms per frame).
#[cfg(test)]
pub(crate) fn animated_webp(width: u32, height: u32, frame0: [u8; 4], frame1: [u8; 4]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WEBP");

    // VP8X chunk: flags = 0x12 (alpha + animation), 3 reserved bytes, width-1 (24-bit), height-1 (24-bit).
    let mut vp8x = Vec::with_capacity(10);
    vp8x.extend_from_slice(&[0x12, 0, 0, 0]);
    vp8x.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    vp8x.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    push_riff_chunk(&mut body, b"VP8X", &vp8x);

    // ANIM chunk: transparent background, loop count 0 (infinite).
    push_riff_chunk(&mut body, b"ANIM", &[0, 0, 0, 0, 0, 0]);

    for rgba in [frame0, frame1] {
        let vp8l_payload = vp8l_solid(width, height, rgba);
        let mut anmf = Vec::with_capacity(16 + 8 + vp8l_payload.len() + 1);
        anmf.extend_from_slice(&[0, 0, 0]); // x / 2
        anmf.extend_from_slice(&[0, 0, 0]); // y / 2
        anmf.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        anmf.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        anmf.extend_from_slice(&100u32.to_le_bytes()[..3]); // 100 ms duration
        anmf.push(0x02); // do not blend, do not dispose
        push_riff_chunk(&mut anmf, b"VP8L", &vp8l_payload);
        push_riff_chunk(&mut body, b"ANMF", &anmf);
    }

    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32_update(0xFFFF_FFFF, kind);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    out.extend_from_slice(&[0x78, 0x01]); // CMF=8/32K, FLG=no-dict/check
    let mut offset = 0;
    while offset < data.len() {
        let len = (data.len() - offset).min(65_535);
        let last = u8::from(offset + len == data.len());
        out.push(last);
        let len16 = len as u16;
        out.extend_from_slice(&len16.to_le_bytes());
        out.extend_from_slice(&(!len16).to_le_bytes());
        out.extend_from_slice(&data[offset..offset + len]);
        offset += len;
    }
    if data.is_empty() {
        out.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    let adler = adler32(data);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
fn gif_lzw_solid(color_index: u8, pixel_count: usize) -> Vec<u8> {
    // Emit 3-bit codes with a CLEAR (4) before the dictionary reaches code 8 so
    // code size never grows past 3 bits.
    let mut bits = BitWriter::default();
    bits.push(4, 3); // CLEAR
    let mut since_clear = 0u8;
    for _ in 0..pixel_count {
        bits.push(u32::from(color_index), 3);
        since_clear += 1;
        if since_clear == 2 {
            bits.push(4, 3); // CLEAR before code table fills
            since_clear = 0;
        }
    }
    bits.push(5, 3); // EOI
    bits.finish()
}

#[cfg(test)]
fn push_riff_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(tag);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
}

#[cfg(test)]
fn vp8l_solid(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(14);
    out.push(0x2F); // VP8L signature
    let header: u32 = ((width - 1) & 0x3FFF) | (((height - 1) & 0x3FFF) << 14) | (1 << 28);
    out.extend_from_slice(&header.to_le_bytes());
    let mut bits = BitWriter::default();
    bits.push(0, 1); // no transform
    bits.push(0, 1); // no color cache
    bits.push(0, 1); // no meta prefix codes
    // 5 single-symbol prefix codes: green, red, blue, alpha, distance (0).
    for symbol in [rgba[1], rgba[0], rgba[2], rgba[3], 0] {
        bits.push(1, 1); // simple code
        bits.push(0, 1); // 1 symbol
        bits.push(1, 1); // 8-bit first symbol
        bits.push(u32::from(symbol), 8);
    }
    out.extend_from_slice(&bits.finish());
    out
}

#[cfg(test)]
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    acc: u32,
    count: u32,
}

#[cfg(test)]
impl BitWriter {
    fn push(&mut self, value: u32, width: u32) {
        self.acc |= (value & ((1u32 << width) - 1)) << self.count;
        self.count += width;
        while self.count >= 8 {
            self.bytes.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.count -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.bytes.push((self.acc & 0xFF) as u8);
        }
        self.bytes
    }
}
