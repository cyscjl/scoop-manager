fn point_in_quad(p: (f32, f32), q: [(f32, f32); 4]) -> bool {
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let vx = b.0 - a.0;
        let vy = b.1 - a.1;
        let wx = p.0 - a.0;
        let wy = p.1 - a.1;
        if vx * wy - vy * wx < -1e-6 {
            return false;
        }
    }
    true
}

fn dist_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let vx = b.0 - a.0;
    let vy = b.1 - a.1;
    let wx = p.0 - a.0;
    let wy = p.1 - a.1;
    let len_sq = vx * vx + vy * vy;
    let t = if len_sq > 1e-8 {
        ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = p.0 - (a.0 + t * vx);
    let dy = p.1 - (a.1 + t * vy);
    (dx * dx + dy * dy).sqrt()
}

fn rounded_rect_sdf(nx: f32, ny: f32, half: f32, radius: f32) -> f32 {
    let qx = (nx - 0.5).abs() - (half - radius);
    let qy = (ny - 0.5).abs() - (half - radius);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

fn mix_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let k = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * k,
        a[1] + (b[1] - a[1]) * k,
        a[2] + (b[2] - a[2]) * k,
    ]
}

fn sample_icon(nx: f32, ny: f32, inv_px: f32) -> [f32; 4] {
    let half = 0.445;
    let corner_r = 0.215;
    let d_bg = rounded_rect_sdf(nx, ny, half, corner_r);
    if d_bg > 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // Cobalt-to-royal blue Winc-accent background gradient
    let grad_t = ((nx - 0.06) * 0.55 + (ny - 0.06) * 0.68).clamp(0.0, 1.0);
    let mut rgb = mix_rgb([92.0, 158.0, 250.0], [36.0, 97.0, 232.0], grad_t);

    // Subtle top specular glow
    let glow = (1.0 - ((nx - 0.35).hypot(ny - 0.12) / 0.55)).clamp(0.0, 1.0);
    rgb = mix_rgb(rgb, [145.0, 195.0, 255.0], glow * 0.22);

    // Subtle inner rim highlight near top border
    let rim_band = (inv_px * 1.35).max(0.016);
    if d_bg > -rim_band && ny < 0.65 {
        let strength = (1.0 - (ny - 0.05) / 0.60).clamp(0.0, 1.0) * 0.28;
        rgb = mix_rgb(rgb, [255.0, 255.0, 255.0], strength);
    }

    // Isometric 3D package box geometry
    let cx = 0.50;
    let cy = 0.515;
    let r = 0.305;
    let dx = 0.866_025_4 * r;
    let dy = 0.5 * r;

    // Soft shadow beneath cube
    let sh_y = ny - 0.032;
    let sp = (nx - cx, sh_y - cy);
    let sh_top = [(0.0, -r), (dx, -dy), (0.0, 0.0), (-dx, -dy)];
    let sh_left = [(-dx, -dy), (0.0, 0.0), (0.0, r), (-dx, dy)];
    let sh_right = [(0.0, 0.0), (dx, -dy), (dx, dy), (0.0, r)];
    if point_in_quad(sp, sh_top) || point_in_quad(sp, sh_left) || point_in_quad(sp, sh_right) {
        rgb = mix_rgb(rgb, [12.0, 25.0, 62.0], 0.28);
    }

    let p = (nx - cx, ny - cy);
    let top_face = [(0.0, -r), (dx, -dy), (0.0, 0.0), (-dx, -dy)];
    let left_face = [(-dx, -dy), (0.0, 0.0), (0.0, r), (-dx, dy)];
    let right_face = [(0.0, 0.0), (dx, -dy), (dx, dy), (0.0, r)];

    if point_in_quad(p, top_face) {
        rgb = [255.0, 255.0, 255.0];
        let tape_a = (-dx * 0.5, -r * 0.75);
        let tape_b = (dx * 0.5, -r * 0.25);
        if dist_to_segment(p, tape_a, tape_b) < 0.028 {
            rgb = [59.0, 124.0, 245.0];
        }
    } else if point_in_quad(p, left_face) {
        rgb = [219.0, 234.0, 254.0];
    } else if point_in_quad(p, right_face) {
        rgb = [149.0, 194.0, 252.0];
        let flap_a = (dx * 0.5, -r * 0.25);
        let flap_b = (dx * 0.5, r * 0.12);
        if dist_to_segment(p, flap_a, flap_b) < 0.028 {
            rgb = [45.0, 106.0, 232.0];
        }
    }

    [rgb[0], rgb[1], rgb[2], 255.0]
}

pub fn render_icon_rgba(size: u32) -> Vec<u8> {
    let n = size.max(1);
    let inv_size = 1.0 / n as f32;
    let sub = 4u32;
    let inv_sub = 1.0 / sub as f32;
    let total_samples = (sub * sub) as f32;

    let mut out = Vec::with_capacity((n * n * 4) as usize);

    for y in 0..n {
        for x in 0..n {
            let mut pr = 0.0f32;
            let mut pg = 0.0f32;
            let mut pb = 0.0f32;
            let mut pa = 0.0f32;

            for sy in 0..sub {
                for sx in 0..sub {
                    let nx = (x as f32 + (sx as f32 + 0.5) * inv_sub) * inv_size;
                    let ny = (y as f32 + (sy as f32 + 0.5) * inv_sub) * inv_size;
                    let [r, g, b, a] = sample_icon(nx, ny, inv_size);
                    let alpha = a / 255.0;
                    pr += r * alpha;
                    pg += g * alpha;
                    pb += b * alpha;
                    pa += alpha;
                }
            }

            if pa <= 1e-5 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let r = (pr / pa).round().clamp(0.0, 255.0) as u8;
                let g = (pg / pa).round().clamp(0.0, 255.0) as u8;
                let b = (pb / pa).round().clamp(0.0, 255.0) as u8;
                let a = ((pa / total_samples) * 255.0).round().clamp(0.0, 255.0) as u8;
                out.extend_from_slice(&[r, g, b, a]);
            }
        }
    }

    out
}
