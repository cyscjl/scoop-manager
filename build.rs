use std::fs;
use std::path::PathBuf;

#[path = "src/icon_pixels.rs"]
mod icon_pixels;

fn build_dib_entry(size: u32) -> Vec<u8> {
    let rgba = icon_pixels::render_icon_rgba(size);
    let xor_bytes = (size * size * 4) as usize;
    let mask_row_bytes = ((size as usize + 31) / 32) * 4;
    let and_bytes = mask_row_bytes * size as usize;

    let mut dib = Vec::with_capacity(40 + xor_bytes + and_bytes);

    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
    dib.extend_from_slice(&(xor_bytes as u32).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // Bottom-up BGRA pixels
    for y in (0..size as usize).rev() {
        for x in 0..size as usize {
            let idx = (y * size as usize + x) * 4;
            let r = rgba[idx];
            let g = rgba[idx + 1];
            let b = rgba[idx + 2];
            let a = rgba[idx + 3];
            dib.extend_from_slice(&[b, g, r, a]);
        }
    }

    // 1-bit AND mask
    for y in (0..size as usize).rev() {
        let mut row = vec![0u8; mask_row_bytes];
        for x in 0..size as usize {
            let a = rgba[(y * size as usize + x) * 4 + 3];
            if a == 0 {
                row[x / 8] |= 1 << (7 - (x % 8));
            }
        }
        dib.extend_from_slice(&row);
    }

    dib
}

fn generate_ico_bytes() -> Vec<u8> {
    let sizes = [16u32, 24, 32, 48, 64, 256];
    let payloads: Vec<(u32, Vec<u8>)> = sizes.into_iter().map(|s| (s, build_dib_entry(s))).collect();

    let count = payloads.len() as u16;
    let mut ico = Vec::new();

    ico.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // Type = 1 (ICO)
    ico.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + (payloads.len() as u32) * 16;
    for (size, data) in &payloads {
        let dim_byte = if *size >= 256 { 0u8 } else { *size as u8 };
        let bytes_len = data.len() as u32;
        ico.push(dim_byte);
        ico.push(dim_byte);
        ico.push(0);
        ico.push(0);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&bytes_len.to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += bytes_len;
    }

    for (_, data) in payloads {
        ico.extend_from_slice(&data);
    }

    ico
}

fn main() {
    println!("cargo:rerun-if-changed=src/icon_pixels.rs");
    println!("cargo:rerun-if-changed=build.rs");

    let ico_bytes = generate_ico_bytes();

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets_dir = manifest_dir.join("assets");
    let _ = fs::create_dir_all(&assets_dir);
    let asset_ico = assets_dir.join("icon.ico");
    fs::write(&asset_ico, &ico_bytes).expect("failed to write assets/icon.ico");

    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(asset_ico.to_str().expect("utf8 icon path"));
        res.compile().expect("failed to compile Windows icon resource");
    }
}
