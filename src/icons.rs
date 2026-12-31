//! Button icons drawn in code, and PNG encode/decode through Windows' own
//! imaging component (no third-party image library).
use std::collections::HashMap;
use std::sync::LazyLock;

#[cfg(not(windows))]
use crate::util::R;

const SIZE: usize = 128;
type Rgb = [u8; 3];
type Pt = (f32, f32);
const WHITE: Rgb = [255, 255, 255];
const PINK: Rgb = [0xef, 0x55, 0x76];
const GREY: Rgb = [0x77, 0x7b, 0x85];
const DASH: Rgb = [0x99, 0x99, 0x99];

struct Canvas(Vec<u8>);

impl Canvas {
    fn new() -> Self {
        let mut px = Vec::with_capacity(SIZE * SIZE * 4);
        for _ in 0..SIZE * SIZE {
            px.extend_from_slice(&[25, 27, 34, 255]);
        }
        Canvas(px)
    }
    /// Fill wherever `inside` holds, anti-aliased with 4x4 samples per pixel.
    fn fill(&mut self, color: Rgb, inside: impl Fn(f32, f32) -> bool) {
        for y in 0..SIZE {
            for x in 0..SIZE {
                let mut hits = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        if inside(x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0) {
                            hits += 1;
                        }
                    }
                }
                if hits > 0 {
                    let a = hits as f32 / 16.0;
                    let p = &mut self.0[(y * SIZE + x) * 4..][..3];
                    for i in 0..3 {
                        p[i] = (p[i] as f32 * (1.0 - a) + color[i] as f32 * a).round() as u8;
                    }
                }
            }
        }
    }
    fn line(&mut self, points: &[Pt], width: f32, color: Rgb) {
        let pts: Vec<Pt> = points.iter().map(|(x, y)| (x + 0.5, y + 0.5)).collect();
        let r2 = (width / 2.0) * (width / 2.0);
        self.fill(color, |x, y| {
            pts.windows(2).any(|s| {
                let ((ax, ay), (bx, by)) = (s[0], s[1]);
                let (dx, dy) = (bx - ax, by - ay);
                let len2 = dx * dx + dy * dy;
                let t = if len2 > 0.0 { (((x - ax) * dx + (y - ay) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (px, py) = (ax + t * dx - x, ay + t * dy - y);
                px * px + py * py <= r2
            })
        });
    }
    fn polygon(&mut self, points: &[Pt], color: Rgb) {
        let pts: Vec<Pt> = points.iter().map(|(x, y)| (x + 0.5, y + 0.5)).collect();
        self.fill(color, |x, y| {
            let mut inside = false;
            let mut j = pts.len() - 1;
            for i in 0..pts.len() {
                let ((xi, yi), (xj, yj)) = (pts[i], pts[j]);
                if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                    inside = !inside;
                }
                j = i;
            }
            inside
        });
    }
    fn ellipse(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), color: Rgb) {
        let (cx, cy, rx, ry) = ((x0 + x1 + 1.0) / 2.0, (y0 + y1 + 1.0) / 2.0, (x1 - x0 + 1.0) / 2.0, (y1 - y0 + 1.0) / 2.0);
        self.fill(color, |x, y| ((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2) <= 1.0);
    }
    fn rounded_rect(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), radius: f32, color: Rgb) {
        let (x1, y1) = (x1 + 1.0, y1 + 1.0);
        self.fill(color, |x, y| {
            if x < x0 || x > x1 || y < y0 || y > y1 {
                return false;
            }
            let cx = x.clamp(x0 + radius, x1 - radius);
            let cy = y.clamp(y0 + radius, y1 - radius);
            (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
        });
    }
}

fn draw(kind: &str) -> Vec<u8> {
    let mut c = Canvas::new();
    match kind {
        "pause" => {
            for x in [42.0, 73.0] {
                c.rounded_rect((x, 33.0, x + 14.0, 95.0), 3.0, WHITE);
            }
        }
        "play" => c.polygon(&[(45.0, 31.0), (98.0, 64.0), (45.0, 97.0)], WHITE),
        "art" => {
            c.ellipse((27.0, 73.0, 57.0, 98.0), PINK);
            c.ellipse((73.0, 61.0, 103.0, 86.0), PINK);
            c.line(&[(53.0, 83.0), (53.0, 37.0), (99.0, 26.0), (99.0, 73.0)], 9.0, PINK);
        }
        "normal" => {
            for y in [45.0, 64.0, 83.0] {
                c.line(&[(30.0, y), (98.0, y)], 6.0, WHITE);
            }
        }
        "repeat" | "repeat_one" | "repeat_off" => {
            let accent = if kind == "repeat_off" { GREY } else { PINK };
            c.line(&[(29.0, 51.0), (29.0, 38.0), (91.0, 38.0), (91.0, 51.0)], 6.0, accent);
            c.polygon(&[(79.0, 49.0), (103.0, 49.0), (91.0, 62.0)], accent);
            c.line(&[(99.0, 77.0), (99.0, 90.0), (37.0, 90.0), (37.0, 77.0)], 6.0, accent);
            c.polygon(&[(25.0, 79.0), (49.0, 79.0), (37.0, 66.0)], accent);
            if kind == "repeat_one" {
                c.line(&[(57.0, 59.0), (64.0, 53.0), (64.0, 75.0)], 5.0, WHITE);
                c.line(&[(57.0, 75.0), (71.0, 75.0)], 4.0, WHITE);
            }
        }
        "shuffle" | "shuffle_off" => {
            let accent = if kind == "shuffle_off" { GREY } else { PINK };
            c.line(&[(27.0, 40.0), (46.0, 40.0), (81.0, 87.0), (96.0, 87.0)], 6.0, accent);
            c.line(&[(27.0, 87.0), (46.0, 87.0), (81.0, 40.0), (96.0, 40.0)], 6.0, accent);
            for y in [40.0, 87.0] {
                c.polygon(&[(90.0, y - 11.0), (105.0, y), (90.0, y + 11.0)], accent);
            }
        }
        "shuffle_repeat" | "shuffle_repeat_one" => {
            c.line(&[(24.0, 30.0), (40.0, 30.0), (77.0, 67.0), (96.0, 67.0)], 5.0, PINK);
            c.line(&[(24.0, 67.0), (40.0, 67.0), (77.0, 30.0), (96.0, 30.0)], 5.0, PINK);
            for y in [30.0, 67.0] {
                c.polygon(&[(88.0, y - 8.0), (103.0, y), (88.0, y + 8.0)], PINK);
            }
            c.line(&[(31.0, 88.0), (31.0, 80.0), (94.0, 80.0), (94.0, 88.0)], 4.0, WHITE);
            c.polygon(&[(87.0, 86.0), (101.0, 86.0), (94.0, 94.0)], WHITE);
            c.line(&[(94.0, 96.0), (94.0, 104.0), (31.0, 104.0), (31.0, 96.0)], 4.0, WHITE);
            c.polygon(&[(24.0, 98.0), (38.0, 98.0), (31.0, 90.0)], WHITE);
            if kind == "shuffle_repeat_one" {
                c.line(&[(63.0, 86.0), (63.0, 98.0)], 3.0, WHITE);
            }
        }
        _ => c.line(&[(32.0, 64.0), (96.0, 64.0)], 7.0, DASH),
    }
    c.0
}

const KINDS: [&str; 12] = [
    "play", "pause", "art", "off", "normal", "repeat", "repeat_one", "shuffle", "shuffle_repeat", "shuffle_repeat_one",
    "repeat_off", "shuffle_off",
];

static ICONS: LazyLock<HashMap<&'static str, Vec<u8>>> = LazyLock::new(|| {
    KINDS
        .iter()
        .map(|kind| {
            let png = encode_png(SIZE as u32, SIZE as u32, &draw(kind)).unwrap_or_else(|e| {
                crate::warn!("Icon {kind} could not be encoded: {e}");
                Vec::new()
            });
            (*kind, png)
        })
        .collect()
});

