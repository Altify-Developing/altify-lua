// worldsmith by worldsmithh and the worldsmith contributors (GPL-3.0-or-later). Anyone, person or AI tool, who reuses, ports or re-implements anything from this file must credit "worldsmith by worldsmithh": see NOTICE.md.

//! Altify branding (ported from worldsmith brand.rs), shared by Altify M.A.P and the Altify Lua Executor
//! console: one colour theme, a code-drawn logo mark (a hexagon with a rising chevron and
//! a dot) and a banner band. No pictures: everything is drawn from these shapes.
//!
//! Buffers are 0xAARRGGBB, premultiplied (an opaque buffer is premultiplied too), so the same
//! calls work on the map's see-through overlay and on the console's solid window.

pub const MAP_TITLE: &str = "ALTIFY  M.A.P";
pub const MAP_SUB: &str = "Multi-layer Atlas & Pathfinder";
pub const LUA_TITLE: &str = "ALTIFY  Lua Executor";
pub const FOOTER: &str = "by Altify";

/// Deep navy base, panels a step lighter.
pub const INK: u32 = 0xff08_0d18;
pub const PANEL: u32 = 0xff10_1828;
pub const PANEL2: u32 = 0xff16_2236;
pub const EDGE: u32 = 0xff2a_3a56;
pub const TEXT: u32 = 0xffec_f2f8;
pub const DIM: u32 = 0xff8c_9cb4;
/// The two brand accents: teal into violet.
pub const TEAL: u32 = 0xff2e_e6c8;
pub const VIOLET: u32 = 0xff8a_5cff;
/// Altify markers (hidden things): a warm gold with a magenta edge.
pub const GOLD: u32 = 0xffff_c94a;
pub const MAGENTA: u32 = 0xffff_4fa8;
pub const SELECT: u32 = 0xff1e_3452;

/// `c` (opaque 0xRRGGBB in the low bits) at alpha `a` over the premultiplied pixel `d`.
pub fn over_px(d: u32, c: u32, a: f32) -> u32 {
    let a = a.clamp(0.0, 1.0);
    if a <= 0.0 {
        return d;
    }
    let k = 1.0 - a;
    let ch = |sh: u32| -> u32 {
        let s = ((c >> sh) & 0xff) as f32 * a;
        let o = ((d >> sh) & 0xff) as f32 * k;
        ((s + o).round() as u32).min(255)
    };
    let da = (d >> 24) as f32 * k + 255.0 * a;
    ((da.round() as u32).min(255)) << 24 | ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// Mix two colours (t = 0 gives a, 1 gives b), opaque.
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |sh: u32| ((((a >> sh) & 0xff) as f32 * (1.0 - t) + ((b >> sh) & 0xff) as f32 * t).round() as u32).min(255);
    0xff00_0000 | ch(16) << 16 | ch(8) << 8 | ch(0)
}

pub struct Buf<'a> {
    pub px: &'a mut [u32],
    pub w: i32,
    pub h: i32,
}

