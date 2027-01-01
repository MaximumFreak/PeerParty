//! PeerParty's icon: three coloured nodes joined in a triangle on a dark rounded tile,
//! with confetti (a party of peers), drawn at any size. The window uses it, and
//! `crates/app/app/build.rs` draws the exe's `.ico` from it via `peerparty_protocol::icon_art`,
//! so the two always match.
//!
//! Small sizes are drawn simpler, so they stay clean rather than blurred: below 48
//! pixels the confetti goes, at 32 and below the nodes spread out, and at 24 and below
//! the gaps round the nodes go too.

type Rgb = [f32; 3];

const TILE_R: f32 = 14.0;
const TILE_MAX: f32 = 64.0 - TILE_R;
const TILE_R_SQ: f32 = TILE_R * TILE_R;

const BG_START: Rgb = [0x11 as f32, 0x1a as f32, 0x33 as f32];
const BG_END: Rgb = [0x23 as f32, 0x1a as f32, 0x44 as f32];
const WHITE: Rgb = [0xff as f32, 0xff as f32, 0xff as f32];
const LINK_COLOR: Rgb = [0xd8 as f32, 0xe0 as f32, 0xff as f32];
const NODE_COLORS: [Rgb; 3] = [
    [0x4f as f32, 0xe0 as f32, 0xff as f32],
    [0xff as f32, 0x5c as f32, 0xa8 as f32],
    [0xff as f32, 0xd2 as f32, 0x3f as f32],
];
const CONFETTI: [((f32, f32), f32, Rgb); 5] = [
    (
        (10.5, 49.0),
        2.2 * 2.2,
        [0xff as f32, 0x5c as f32, 0xa8 as f32],
    ),
    (
        (53.5, 50.0),
        2.2 * 2.2,
        [0x4f as f32, 0xe0 as f32, 0xff as f32],
    ),
    (
        (51.0, 9.5),
        1.8 * 1.8,
        [0xff as f32, 0xd2 as f32, 0x3f as f32],
    ),
    (
        (12.0, 11.0),
        1.6 * 1.6,
        [0x9a as f32, 0x7b as f32, 0xff as f32],
    ),
    (
        (32.0, 10.0),
        1.5 * 1.5,
        [0x4f as f32, 0xe0 as f32, 0xff as f32],
    ),
];

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[derive(Clone, Copy)]
struct Seg {
    ax: f32,
    ay: f32,
    dx: f32,
    dy: f32,
    inv_len2: f32,
}

fn make_seg(a: (f32, f32), b: (f32, f32)) -> Seg {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    Seg {
        ax: a.0,
        ay: a.1,
        dx,
        dy,
        inv_len2: 1.0 / (dx * dx + dy * dy),
    }
}

/// How much detail a size gets.
#[derive(Clone, Copy)]
struct Detail {
    /// The nodes' centres: spread wider at small sizes, so the links between them show.
    at: [(f32, f32); 3],
    node: f32,
    gap: f32,
    link: f32,
    confetti: bool,
}

fn detail(n: usize) -> Detail {
    match n {
        0..=24 => Detail {
            at: [(15.0, 21.0), (49.0, 21.0), (32.0, 49.0)],
            node: 7.5,
            gap: 0.0,
            link: 3.0,
            confetti: false,
        },
        25..=32 => Detail {
            at: [(17.0, 23.0), (47.0, 23.0), (32.0, 47.0)],
            node: 7.0,
            gap: 1.5,
            link: 2.6,
            confetti: false,
        },
        _ => Detail {
            at: [(19.0, 24.0), (45.0, 24.0), (32.0, 46.0)],
            node: 6.5,
            gap: 1.5,
            link: 2.2,
            confetti: n >= 48,
        },
    }
}

/// Precomputed y-dependent terms shared across all `sx` samples in a subpixel row.
struct RowTerms {
    fy: f32,
    tile_dy2: f32,
    node_dy2: [f32; 3],
    seg_ay_dy: [f32; 3],
    seg_proj_y: [f32; 3],
    confetti_dy2: [f32; 5],
}

