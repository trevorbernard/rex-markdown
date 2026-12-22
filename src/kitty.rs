use std::io::Write;
use std::num::NonZeroU32;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

const CHUNK: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageId(NonZeroU32);

impl ImageId {
    pub const FIRST: ImageId = ImageId(NonZeroU32::MIN);

    pub fn new(id: u32) -> Option<Self> {
        NonZeroU32::new(id).map(ImageId)
    }

    pub fn next(self) -> Self {
        ImageId(self.0.checked_add(1).unwrap_or(NonZeroU32::MIN))
    }
}

impl std::fmt::Display for ImageId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    Zlib,
    Png,
}

#[derive(Clone, Copy)]
pub enum Layer {
    Page = 0,
    Code = 1,
    Overlay = 2,
}

pub struct Placement {
    pub id: ImageId,
    pub part: u32,
    pub x: u32,
    pub y: u32,
    pub src: [u32; 4],
    pub layer: Layer,
}

/// Transmits straight RGBA pixels as image `id` without displaying it.
pub fn transmit(
    out: &mut Vec<u8>,
    id: ImageId,
    (w, h): (u32, u32),
    rgba: &[u8],
    encoding: Encoding,
) {
    let (format, packed) = match encoding {
        Encoding::Zlib => {
            let mut z = ZlibEncoder::new(Vec::with_capacity(rgba.len() / 8), Compression::fast());
            z.write_all(rgba).unwrap();
            ("f=32,o=z", z.finish().unwrap())
        }
        Encoding::Png => {
            let mut png = Vec::with_capacity(rgba.len() / 2);
            let (fast, adaptive) = (CompressionType::Fast, FilterType::Adaptive);
            PngEncoder::new_with_quality(&mut png, fast, adaptive)
                .write_image(rgba, w, h, ExtendedColorType::Rgba8)
                .unwrap();
            ("f=100", png)
        }
    };
    let packed = STANDARD.encode(packed);
    let chunks: Vec<&[u8]> = packed.as_bytes().chunks(CHUNK).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let more = (i + 1 < chunks.len()) as u8;
        if i == 0 {
            let _ = write!(out, "\x1b_Ga=t,q=2,{format},i={id},s={w},v={h},m={more};");
        } else {
            let _ = write!(out, "\x1b_Gm={more};");
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
}

/// Shows the `src` rect (x, y, w, h) of an image with its top-left at pixel
/// (`x`, `y`) of the screen, given the cell size. Re-placing the same image and
/// part moves it.
pub fn place(out: &mut Vec<u8>, cell: Cell, placement: &Placement) {
    let Placement {
        id,
        part,
        x,
        y,
        src: [sx, sy, sw, sh],
        layer,
    } = *placement;
    let _ = write!(
        out,
        "\x1b[{};{}H\x1b_Ga=p,q=1,i={id},p={part},x={sx},y={sy},w={sw},h={sh},X={},Y={},z={},C=1\x1b\\",
        y / cell.h + 1,
        x / cell.w + 1,
        x % cell.w,
        y % cell.h,
        layer as i32,
    );
}

/// Removes every placement of image `id`, keeping its data.
pub fn unplace(out: &mut Vec<u8>, id: ImageId) {
    let _ = write!(out, "\x1b_Ga=d,q=2,d=i,i={id}\x1b\\");
}

pub fn unplace_part(out: &mut Vec<u8>, id: ImageId, p: u32) {
    let _ = write!(out, "\x1b_Ga=d,q=2,d=i,i={id},p={p}\x1b\\");
}

/// Shows all of image `id` at pixel `(px, py)`, above the page and code.
pub fn overlay(out: &mut Vec<u8>, id: ImageId, px: u32, py: u32, cell: Cell) {
    let Cell { w: cw, h: ch } = cell;
    let _ = write!(
        out,
        "\x1b[{};{}H\x1b_Ga=p,q=1,i={id},p=1,X={},Y={},z={},C=1\x1b\\",
        py / ch + 1,
        px / cw + 1,
        px % cw,
        py % ch,
        Layer::Overlay as i32,
    );
}

pub fn free(out: &mut Vec<u8>, id: ImageId) {
    let _ = write!(out, "\x1b_Ga=d,q=2,d=I,i={id}\x1b\\");
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn chunks_large_payloads() {
        let mut out = Vec::new();
        let noise: Vec<u8> = (0..30_000u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        transmit(
            &mut out,
            ImageId::new(7).unwrap(),
            (100, 75),
            &noise,
            Encoding::Zlib,
        );
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("\x1b_Ga=t,q=2,f=32,o=z,i=7,s=100,v=75,m=1;"));
        assert!(s.contains("\x1b_Gm=0;"));
        assert!(s.split("\x1b\\").all(|p| p.len() <= CHUNK + 64));
        let chunks: Vec<(&str, &str)> = s
            .split_terminator("\x1b\\")
            .map(|chunk| chunk.split_once(';').unwrap())
            .collect();
        let (last, rest) = chunks.split_last().unwrap();
        assert!(rest.iter().all(|(keys, _)| keys.ends_with("m=1")));
        assert!(last.0.ends_with("m=0"));
        let payload: String = chunks.iter().map(|(_, data)| *data).collect();
        let mut pixels = Vec::new();
        flate2::read::ZlibDecoder::new(&STANDARD.decode(payload).unwrap()[..])
            .read_to_end(&mut pixels)
            .unwrap();
        assert_eq!(pixels, noise);
    }
}
