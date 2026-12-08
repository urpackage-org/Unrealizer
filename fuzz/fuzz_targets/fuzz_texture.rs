#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use unrealizer_core::codecs::texture::{decode, TextureFormat};

#[derive(Arbitrary, Debug)]
struct TextureInput<'a> {
    format_idx: u8,
    width: u16,
    height: u16,
    block_w: u8,
    block_h: u8,
    data: &'a [u8],
}

fuzz_target!(|input: TextureInput<'_>| {
    let fmt = match input.format_idx % 16 {
        0 => TextureFormat::G8,
        1 => TextureFormat::Rgb8,
        2 => TextureFormat::Rgba8,
        3 => TextureFormat::Bgra8,
        4 => TextureFormat::V8U8,
        5 => TextureFormat::FloatRgba,
        6 => TextureFormat::Dxt1,
        7 => TextureFormat::Dxt3,
        8 => TextureFormat::Dxt5,
        9 => TextureFormat::Bc4,
        10 => TextureFormat::Bc5,
        11 => TextureFormat::Bc6h { signed: false },
        12 => TextureFormat::Bc7,
        13 => TextureFormat::Etc1,
        14 => TextureFormat::Etc2Rgba8,
        _ => TextureFormat::Astc {
            block_width: input.block_w as u32,
            block_height: input.block_h as u32,
        },
    };
    let w = (input.width as u32).min(256);
    let h = (input.height as u32).min(256);
    let _ = decode(fmt, input.data, w, h);
});
