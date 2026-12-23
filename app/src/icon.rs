//! Sidekick's icon, drawn here: the Jarvis core of the deck (a dark disc, a broken outer ring, a thin
//! inner ring and a glowing centre) in the colour of the mode. The tray and the windows' taskbar
//! buttons take it each time the mode changes, so the colour on the taskbar tells the mode as the
//! deck does. `icons/make_icon.py` draws the same core in cyan for the app's files.

use tauri::{image::Image, AppHandle, Manager};

/// The mode's colour, as `--mode` in ui/style.css.
pub fn colour(mode: &str) -> (u8, u8, u8) {
    match mode {
        "focus" => (0xb4, 0x8c, 0xff),
        "meeting" => (0x4f, 0xe3, 0xc1),
        "off" => (0x8f, 0xb0, 0xc4),
        "chill" => (0xff, 0x7a, 0xd9),
        "mix" => (0xa9, 0x9c, 0xff),
        _ => (0x4f, 0xd8, 0xff),
    }
}

fn smooth(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// One sample of the core at (x, y) in -1..1: straight (not premultiplied) RGBA, 0 to 1.
fn sample(x: f32, y: f32, (r, g, b): (f32, f32, f32), dashes: bool) -> [f32; 4] {
    let d = (x * x + y * y).sqrt();
    let mut px = [0.0f32; 4];
    let mut over = |c: [f32; 3], a: f32| {
        let a = a.clamp(0.0, 1.0);
        let out = a + px[3] * (1.0 - a);
        if out > 0.0 {
            for i in 0..3 {
                px[i] = (c[i] * a + px[i] * px[3] * (1.0 - a)) / out;
            }
        }
        px[3] = out;
    };
    let band = |lo: f32, hi: f32| smooth(lo - 0.025, lo, d) * (1.0 - smooth(hi, hi + 0.025, d));
    // The dark disc, with a faint rim in the mode's colour.
    over([0.02, 0.05, 0.07], 0.94 * (1.0 - smooth(0.96, 0.99, d)));
    over([r, g, b], 0.35 * band(0.90, 0.95));
    // The outer ring, broken into five arcs.
    let arcs = if dashes {
        let turn = (y.atan2(x) / std::f32::consts::TAU + 1.08).fract() * 5.0;
        let f = turn.fract();
        smooth(0.0, 0.04, f) * (1.0 - smooth(0.70, 0.74, f))
    } else {
        1.0
    };
    over([r, g, b], band(0.70, 0.82) * arcs);
    // The inner ring.
    over([r, g, b], 0.75 * band(0.50, 0.56));
    // The centre: white in the middle, the mode's colour towards its edge, and a glow around it.
    over([r, g, b], 0.45 * (1.0 - smooth(0.2, 0.48, d)));
    let mix = smooth(0.05, 0.32, d);
    over([1.0 + (r - 1.0) * mix, 1.0 + (g - 1.0) * mix, 1.0 + (b - 1.0) * mix], 1.0 - smooth(0.28, 0.36, d));
    px
}

/// The core as `size` × `size` RGBA pixels, 4 × 4 samples a pixel.
pub fn rgba(size: u32, colour: (u8, u8, u8)) -> Vec<u8> {
    let c = (colour.0 as f32 / 255.0, colour.1 as f32 / 255.0, colour.2 as f32 / 255.0);
    // Below 24 px the arcs would blur into a grey ring.
    let dashes = size >= 24;
    let n = 4;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..n {
                for sx in 0..n {
                    let x = ((px * n + sx) as f32 + 0.5) / (size * n) as f32 * 2.0 - 1.0;
                    let y = ((py * n + sy) as f32 + 0.5) / (size * n) as f32 * 2.0 - 1.0;
                    let s = sample(x, y, c, dashes);
                    // Average premultiplied, so the edges do not darken.
                    for i in 0..3 {
                        acc[i] += s[i] * s[3];
                    }
                    acc[3] += s[3];
                }
            }
            let a = acc[3] / (n * n) as f32;
            for i in 0..3 {
                let v = if acc[3] > 0.0 { acc[i] / acc[3] } else { 0.0 };
                out.push((v * 255.0).round() as u8);
            }
            out.push((a * 255.0).round() as u8);
        }
    }
    out
}

/// Gives the tray and every window the core in the mode's colour.
pub fn apply(handle: &AppHandle, mode: &str) {
    let colour = colour(mode);
    if let Some(tray) = handle.tray_by_id("main") {
        let _ = tray.set_icon(Some(Image::new_owned(rgba(32, colour), 32, 32)));
    }
    let big = Image::new_owned(rgba(64, colour), 64, 64);
    for window in handle.webview_windows().values() {
        let _ = window.set_icon(big.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::{colour, rgba};

    #[test]
    fn the_core_is_bright_in_the_middle_coloured_in_its_rings_and_clear_at_the_corners() {
        let size = 64;
        let px = rgba(size, colour("chill"));
        let at = |x: u32, y: u32| &px[((y * size + x) * 4) as usize..((y * size + x) * 4 + 4) as usize];
        assert_eq!(at(0, 0)[3], 0, "corner clear");
        let mid = at(32, 32);
        assert!(mid[0] > 240 && mid[1] > 240 && mid[2] > 240, "white centre: {mid:?}");
        // On the inner ring (radius ~0.53 → 17 px from the centre), to the right.
        let ring = at(32 + 17, 32);
        assert!(ring[0] > ring[1], "rose ring: {ring:?}");
        assert!(ring[3] > 200);
    }

    /// Writes icons/core-<mode>.png to look at: `cargo test write_icon_samples -- --ignored`.
    #[test]
    #[ignore = "writes files for a look"]
    fn write_icon_samples() {
        for mode in ["work", "focus", "chill", "mix", "meeting", "off"] {
            for size in [16u32, 32, 256] {
                let path = std::env::temp_dir().join(format!("sidekick-core-{mode}-{size}.png"));
                image_png(&path, size, &rgba(size, colour(mode)));
            }
        }
    }

    fn image_png(path: &std::path::Path, size: u32, px: &[u8]) {
        // A minimal PNG: one IDAT, stored (no compression).
        fn crc(data: &[u8]) -> u32 {
            let mut c = !0u32;
            for &b in data {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend((data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend(data);
            out.extend(&body);
            out.extend(crc(&body).to_be_bytes());
        }
        let mut raw = vec![];
        for row in px.chunks((size * 4) as usize) {
            raw.push(0);
            raw.extend(row);
        }
        let mut z = vec![0x78, 0x01];
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for (i, block) in raw.chunks(65_535).enumerate() {
            let last = (i + 1) * 65_535 >= raw.len();
            z.push(last as u8);
            z.extend((block.len() as u16).to_le_bytes());
            z.extend((!(block.len() as u16)).to_le_bytes());
            z.extend(block);
        }
        for &byte in &raw {
            a = (a + byte as u32) % 65_521;
            b = (b + a) % 65_521;
        }
        z.extend(((b << 16) | a).to_be_bytes());
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = size.to_be_bytes().to_vec();
        ihdr.extend(size.to_be_bytes());
        ihdr.extend([8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        std::fs::write(path, out).unwrap();
    }
}