/// The icon as RGBA pixels, `n` by `n`. Drawn on a 64-unit grid and sampled 4x4 per
/// pixel, so edges stay smooth from 16 to 256 pixels.
pub fn icon_rgba(n: usize) -> Vec<u8> {
    const S: usize = 4;
    const INV_S: f32 = 1.0 / S as f32;
    const K: f32 = (S * S) as f32;
    if n == 0 {
        return Vec::new();
    }
    let d = detail(n);
    let node_sq = d.node * d.node;
    let gap_r = d.node + d.gap;
    let gap_sq = gap_r * gap_r;
    let link_sq = d.link * d.link;
    let inv_node = 1.0 / d.node;
    let segs = [
        make_seg(d.at[0], d.at[1]),
        make_seg(d.at[1], d.at[2]),
        make_seg(d.at[2], d.at[0]),
    ];
    let unit = 64.0 / n as f32;
    let mut rgba = vec![0u8; n * n * 4];
    for y in 0..n {
        let y_base = y as f32;
        let rows: [RowTerms; S] = std::array::from_fn(|sy| {
            let fy = (y_base + (sy as f32 + 0.5) * INV_S) * unit;
            let cy = fy.clamp(TILE_R, TILE_MAX);
            let tile_dy = fy - cy;
            RowTerms {
                fy,
                tile_dy2: tile_dy * tile_dy,
                node_dy2: [
                    (fy - d.at[0].1) * (fy - d.at[0].1),
                    (fy - d.at[1].1) * (fy - d.at[1].1),
                    (fy - d.at[2].1) * (fy - d.at[2].1),
                ],
                seg_ay_dy: [fy - segs[0].ay, fy - segs[1].ay, fy - segs[2].ay],
                seg_proj_y: [
                    (fy - segs[0].ay) * segs[0].dy,
                    (fy - segs[1].ay) * segs[1].dy,
                    (fy - segs[2].ay) * segs[2].dy,
                ],
                confetti_dy2: [
                    (fy - CONFETTI[0].0.1) * (fy - CONFETTI[0].0.1),
                    (fy - CONFETTI[1].0.1) * (fy - CONFETTI[1].0.1),
                    (fy - CONFETTI[2].0.1) * (fy - CONFETTI[2].0.1),
                    (fy - CONFETTI[3].0.1) * (fy - CONFETTI[3].0.1),
                    (fy - CONFETTI[4].0.1) * (fy - CONFETTI[4].0.1),
                ],
            }
        });
        for x in 0..n {
            let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            let x_base = x as f32;
            for row in &rows {
                for sx in 0..S {
                    let fx = (x_base + (sx as f32 + 0.5) * INV_S) * unit;
                    if let Some(c) =
                        sample(fx, row, &d, &segs, (node_sq, gap_sq, link_sq, inv_node))
                    {
                        r += c[0];
                        g += c[1];
                        b += c[2];
                        a += 1.0;
                    }
                }
            }
            if a > 0.0 {
                let i = (y * n + x) * 4;
                if let Some(dst) = rgba.get_mut(i..i + 4) {
                    dst.copy_from_slice(&[
                        (r / a).round() as u8,
                        (g / a).round() as u8,
                        (b / a).round() as u8,
                        (255.0 * a / K).round() as u8,
                    ]);
                }
            }
        }
    }
    rgba
}

/// The colour at a point of the 64-unit design, `None` outside the tile.
fn sample(
    x: f32,
    row: &RowTerms,
    d: &Detail,
    segs: &[Seg; 3],
    (node_sq, gap_sq, link_sq, inv_node): (f32, f32, f32, f32),
) -> Option<Rgb> {
    let cx = x.clamp(TILE_R, TILE_MAX);
    let tile_dx = x - cx;
    if tile_dx * tile_dx + row.tile_dy2 > TILE_R_SQ {
        return None;
    }
    // The tile: deep navy to deep violet, top left to bottom right.
    let bg = mix(BG_START, BG_END, (x + row.fy) * (1.0 / 128.0));
    for ((&at, &dy2), &col) in d.at.iter().zip(&row.node_dy2).zip(&NODE_COLORS) {
        let nx = x - at.0;
        let d2 = nx * nx + dy2;
        if d2 <= node_sq {
            // A soft highlight in the middle.
            let dn = d2.sqrt();
            return Some(mix(col, WHITE, (1.0 - dn * inv_node) * 0.35));
        }
        if d2 <= gap_sq {
            return Some(bg);
        }
    }
    for ((s, &proj_y), &ay_dy) in segs.iter().zip(&row.seg_proj_y).zip(&row.seg_ay_dy) {
        let pax = x - s.ax;
        let t = ((pax * s.dx + proj_y) * s.inv_len2).clamp(0.0, 1.0);
        let ex = pax - t * s.dx;
        let ey = ay_dy - t * s.dy;
        if ex * ex + ey * ey <= link_sq {
            return Some(LINK_COLOR);
        }
    }
    if d.confetti {
        for (&(c, rad_sq, col), &dy2) in CONFETTI.iter().zip(&row.confetti_dy2) {
            let dx = x - c.0;
            if dx * dx + dy2 <= rad_sq {
                return Some(col);
            }
        }
    }
    Some(bg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The icon fills its tile and leaves the corners clear at every size the exe has.
    #[test]
    fn draws_at_every_size() {
        let sizes: &[usize] = if cfg!(miri) {
            &[16, 32]
        } else {
            &[16, 20, 24, 32, 40, 48, 64, 128, 256]
        };
        for &n in sizes {
            let px = icon_rgba(n);
            assert_eq!(px.len(), n * n * 4);
            assert_eq!(px[3], 0, "{n}: corner");
            let edge = (n / 2 * n + 1) * 4;
            assert_eq!(px[edge + 3], 255, "{n}: edge");
            let center = (n / 2 * n + n / 2) * 4;
            assert_eq!(px[center + 3], 255, "{n}: center");
        }
    }

    #[test]
    fn handles_tiny_sizes() {
        assert!(icon_rgba(0).is_empty());
        let one = icon_rgba(1);
        assert_eq!(one.len(), 4);
    }
}
