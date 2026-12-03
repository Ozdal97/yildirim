//! Uygulama ikonunu (1024×1024 PNG) üretir: koyu yuvarlatılmış kare üzerinde şimşek.
//!
//! `cargo run --example make_icon -- assets/icon.png`

use image::{Rgba, RgbaImage};

const SIZE: u32 = 1024;
const SAMPLES: u32 = 4;

fn inside_rounded_rect(x: f32, y: f32, margin: f32, radius: f32) -> bool {
    let (min, max) = (margin, SIZE as f32 - margin);
    if x < min || x > max || y < min || y > max {
        return false;
    }
    let cx = x.clamp(min + radius, max - radius);
    let cy = y.clamp(min + radius, max - radius);
    (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
}

fn inside_polygon(x: f32, y: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn main() {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "assets/icon.png".into());
    // 24 birimlik ızgarada şimşek, 1024 piksele ölçeklenir.
    let bolt: Vec<(f32, f32)> = [
        (13.5, 1.5),
        (3.5, 13.5),
        (11.0, 13.5),
        (9.5, 22.5),
        (20.5, 9.5),
        (13.0, 9.5),
        (13.5, 1.5),
    ]
    .iter()
    .map(|(x, y)| (x / 24.0 * 640.0 + 192.0, y / 24.0 * 640.0 + 192.0))
    .collect();
    let bg_top = [0.17, 0.18, 0.20];
    let bg_bottom = [0.09, 0.10, 0.11];
    let bolt_top = [1.0, 0.86, 0.25];
    let bolt_bottom = [1.0, 0.56, 0.10];

    let mut img = RgbaImage::new(SIZE, SIZE);
    for py in 0..SIZE {
        for px in 0..SIZE {
            let (mut r, mut g, mut b, mut a) = (0.0, 0.0, 0.0, 0.0);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = px as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    if !inside_rounded_rect(x, y, 80.0, 190.0) {
                        continue;
                    }
                    let t = y / SIZE as f32;
                    let c = if inside_polygon(x, y, &bolt) {
                        mix(bolt_top, bolt_bottom, t)
                    } else {
                        mix(bg_top, bg_bottom, t)
                    };
                    r += c[0];
                    g += c[1];
                    b += c[2];
                    a += 1.0;
                }
            }
            if a > 0.0 {
                let n = (SAMPLES * SAMPLES) as f32;
                img.put_pixel(
                    px,
                    py,
                    Rgba([
                        (r / a * 255.0) as u8,
                        (g / a * 255.0) as u8,
                        (b / a * 255.0) as u8,
                        (a / n * 255.0) as u8,
                    ]),
                );
            }
        }
    }
    img.save(&out).expect("ikon kaydedilemedi");
    println!("{out}");
}
