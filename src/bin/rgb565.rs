//! Render a raw .rgb565 dump to PNG in both byte orders (and a swapped-nibble
//! variant) so we can eyeball which decoding the OV7670 actually used.
//!
//!   cargo run --bin rgb565 -- <file.rgb565> <width> <height>

use std::fs;

fn main() {
    let mut a = std::env::args().skip(1);
    let path = a.next().expect("usage: rgb565 <file> <w> <h>");
    let w: u32 = a.next().expect("width").parse().unwrap();
    let h: u32 = a.next().expect("height").parse().unwrap();
    let data = fs::read(&path).unwrap();

    // Try both byte orders and both channel orders (RGB vs BGR) so we can see
    // which decode the OV7670 actually used: 4 variants per dump.
    for (suffix, be, swap_rb) in [
        ("be-rgb", true, false),
        ("be-bgr", true, true),
        ("le-rgb", false, false),
        ("le-bgr", false, true),
    ] {
        let mut img = image::RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 2) as usize;
                if i + 1 >= data.len() {
                    continue;
                }
                let px = if be {
                    u16::from_be_bytes([data[i], data[i + 1]])
                } else {
                    u16::from_le_bytes([data[i], data[i + 1]])
                };
                let r5 = (px >> 11) & 0x1f;
                let g6 = (px >> 5) & 0x3f;
                let b5 = px & 0x1f;
                let r = ((r5 << 3) | (r5 >> 2)) as u8;
                let g = ((g6 << 2) | (g6 >> 4)) as u8;
                let b = ((b5 << 3) | (b5 >> 2)) as u8;
                let pixel = if swap_rb { [b, g, r] } else { [r, g, b] };
                img.put_pixel(x, y, image::Rgb(pixel));
            }
        }
        let out = format!("{}.{}.png", path, suffix);
        img.save(&out).unwrap();
        println!("wrote {}", out);
    }

    // 5x nearest-neighbour upscale of the be-rgb decode, to eyeball per-line
    // artifacts at a visible size.
    {
        let scale = 5u32;
        let mut img = image::RgbImage::new(w * scale, h * scale);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 2) as usize;
                if i + 1 >= data.len() { continue; }
                let px = u16::from_be_bytes([data[i], data[i + 1]]);
                let r5 = (px >> 11) & 0x1f;
                let g6 = (px >> 5) & 0x3f;
                let b5 = px & 0x1f;
                let r = ((r5 << 3) | (r5 >> 2)) as u8;
                let g = ((g6 << 2) | (g6 >> 4)) as u8;
                let b = ((b5 << 3) | (b5 >> 2)) as u8;
                for dy in 0..scale {
                    for dx in 0..scale {
                        img.put_pixel(x * scale + dx, y * scale + dy, image::Rgb([r, g, b]));
                    }
                }
            }
        }
        let out = format!("{}.be-5x.png", path);
        img.save(&out).unwrap();
        println!("wrote {}", out);
    }

    // Auto de-comb: pick the byte-swap phase (none / swap-even / swap-odd) that
    // minimises vertical roughness — mirrors the backend's snapshot decoder.
    {
        let decode = |mode: i32| -> image::RgbImage {
            let mut img = image::RgbImage::new(w, h);
            for y in 0..h {
                let swap = mode >= 0 && (y % 2) as i32 == mode;
                for x in 0..w {
                    let i = ((y * w + x) * 2) as usize;
                    if i + 1 >= data.len() { continue; }
                    let px = if swap { u16::from_le_bytes([data[i], data[i + 1]]) }
                             else { u16::from_be_bytes([data[i], data[i + 1]]) };
                    let r5 = (px >> 11) & 0x1f; let g6 = (px >> 5) & 0x3f; let b5 = px & 0x1f;
                    let r = ((r5 << 3) | (r5 >> 2)) as u8;
                    let g = ((g6 << 2) | (g6 >> 4)) as u8;
                    let b = ((b5 << 3) | (b5 >> 2)) as u8;
                    img.put_pixel(x, y, image::Rgb([r, g, b]));
                }
            }
            img
        };
        let roughness = |img: &image::RgbImage| -> u64 {
            let mut s = 0u64;
            for y in 1..h { for x in 0..w {
                let a = img.get_pixel(x, y).0; let b = img.get_pixel(x, y - 1).0;
                for c in 0..3 { let d = a[c] as i64 - b[c] as i64; s += (d * d) as u64; }
            }}
            s
        };
        let mut best = (-2i32, u64::MAX);
        for m in [-1, 0, 1] { let r = roughness(&decode(m)); if r < best.1 { best = (m, r); } }
        let img = decode(best.0);
        let out = format!("{}.auto.png", path);
        img.save(&out).unwrap();
        let label = match best.0 { 0 => "swap-even", 1 => "swap-odd", _ => "no-swap" };
        println!("wrote {} (chose {}, roughness {})", out, label, best.1);
        // also a 5x upscale of the auto result
        let scale = 5u32;
        let mut up = image::RgbImage::new(w * scale, h * scale);
        for y in 0..h { for x in 0..w {
            let p = *img.get_pixel(x, y);
            for dy in 0..scale { for dx in 0..scale { up.put_pixel(x*scale+dx, y*scale+dy, p); } }
        }}
        up.save(format!("{}.auto-5x.png", path)).unwrap();
    }

    // De-comb experiments (be-rgb base): the OV7670/ESP32 capture can leave a
    // one-byte phase offset on alternate lines, giving "different colour every
    // second line". Test two corrections to identify which (if either) fixes it:
    //   oddshift1 - shift odd rows' pixel start by +1 byte
    //   oddswap   - decode odd rows little-endian (byte-swapped) instead of big
    for (suffix, mode) in [("be-oddshift1", 0u8), ("be-oddswap", 1u8)] {
        let mut img = image::RgbImage::new(w, h);
        for y in 0..h {
            let odd = y % 2 == 1;
            for x in 0..w {
                let mut i = ((y * w + x) * 2) as usize;
                if odd && mode == 0 {
                    i += 1; // shift odd rows by one byte
                }
                if i + 1 >= data.len() {
                    continue;
                }
                let px = if odd && mode == 1 {
                    u16::from_le_bytes([data[i], data[i + 1]])
                } else {
                    u16::from_be_bytes([data[i], data[i + 1]])
                };
                let r5 = (px >> 11) & 0x1f;
                let g6 = (px >> 5) & 0x3f;
                let b5 = px & 0x1f;
                let r = ((r5 << 3) | (r5 >> 2)) as u8;
                let g = ((g6 << 2) | (g6 >> 4)) as u8;
                let b = ((b5 << 3) | (b5 >> 2)) as u8;
                img.put_pixel(x, y, image::Rgb([r, g, b]));
            }
        }
        let out = format!("{}.{}.png", path, suffix);
        img.save(&out).unwrap();
        println!("wrote {}", out);
    }
}