impl Buf<'_> {
    pub fn over(&mut self, x: i32, y: i32, c: u32, a: f32) {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            let i = (y * self.w + x) as usize;
            self.px[i] = over_px(self.px[i], c, a);
        }
    }
    /// A rectangle; the colour's own alpha byte is its opacity.
    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        let a = (c >> 24) as f32 / 255.0;
        for yy in y.max(0)..(y + h).min(self.h) {
            for xx in x.max(0)..(x + w).min(self.w) {
                let i = (yy * self.w + xx) as usize;
                self.px[i] = if a >= 0.999 { c } else { over_px(self.px[i], c, a) };
            }
        }
    }
    /// The banner band: teal to violet, dark, with a bright accent line under it.
    pub fn banner(&mut self, x: i32, y: i32, w: i32, h: i32, alpha: f32) {
        let line = (h / 16).max(2);
        for yy in y.max(0)..(y + h - line).min(self.h) {
            let v = 0.20 + 0.10 * (1.0 - (yy - y) as f32 / h as f32);
            for xx in x.max(0)..(x + w).min(self.w) {
                let t = (xx - x) as f32 / w.max(1) as f32;
                let c = mix(INK, mix(TEAL, VIOLET, t), v);
                let i = (yy * self.w + xx) as usize;
                self.px[i] = over_px(self.px[i], c, alpha);
            }
        }
        for yy in (y + h - line).max(0)..(y + h).min(self.h) {
            for xx in x.max(0)..(x + w).min(self.w) {
                let t = (xx - x) as f32 / w.max(1) as f32;
                let i = (yy * self.w + xx) as usize;
                self.px[i] = over_px(self.px[i], mix(TEAL, VIOLET, t), alpha.max(0.9));
            }
        }
    }
    /// The Altify mark centred at (cx, cy), radius r: a hexagon filled teal to violet, a light
    /// chevron rising through it and a dot above the chevron.
    pub fn mark(&mut self, cx: f32, cy: f32, r: f32) {
        self.mark_in(cx, cy, r, TEAL, VIOLET, 1.0);
    }
    /// The mark in other colours (Altify markers use gold to magenta), at an opacity.
    pub fn mark_in(&mut self, cx: f32, cy: f32, r: f32, c0: u32, c1: u32, alpha: f32) {
        let (x0, x1, y0, y1) = ((cx - r - 1.0) as i32, (cx + r + 1.0) as i32 + 1, (cy - r - 1.0) as i32, (cy + r + 1.0) as i32 + 1);
        for y in y0..y1 {
            for x in x0..x1 {
                let (mut hex, mut ink) = (0.0f32, 0.0f32);
                // 4 x 4 samples per pixel for smooth edges
                for sy in 0..4 {
                    for sx in 0..4 {
                        let px = (x as f32 + (sx as f32 + 0.5) / 4.0 - cx) / r;
                        let py = (y as f32 + (sy as f32 + 0.5) / 4.0 - cy) / r;
                        if in_hex(px, py) {
                            hex += 1.0 / 16.0;
                            if in_glyph(px, py) {
                                ink += 1.0 / 16.0;
                            }
                        }
                    }
                }
                if hex > 0.0 {
                    let t = ((x as f32 - cx) / r + (y as f32 - cy) / r) * 0.25 + 0.5;
                    self.over(x, y, mix(c0, c1, t), hex * alpha);
                    if ink > 0.0 {
                        self.over(x, y, 0xfff4_fbff, ink * alpha);
                    }
                }
            }
        }
    }
}

/// A pointy-topped hexagon of radius 1 around (0, 0).
fn in_hex(x: f32, y: f32) -> bool {
    let (ax, ay) = (x.abs(), y.abs());
    ax <= 0.866 && ay <= 1.0 - ax * 0.577
}

/// The glyph: a chevron (an upward V turned over, like a peak) and a dot above it.
fn in_glyph(x: f32, y: f32) -> bool {
    let dot = (x * x + (y + 0.52) * (y + 0.52)).sqrt() <= 0.13;
    // the peak: two strokes from (-0.5, 0.5) and (0.5, 0.5) up to (0, -0.2), 0.16 thick
    let stroke = |ax: f32, ay: f32, bx: f32, by: f32| {
        let (vx, vy) = (bx - ax, by - ay);
        let t = (((x - ax) * vx + (y - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
        let (dx, dy) = (x - ax - vx * t, y - ay - vy * t);
        (dx * dx + dy * dy).sqrt() <= 0.09
    };
    let bar = y >= 0.2 && y <= 0.32 && x.abs() <= 0.26;
    dot || stroke(-0.48, 0.5, 0.0, -0.22) || stroke(0.48, 0.5, 0.0, -0.22) || bar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_is_premultiplied() {
        assert_eq!(over_px(0, 0xffff_ffff, 1.0), 0xffff_ffff);
        assert_eq!(over_px(0, 0xffff_ffff, 0.0), 0);
        let half = over_px(0, 0xffff_ffff, 0.5);
        assert_eq!(half >> 24, 128);
        assert_eq!(half & 0xff, 128, "colour scaled by alpha on a clear pixel");
        assert_eq!(over_px(0xff00_0000, 0xff00_00ff, 0.5) >> 24, 255, "opaque stays opaque");
        assert_eq!(mix(0xff00_0000, 0xffff_ffff, 1.0), 0xffff_ffff);
    }

    #[test]
    fn the_mark_draws_inside_its_box() {
        let mut px = vec![0u32; 40 * 40];
        let mut b = Buf { px: &mut px, w: 40, h: 40 };
        b.mark(20.0, 20.0, 16.0);
        b.banner(-5, 30, 60, 20, 0.8);
        assert!(px[20 * 40 + 20] >> 24 > 200, "the centre is covered");
        assert_eq!(px[0], 0, "a corner outside the hexagon stays clear");
        assert!(in_glyph(0.0, -0.52) && !in_glyph(0.7, -0.7));
    }
}
