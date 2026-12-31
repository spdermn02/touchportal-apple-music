//! Minimal RGBA8 PNG encoder for platforms without a system encoder in reach.
//! Compression is deflate with the fixed Huffman tables and matches against
//! the previous pixel and the pixel above, which suits flat-coloured icons.
use crate::util::R;

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for chunk in chunks {
        for byte in *chunk {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + *byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    b << 16 | a
}

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u32,
    count: u32,
}

impl Bits {
    /// Append `count` bits, least significant first.
    fn put(&mut self, value: u32, count: u32) {
        self.acc |= value << self.count;
        self.count += count;
        while self.count >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.count -= 8;
        }
    }
    /// Huffman codes are stored most significant bit first.
    fn code(&mut self, code: u32, length: u32) {
        let mut reversed = 0;
        for bit in 0..length {
            reversed |= ((code >> bit) & 1) << (length - 1 - bit);
        }
        self.put(reversed, length);
    }
    /// A literal/length symbol in the fixed Huffman table.
    fn symbol(&mut self, symbol: u32) {
        match symbol {
            0..=143 => self.code(0x30 + symbol, 8),
            144..=255 => self.code(0x190 + symbol - 144, 9),
            256..=279 => self.code(symbol - 256, 7),
            _ => self.code(0xc0 + symbol - 280, 8),
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

const LENGTH_BASE: [u32; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LENGTH_EXTRA: [u32; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u32; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193,
    12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// Index of the last table entry that does not exceed `value`.
fn slot(table: &[u32], value: u32) -> usize {
    table.iter().rposition(|base| *base <= value).unwrap_or(0)
}

fn deflate(data: &[u8], distances: &[usize]) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.put(1, 1); // final block
    bits.put(1, 2); // fixed Huffman tables
    let mut i = 0;
    while i < data.len() {
        let (mut best_len, mut best_dist) = (0usize, 0usize);
        for dist in distances {
            if *dist == 0 || *dist > i || *dist > 32768 {
                continue;
            }
            let limit = (data.len() - i).min(258);
            let mut len = 0;
            while len < limit && data[i + len] == data[i + len - dist] {
                len += 1;
            }
            if len > best_len {
                (best_len, best_dist) = (len, *dist);
            }
        }
        if best_len >= 3 {
            let l = slot(&LENGTH_BASE, best_len as u32);
            bits.symbol(257 + l as u32);
            bits.put(best_len as u32 - LENGTH_BASE[l], LENGTH_EXTRA[l]);
            let d = slot(&DIST_BASE, best_dist as u32);
            bits.code(d as u32, 5);
            bits.put(best_dist as u32 - DIST_BASE[d], DIST_EXTRA[d]);
            i += best_len;
        } else {
            bits.symbol(data[i] as u32);
            i += 1;
        }
    }
    bits.symbol(256); // end of block
    bits.finish()
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32(&[kind, body]).to_be_bytes());
}

pub fn encode(width: u32, height: u32, rgba: &[u8]) -> R<Vec<u8>> {
    let stride = width as usize * 4;
    if width == 0 || height == 0 || rgba.len() != stride * height as usize {
        return Err("PNG: pixel data does not match the image size".into());
    }
    // Each scanline is prefixed with filter type 0 (none).
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for row in rgba.chunks_exact(stride) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut zlib = vec![0x78, 0x01];
    zlib.extend_from_slice(&deflate(&raw, &[4, stride + 1]));
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, no interlace

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

#[cfg(all(test, windows))]
mod tests {
    use windows::core::Interface;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat};
    use windows::Storage::Streams::{DataWriter, IRandomAccessStream, InMemoryRandomAccessStream};

    /// Decode with Windows' own PNG decoder and compare every pixel.
    fn decoded(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let stream = InMemoryRandomAccessStream::new().unwrap();
        let writer = DataWriter::CreateDataWriter(&stream).unwrap();
        writer.WriteBytes(png).unwrap();
        writer.StoreAsync().unwrap().join().unwrap();
        writer.DetachStream().unwrap();
        let stream: IRandomAccessStream = stream.cast().unwrap();
        stream.Seek(0).unwrap();
        let decoder = BitmapDecoder::CreateAsync(&stream).unwrap().join().unwrap();
        let pixels = decoder
            .GetPixelDataTransformedAsync(
                BitmapPixelFormat::Rgba8,
                BitmapAlphaMode::Straight,
                &windows::Graphics::Imaging::BitmapTransform::new().unwrap(),
                windows::Graphics::Imaging::ExifOrientationMode::IgnoreExifOrientation,
                windows::Graphics::Imaging::ColorManagementMode::DoNotColorManage,
            )
            .unwrap()
            .join()
            .unwrap()
            .DetachPixelData()
            .unwrap();
        (decoder.PixelWidth().unwrap(), decoder.PixelHeight().unwrap(), pixels.to_vec())
    }

    #[test]
    fn round_trips_through_the_system_decoder() {
        // Flat areas, gradients and pseudo-random noise, at an awkward size.
        let (w, h) = (67u32, 41u32);
        let mut rgba = Vec::new();
        let mut seed = 0x1234_5678u32;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 24) as u8;
                rgba.extend_from_slice(&match (x / 16 + y / 16) % 3 {
                    0 => [0xef, 0x55, 0x76, 255],
                    1 => [x as u8 * 3, y as u8 * 5, 40, 200],
                    _ => [noise, noise ^ 0x5a, noise.wrapping_mul(7), 255],
                });
            }
        }
        let png = super::encode(w, h, &rgba).unwrap();
        assert_eq!(decoded(&png), (w, h, rgba));

        let flat = vec![7u8; 128 * 128 * 4];
        let png = super::encode(128, 128, &flat).unwrap();
        assert!(png.len() < 2000, "flat image should compress, got {} bytes", png.len());
        assert_eq!(decoded(&png).2, flat);
    }

    #[test]
    fn rejects_mismatched_size() {
        assert!(super::encode(2, 2, &[0; 15]).is_err());
    }
}
