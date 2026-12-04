use std::path::Path;

use cpui::Bitmap;

#[path = "icon_pixels.rs"]
mod icon_pixels;

pub use icon_pixels::render_icon_rgba;

pub fn app_icon_bitmap(size: u32) -> Bitmap {
    let rgba = render_icon_rgba(size);
    Bitmap::from_rgba(size, size, rgba).expect("valid icon RGBA buffer")
}

/// High-quality premultiplied-alpha area-average downsampler (src_size -> dst_size).
/// Avoids nearest-neighbor jaggedness and dark alpha halos at any Windows DPI scale.
pub fn downsample_rgba_area(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut out = vec![0u8; dw * dh * 4];
    let scale_x = sw as f32 / dw as f32;
    let scale_y = sh as f32 / dh as f32;

    for dy in 0..dh {
        let y0 = dy as f32 * scale_y;
        let y1 = (dy + 1) as f32 * scale_y;
        let iy0 = (y0.floor() as usize).min(sh.saturating_sub(1));
        let iy1 = (y1.ceil() as usize).min(sh);

        for dx in 0..dw {
            let x0 = dx as f32 * scale_x;
            let x1 = (dx + 1) as f32 * scale_x;
            let ix0 = (x0.floor() as usize).min(sw.saturating_sub(1));
            let ix1 = (x1.ceil() as usize).min(sw);

            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;
            let mut weight_sum = 0.0f32;

            for sy in iy0..iy1 {
                let wy = ((sy + 1) as f32).min(y1) - (sy as f32).max(y0);
                if wy <= 0.0 {
                    continue;
                }
                let row_off = sy * sw * 4;
                for sx in ix0..ix1 {
                    let wx = ((sx + 1) as f32).min(x1) - (sx as f32).max(x0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let idx = row_off + sx * 4;
                    let a = src[idx + 3] as f32 / 255.0;
                    acc_r += (src[idx] as f32) * a * w;
                    acc_g += (src[idx + 1] as f32) * a * w;
                    acc_b += (src[idx + 2] as f32) * a * w;
                    acc_a += a * w;
                    weight_sum += w;
                }
            }

            let dst_idx = (dy * dw + dx) * 4;
            if weight_sum > 0.0 && acc_a > 1e-4 {
                let out_a = (acc_a / weight_sum).clamp(0.0, 1.0);
                out[dst_idx] = (acc_r / acc_a).round().clamp(0.0, 255.0) as u8;
                out[dst_idx + 1] = (acc_g / acc_a).round().clamp(0.0, 255.0) as u8;
                out[dst_idx + 2] = (acc_b / acc_a).round().clamp(0.0, 255.0) as u8;
                out[dst_idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(windows)]
fn target_icon_physical_px(logical_px: u32) -> u32 {
    #[link(name = "user32")]
    extern "system" {
        fn GetDpiForSystem() -> u32;
    }
    let dpi = unsafe { GetDpiForSystem() };
    let safe_dpi = if (96..=384).contains(&dpi) { dpi } else { 96 };
    ((logical_px * safe_dpi + 48) / 96).clamp(logical_px, 128)
}

/// Extract a crisp HiDPI-aligned RGBA Bitmap from a Windows executable's embedded icon.
#[cfg(windows)]
pub fn extract_exe_icon_bitmap(exe_path: &Path) -> Option<Bitmap> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    if !exe_path.is_file() {
        return None;
    }

    const EXTRACT_SIZE: i32 = 128;
    const LOGICAL_SIZE: u32 = 32;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    const DI_NORMAL: u32 = 0x0003;

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 1],
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ExtractIconExW(
            lpsz_file: *const u16,
            n_icon_index: i32,
            phicon_large: *mut *mut c_void,
            phicon_small: *mut *mut c_void,
            n_icons: u32,
        ) -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn PrivateExtractIconsW(
            sz_file_name: *const u16,
            n_icon_index: i32,
            cx_icon: i32,
            cy_icon: i32,
            phicon: *mut *mut c_void,
            piconid: *mut u32,
            n_icons: u32,
            flags: u32,
        ) -> u32;
        fn DestroyIcon(hicon: *mut c_void) -> i32;
        fn DrawIconEx(
            hdc: *mut c_void,
            x_left: i32,
            y_top: i32,
            h_icon: *mut c_void,
            cx_width: i32,
            cy_width: i32,
            istep_if_ani_cur: u32,
            hbr_flicker_free_draw: *mut c_void,
            di_flags: u32,
        ) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
        fn CreateDIBSection(
            hdc: *mut c_void,
            pbmi: *const BitmapInfo,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: *mut c_void,
            offset: u32,
        ) -> *mut c_void;
    }

    let wide: Vec<u16> = exe_path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut hicon: *mut c_void = null_mut();
    let mut icon_id: u32 = 0;

    let mut extracted = unsafe {
        PrivateExtractIconsW(
            wide.as_ptr(),
            0,
            EXTRACT_SIZE,
            EXTRACT_SIZE,
            &mut hicon,
            &mut icon_id,
            1,
            0,
        )
    };
    let mut render_size = EXTRACT_SIZE;
    if extracted == 0 || hicon.is_null() {
        extracted = unsafe {
            PrivateExtractIconsW(wide.as_ptr(), 0, 64, 64, &mut hicon, &mut icon_id, 1, 0)
        };
        render_size = 64;
    }
    if extracted == 0 || hicon.is_null() {
        extracted = unsafe { ExtractIconExW(wide.as_ptr(), 0, &mut hicon, null_mut(), 1) };
        render_size = 32;
    }
    if extracted == 0 || hicon.is_null() {
        return None;
    }

    let render_on_bg = |bg_byte: u8| -> Option<Vec<u8>> {
        unsafe {
            let hdc = CreateCompatibleDC(null_mut());
            if hdc.is_null() {
                return None;
            }
            let bmi = BitmapInfo {
                bmi_header: BitmapInfoHeader {
                    bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    bi_width: render_size,
                    bi_height: -render_size, // top-down
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels_per_meter: 0,
                    bi_y_pels_per_meter: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                bmi_colors: [0],
            };
            let mut bits: *mut c_void = null_mut();
            let hbm = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if hbm.is_null() || bits.is_null() {
                DeleteDC(hdc);
                return None;
            }
            let byte_len = (render_size * render_size * 4) as usize;
            let slice = std::slice::from_raw_parts_mut(bits as *mut u8, byte_len);
            if bg_byte == 0 {
                slice.fill(0);
            } else {
                for px in slice.chunks_exact_mut(4) {
                    px[0] = bg_byte;
                    px[1] = bg_byte;
                    px[2] = bg_byte;
                    px[3] = 0;
                }
            }
            let prev = SelectObject(hdc, hbm);
            let ok = DrawIconEx(
                hdc,
                0,
                0,
                hicon,
                render_size,
                render_size,
                0,
                null_mut(),
                DI_NORMAL,
            ) != 0;
            let out = if ok { Some(slice.to_vec()) } else { None };
            SelectObject(hdc, prev);
            DeleteObject(hbm);
            DeleteDC(hdc);
            out
        }
    };

    let on_black = render_on_bg(0);
    let has_alpha = on_black
        .as_ref()
        .is_some_and(|buf| buf.chunks_exact(4).any(|px| px[3] != 0));

    let rgba_hi = if has_alpha {
        let buf = on_black?;
        let mut out = vec![0u8; buf.len()];
        for (src, dst) in buf.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
            let a = src[3];
            if a == 0 {
                dst.copy_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            } else {
                let af = a as u32;
                dst[0] = ((src[2] as u32 * 255 + af / 2) / af).min(255) as u8;
                dst[1] = ((src[1] as u32 * 255 + af / 2) / af).min(255) as u8;
                dst[2] = ((src[0] as u32 * 255 + af / 2) / af).min(255) as u8;
                dst[3] = a;
            }
        }
        out
    } else {
        let black = on_black?;
        let white = render_on_bg(255)?;
        let mut out = vec![0u8; black.len()];
        for ((bpx, wpx), dst) in black
            .chunks_exact(4)
            .zip(white.chunks_exact(4))
            .zip(out.chunks_exact_mut(4))
        {
            let diff_b = wpx[0].saturating_sub(bpx[0]);
            let diff_g = wpx[1].saturating_sub(bpx[1]);
            let diff_r = wpx[2].saturating_sub(bpx[2]);
            let a = 255u8.saturating_sub(diff_b.max(diff_g).max(diff_r));
            if a == 0 {
                dst.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                let af = a as u32;
                dst[0] = ((bpx[2] as u32 * 255 + af / 2) / af).min(255) as u8;
                dst[1] = ((bpx[1] as u32 * 255 + af / 2) / af).min(255) as u8;
                dst[2] = ((bpx[0] as u32 * 255 + af / 2) / af).min(255) as u8;
                dst[3] = a;
            }
        }
        out
    };

    unsafe {
        DestroyIcon(hicon);
    }

    if rgba_hi.chunks_exact(4).all(|px| px[3] == 0) {
        return None;
    }

    let target_px = target_icon_physical_px(LOGICAL_SIZE);
    let src_u32 = render_size as u32;
    let final_rgba = downsample_rgba_area(&rgba_hi, src_u32, src_u32, target_px, target_px);
    Bitmap::from_rgba(target_px, target_px, final_rgba)
}

#[cfg(not(windows))]
pub fn extract_exe_icon_bitmap(_exe_path: &Path) -> Option<Bitmap> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_transparent_corners_and_opaque_center() {
        for size in [16u32, 64u32] {
            let buf = render_icon_rgba(size);
            assert_eq!(buf.len(), (size * size * 4) as usize);
            assert_eq!(buf[3], 0, "top-left corner should be transparent at {size}px");
            let mid = ((size / 2) * size + (size / 2)) as usize * 4;
            assert_eq!(buf[mid + 3], 255, "center should be opaque at {size}px");
        }
        let bmp = app_icon_bitmap(64);
        assert_eq!(bmp.size(), (64, 64));

        let down = downsample_rgba_area(&render_icon_rgba(128), 128, 128, 48, 48);
        assert_eq!(down.len(), 48 * 48 * 4);
        assert_eq!(down[3], 0);
        let center = (24 * 48 + 24) * 4;
        assert_eq!(down[center + 3], 255);
    }
}
