// Original 48 × 48 pixel art. Palette indices are editable; no external assets.
pub const PALETTE: [u32; 16] = [
    0xff00ff, 0x172333, 0x293b58, 0x405779, 0x6881a0, 0xf4cfaa, 0xdca280, 0xffdc82, 0xc58a48,
    0x8fe0c0, 0x4fa58e, 0x2d6d69, 0xe9f4dc, 0x53718a, 0xa5f3aa, 0xf5a390,
];
#[cfg(test)]
pub fn frame(blink: bool) -> [[u8; 48]; 48] {
    frame_for(blink, false)
}

pub fn paint_rect(p: &mut [[u8; 48]; 48], x: usize, y: usize, w: usize, h: usize, c: u8) {
    for row in p.iter_mut().skip(y).take(h) {
        for pixel in row.iter_mut().skip(x).take(w) {
            *pixel = c;
        }
    }
}

pub fn frame_for(blink: bool, listening: bool) -> [[u8; 48]; 48] {
    let mut p = [[0; 48]; 48];
    let mut rect = |x: usize, y: usize, w: usize, h: usize, c: u8| {
        paint_rect(&mut p, x, y, w, h, c);
    };
    // Boots, work trousers, jacket and sleeves.
    rect(16, 39, 7, 6, 1);
    rect(26, 39, 7, 6, 1);
    rect(14, 44, 10, 3, 1);
    rect(26, 44, 10, 3, 1);
    rect(17, 38, 5, 5, 13);
    rect(27, 38, 5, 5, 13);
    rect(15, 29, 19, 12, 1);
    rect(16, 29, 17, 10, 10);
    rect(17, 30, 15, 7, 9);
    rect(23, 29, 3, 10, 12);
    rect(14, 31, 4, 9, 11);
    rect(31, 31, 4, 9, 11);
    rect(13, 37, 4, 4, 5);
    rect(32, 37, 4, 4, 5);
    rect(18, 33, 3, 3, 11);
    rect(28, 33, 3, 3, 11);
    // Asymmetric blue bob, face and warm round lenses.
    rect(16, 7, 17, 3, 1);
    rect(12, 10, 25, 17, 1);
    rect(10, 14, 5, 17, 1);
    rect(33, 15, 5, 15, 1);
    rect(14, 10, 20, 5, 2);
    rect(12, 15, 24, 12, 2);
    rect(11, 21, 4, 8, 3);
    rect(34, 18, 3, 10, 3);
    rect(16, 15, 17, 14, 5);
    rect(18, 28, 13, 2, 6);
    rect(16, 24, 3, 3, 15);
    rect(30, 24, 3, 3, 15);
    rect(15, 12, 8, 8, 2);
    rect(21, 12, 5, 5, 2);
    rect(26, 12, 8, 3, 2);
    rect(14, 13, 5, 4, 3);
    rect(16, 11, 10, 2, 3);
    rect(17, 19, 7, 7, 8);
    rect(27, 19, 7, 7, 8);
    rect(16, 20, 9, 5, 8);
    rect(26, 20, 9, 5, 8);
    rect(18, 20, 5, 5, 7);
    rect(28, 20, 5, 5, 7);
    rect(24, 21, 3, 1, 1);
    rect(19, 21, 2, 3, 1);
    rect(29, 21, 2, 3, 1);
    rect(18, 20, 2, 1, 12);
    rect(28, 20, 2, 1, 12);
    rect(24, 27, 3, 1, 1);
    rect(32, 11, 2, 8, 3);
    // Two-leaf hairpin.
    rect(33, 7, 2, 7, 11);
    rect(29, 5, 4, 3, 14);
    rect(30, 8, 4, 2, 9);
    rect(35, 4, 4, 3, 14);
    rect(34, 7, 3, 3, 9);
    if blink && !listening {
        for row in p.iter_mut().skip(21).take(3) {
            for x in [19, 20, 29, 30] {
                row[x] = 7;
            }
        }
        for x in [18, 19, 20, 21, 28, 29, 30, 31] {
            p[23][x] = 1;
        }
    }
    if listening {
        // Perk hairpin leaves and show a crisp listening indicator badge.
        paint_rect(&mut p, 29, 5, 4, 3, 12);
        paint_rect(&mut p, 35, 4, 4, 3, 12);
        paint_rect(&mut p, 40, 4, 5, 5, 1);
        paint_rect(&mut p, 41, 5, 3, 3, 14);
        p[6][42] = 12;
    }
    p
}

pub fn frame_for_status(
    blink: bool,
    listening: bool,
    talking: bool,
    muted: bool,
) -> [[u8; 48]; 48] {
    let mut p = frame_for(blink, listening);
    if talking && !listening {
        // Open mouth slightly and show active warm speech dot.
        paint_rect(&mut p, 24, 27, 3, 2, 1);
        p[27][25] = 14;
        paint_rect(&mut p, 40, 4, 5, 5, 1);
        paint_rect(&mut p, 41, 5, 3, 3, 12);
    }
    if muted && !listening {
        // Small muted bar indicator in top-right badge.
        paint_rect(&mut p, 40, 4, 5, 5, 1);
        paint_rect(&mut p, 41, 6, 3, 1, 14);
    }
    p
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_frames_are_bounded_and_blink_only_changes_eyes() {
        let a = frame(false);
        let b = frame(true);
        let c = frame_for(false, true);
        assert!(a.iter().flatten().all(|i| (*i as usize) < PALETTE.len()));
        assert!(c.iter().flatten().all(|i| (*i as usize) < PALETTE.len()));
        for y in 0..48 {
            for x in 0..48 {
                if a[y][x] != b[y][x] {
                    assert!((21..24).contains(&y));
                    assert!((18..32).contains(&x));
                }
            }
        }
        assert_ne!(a, c);
    }
}