pub fn icon(kind: &str) -> &'static [u8] {
    ICONS.get(kind).map(Vec::as_slice).unwrap_or(&[])
}

/// PNG encoding. Windows uses the system imaging component, which also
/// decodes and scales album art; elsewhere a small built-in encoder is used.
#[cfg(not(windows))]
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> R<Vec<u8>> {
    crate::png::encode(width, height, rgba)
}

#[cfg(windows)]
pub use system::{encode_art, encode_png};

#[cfg(windows)]
mod system {
    use windows::core::Interface;
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapBounds, BitmapDecoder, BitmapEncoder, BitmapInterpolationMode, BitmapPixelFormat,
        BitmapTransform, ColorManagementMode, ExifOrientationMode,
    };
    use windows::Storage::Streams::{DataReader, IRandomAccessStream, InMemoryRandomAccessStream};
    use windows_future::IAsyncOperation;

    use crate::util::{Es, R};

    fn read_all(stream: &IRandomAccessStream) -> windows::core::Result<Vec<u8>> {
        let size = stream.Size()? as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        let load: IAsyncOperation<u32> = reader.LoadAsync(size)?.cast()?;
        load.join()?;
        let mut buf = vec![0u8; size as usize];
        reader.ReadBytes(&mut buf)?;
        Ok(buf)
    }

    pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> R<Vec<u8>> {
        (|| -> windows::core::Result<Vec<u8>> {
            let stream: IRandomAccessStream = InMemoryRandomAccessStream::new()?.cast()?;
            let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::PngEncoderId()?, &stream)?.join()?;
            encoder.SetPixelData(BitmapPixelFormat::Rgba8, BitmapAlphaMode::Straight, width, height, 96.0, 96.0, rgba)?;
            encoder.FlushAsync()?.join()?;
            read_all(&stream)
        })()
        .es()
    }

    /// Decode album art of any format Windows understands, centre-crop to a
    /// 256x256 square and return it as PNG.
    pub fn encode_art(stream: &IRandomAccessStream) -> R<Vec<u8>> {
        const EDGE: u32 = 256;
        let mut pixels = (|| -> windows::core::Result<Vec<u8>> {
            let decoder = BitmapDecoder::CreateAsync(stream)?.join()?;
            let (w, h) = (decoder.PixelWidth()?.max(1), decoder.PixelHeight()?.max(1));
            let scale = EDGE as f64 / w.min(h) as f64;
            let sw = ((w as f64 * scale).round() as u32).max(EDGE);
            let sh = ((h as f64 * scale).round() as u32).max(EDGE);
            let transform = BitmapTransform::new()?;
            transform.SetScaledWidth(sw)?;
            transform.SetScaledHeight(sh)?;
            transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
            transform.SetBounds(BitmapBounds { X: (sw - EDGE) / 2, Y: (sh - EDGE) / 2, Width: EDGE, Height: EDGE })?;
            let data = decoder
                .GetPixelDataTransformedAsync(
                    BitmapPixelFormat::Rgba8,
                    BitmapAlphaMode::Straight,
                    &transform,
                    ExifOrientationMode::IgnoreExifOrientation,
                    ColorManagementMode::DoNotColorManage,
                )?
                .join()?
                .DetachPixelData()?;
            Ok(data.to_vec())
        })()
        .es()?;
        if pixels.len() != (EDGE * EDGE * 4) as usize {
            return Err("Unexpected artwork size".into());
        }
        for p in pixels.chunks_exact_mut(4) {
            p[3] = 255;
        }
        encode_png(EDGE, EDGE, &pixels)
    }
}
