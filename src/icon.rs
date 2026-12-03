use cpui::Bitmap;

#[path = "icon_pixels.rs"]
mod icon_pixels;

pub use icon_pixels::render_icon_rgba;

pub fn app_icon_bitmap(size: u32) -> Bitmap {
    let rgba = render_icon_rgba(size);
    Bitmap::from_rgba(size, size, rgba).expect("valid icon RGBA buffer")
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
    }
}
