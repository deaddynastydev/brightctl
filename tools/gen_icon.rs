//! One-off generator for `assets/app.ico`.
//!
//! Renders the amber sun used by brightctl/brightgui — the exact
//! `brightctl::icon::sun_icon_buffer` math that draws the tray and window
//! icons — at 7 sizes (16, 24, 32, 48, 64, 128, 256), encodes each buffer as
//! a PNG (RGBA, colour type 6, bit depth 8, filter 0 per scanline) using
//! stored (uncompressed) deflate blocks, and packs the seven PNGs into a
//! single Windows .ico (ICONDIR + one ICONDIRENTRY per image + PNG blobs).
//!
//! Pure `std`: the PNG encoder below hand-rolls the container chunks
//! (signature, IHDR, IDAT, IEND), a zlib stream built from stored deflate
//! blocks with an adler32 trailer, and a crc32 table implementation.
//!
//! Usage (requires a temporary `[[bin]]` entry, removed again afterwards so
//! the tool does not ship in the package):
//!   1. Temporarily add to Cargo.toml:
//!        [[bin]]
//!        name = "gen_icon"
//!        path = "tools/gen_icon.rs"
//!   2. `cargo run --bin gen_icon`
//!   3. Remove the `[[bin]]` entry from Cargo.toml
//! The generated `assets/app.ico` is committed as a source asset.

use brightctl::icon::sun_icon_buffer;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

/// Icon sizes embedded in the .ico, smallest first.
const SIZES: [usize; 7] = [16, 24, 32, 48, 64, 128, 256];

fn main() {
    let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    std::fs::create_dir_all(&out_dir).expect("create assets directory");
    let out_path = out_dir.join("app.ico");

    let mut pngs = Vec::with_capacity(SIZES.len());
    for &size in &SIZES {
        let rgba = sun_icon_buffer(size);
        assert_eq!(rgba.len(), size * size * 4, "unexpected buffer length");
        pngs.push(encode_png(size, &rgba));
    }

    let ico = pack_ico(&pngs);
    let file = File::create(&out_path).expect("create assets/app.ico");
    let mut out = BufWriter::new(file);
    out.write_all(&ico).expect("write assets/app.ico");
    out.flush().expect("flush assets/app.ico");

    println!(
        "wrote {} ({} bytes, {} PNG images)",
        out_path.display(),
        ico.len(),
        pngs.len()
    );
}

/// Encode a square RGBA buffer as a PNG: signature, IHDR, IDAT, IEND.
fn encode_png(size: usize, rgba: &[u8]) -> Vec<u8> {
    assert_eq!(rgba.len(), size * size * 4);

    // Raw scanline stream: one filter-type byte (0 = None) per row.
    let mut raw = Vec::with_capacity(size * (1 + size * 4));
    for y in 0..size {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * size * 4..(y + 1) * size * 4]);
    }

    let mut png = Vec::with_capacity(raw.len() / 2 + 64);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(size as u32).to_be_bytes()); // width
    ihdr[4..8].copy_from_slice(&(size as u32).to_be_bytes()); // height
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // colour type: truecolour with alpha (RGBA)
    // ihdr[10] = 0 compression (deflate), [11] = 0 filter method,
    // ihdr[12] = 0 interlace — left as the zero-initialised defaults.
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zlib_stored(&raw));
    push_chunk(&mut png, b"IEND", &[]);
    png
}

/// Append one PNG chunk: length, type, data, CRC-32 over type+data.
fn push_chunk(png: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    png.extend_from_slice(&(data.len() as u32).to_be_bytes());
    png.extend_from_slice(tag);
    png.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(tag);
    crc_input.extend_from_slice(data);
    png.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// zlib stream (`0x78 0x01` header) holding the payload in stored
/// (uncompressed, ≤65535 bytes each) deflate blocks + adler32 trailer.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let block_overhead = 5 * (data.len() / 65535 + 1);
    let mut out = Vec::with_capacity(data.len() + block_overhead + 6);
    out.push(0x78); // CMF: deflate, 32 KiB window
    out.push(0x01); // FLG: check bits valid, no dictionary, fastest mode
    if data.is_empty() {
        // A zlib stream must contain at least one (empty) final block.
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    }
    let mut chunks = data.chunks(65535).peekable();
    while let Some(chunk) = chunks.next() {
        let final_block = chunks.peek().is_none();
        out.push(u8::from(final_block)); // BFINAL, BTYPE = 00 (stored)
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes()); // one's complement
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// Pack PNG blobs into an .ico: ICONDIR, one ICONDIRENTRY per image, then
/// the image data. PNG-compressed entries (Vista+); offsets are absolute
/// byte offsets from the start of the file.
fn pack_ico(pngs: &[Vec<u8>]) -> Vec<u8> {
    let payload = pngs.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(6 + 16 * pngs.len() + payload);
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved, must be 0
    out.extend_from_slice(&1u16.to_le_bytes()); // type: 1 = icon
    out.extend_from_slice(&(pngs.len() as u16).to_le_bytes()); // image count

    // Image data begins after the ICONDIR and all ICONDIRENTRYs.
    let mut offset = (6 + 16 * pngs.len()) as u32;
    for png in pngs {
        // Side length from the PNG IHDR (big-endian u32 at byte offset 16).
        let side = u32::from_be_bytes([png[16], png[17], png[18], png[19]]) as u16;
        out.push((side % 256) as u8); // width in pixels (0 encodes 256)
        out.push((side % 256) as u8); // height in pixels (0 encodes 256)
        out.push(0); // colours in the palette (unused for 32bpp)
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(png.len() as u32).to_le_bytes()); // data size
        out.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for png in pngs {
        out.extend_from_slice(png);
    }
    out
}

/// CRC-32 (IEEE 802.3, reflected, poly 0xEDB88320) as used by PNG chunks.
fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFF;
    for &byte in data {
        crc = table[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// Adler-32 checksum closing a zlib stream (serialised big-endian).
fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}
