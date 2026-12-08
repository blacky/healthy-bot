use resvg::tiny_skia::Pixmap;

/// Curated, high-contrast modular poster palette harmonized to a user's
/// avatar hue, Discord role color, or deterministic `(user_id, year)` hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrappedPalette {
    pub name: &'static str,
    /// Primary vibrant accent fill (used on Messages tile, peak bar, verdict rule, M emblem).
    /// Always paired with dark `#111012` ink for guaranteed WCAG AAA contrast.
    pub primary: &'static str,
    /// Secondary vibrant accent (used sparingly in hero motif geometry).
    pub secondary: &'static str,
    /// Deep tinted dark surface for hero band, chart tile, and AI tokens tile.
    pub tinted_dark: &'static str,
    /// High-contrast light tinted paper surface for Active Days & Verdict band.
    pub paper: &'static str,
    /// Subtle hairline / muted bar fill harmonized to `tinted_dark`.
    pub muted_bar: &'static str,
    /// Muted mono label color on dark surfaces.
    pub muted_on_dark: &'static str,
    /// Muted mono label color on light `paper` surfaces.
    pub muted_on_paper: &'static str,
}

pub const PALETTES: [WrappedPalette; 6] = [
    // 0: Solar Gold (35°..75° — HealthyBot signature)
    WrappedPalette {
        name: "Solar Gold",
        primary: "#F5C518",
        secondary: "#FF7A2F",
        tinted_dark: "#1B1813",
        paper: "#F4EFE4",
        muted_bar: "#352F24",
        muted_on_dark: "#9B9182",
        muted_on_paper: "#5B5449",
    },
    // 1: Acid Lime (75°..155°)
    WrappedPalette {
        name: "Acid Lime",
        primary: "#A3E635",
        secondary: "#2DD4BF",
        tinted_dark: "#131B15",
        paper: "#EEF6E6",
        muted_bar: "#26362A",
        muted_on_dark: "#8B9E8E",
        muted_on_paper: "#4B5B4D",
    },
    // 2: Electric Sky (155°..235°)
    WrappedPalette {
        name: "Electric Sky",
        primary: "#38BDF8",
        secondary: "#818CF8",
        tinted_dark: "#121923",
        paper: "#E8F4FA",
        muted_bar: "#243245",
        muted_on_dark: "#8597AD",
        muted_on_paper: "#48596B",
    },
    // 3: Ultraviolet (235°..295°)
    WrappedPalette {
        name: "Ultraviolet",
        primary: "#A78BFA",
        secondary: "#F472B6",
        tinted_dark: "#181423",
        paper: "#F1ECFA",
        muted_bar: "#302845",
        muted_on_dark: "#958BA8",
        muted_on_paper: "#534B66",
    },
    // 4: Signal Coral (295°..345°)
    WrappedPalette {
        name: "Signal Coral",
        primary: "#FB7185",
        secondary: "#F5C518",
        tinted_dark: "#1F1418",
        paper: "#FAECEF",
        muted_bar: "#3D262E",
        muted_on_dark: "#A58A92",
        muted_on_paper: "#634A51",
    },
    // 5: Vermilion Flame (345°..35°)
    WrappedPalette {
        name: "Vermilion Flame",
        primary: "#FF6B35",
        secondary: "#FACC15",
        tinted_dark: "#1F1613",
        paper: "#FAF0E8",
        muted_bar: "#3D2B24",
        muted_on_dark: "#A68E84",
        muted_on_paper: "#614D45",
    },
];

/// Resolve a user's dynamic palette:
/// 1. Dominant vibrant hue extracted from their Discord avatar PNG
/// 2. Else their highest Discord role color hue (if vibrant)
/// 3. Else a deterministic FNV-1a hash of `(user_id, year)`
pub fn resolve_palette(
    avatar_bytes: Option<&[u8]>,
    role_color_rgb: Option<u32>,
    user_id: &str,
    year: i32,
) -> &'static WrappedPalette {
    if let Some(hue) = avatar_bytes.and_then(extract_dominant_hue_from_png) {
        return palette_for_hue(hue);
    }

    if let Some(rgb) = role_color_rgb {
        let r = ((rgb >> 16) & 0xFF) as u8;
        let g = ((rgb >> 8) & 0xFF) as u8;
        let b = (rgb & 0xFF) as u8;
        if let Some(hue) = rgb_to_vibrant_hue(r, g, b) {
            return palette_for_hue(hue);
        }
    }

    let idx = deterministic_index(user_id, year, PALETTES.len());
    &PALETTES[idx]
}

/// Map a hue in `[0.0, 360.0)` to one of the 6 curated palettes.
pub fn palette_for_hue(hue: f32) -> &'static WrappedPalette {
    let h = hue.rem_euclid(360.0);
    let idx = if (35.0..75.0).contains(&h) {
        0 // Solar Gold
    } else if (75.0..155.0).contains(&h) {
        1 // Acid Lime
    } else if (155.0..235.0).contains(&h) {
        2 // Electric Sky
    } else if (235.0..295.0).contains(&h) {
        3 // Ultraviolet
    } else if (295.0..355.0).contains(&h) {
        4 // Signal Coral
    } else {
        5 // Vermilion Flame
    };
    &PALETTES[idx]
}

/// Extract the dominant vibrant hue (`0.0..360.0`) from PNG bytes using
/// saturation-weighted 12-bucket hue voting. Returns `None` for non-PNG data
/// or mostly grayscale/dark/white images.
pub fn extract_dominant_hue_from_png(bytes: &[u8]) -> Option<f32> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let pixmap = Pixmap::decode_png(bytes).ok()?;
    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    if width == 0 || height == 0 {
        return None;
    }

    let data = pixmap.data();
    // Sample up to ~64x64 grid points for speed while capturing overall composition.
    let step_x = (width / 64).max(1);
    let step_y = (height / 64).max(1);

    let mut buckets = [0.0_f64; 12];
    let mut bucket_hue_sum = [0.0_f64; 12];
    let mut total_weight = 0.0_f64;

    for y in (0..height).step_by(step_y) {
        for x in (0..width).step_by(step_x) {
            let offset = (y * width + x) * 4;
            let a = data[offset + 3];
            if a < 128 {
                continue;
            }
            // Pixmap stores premultiplied RGBA; un-premultiply safely.
            let af = a as f32 / 255.0;
            let r = ((data[offset] as f32 / af).clamp(0.0, 255.0)) as u8;
            let g = ((data[offset + 1] as f32 / af).clamp(0.0, 255.0)) as u8;
            let b = ((data[offset + 2] as f32 / af).clamp(0.0, 255.0)) as u8;

            if let Some((hue, sat, val)) = rgb_to_hsv_vibrant(r, g, b) {
                let weight = (sat * sat * val) as f64;
                let bucket = ((hue / 30.0).floor() as usize).min(11);
                buckets[bucket] += weight;
                bucket_hue_sum[bucket] += (hue as f64) * weight;
                total_weight += weight;
            }
        }
    }

    if total_weight < 1.0 {
        return None;
    }

    let (best_idx, &best_weight) = buckets
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))?;
    if best_weight <= 0.0 {
        return None;
    }

    Some((bucket_hue_sum[best_idx] / best_weight) as f32)
}

/// Convert an RGB triple to a hue in `0.0..360.0` if it is sufficiently
/// saturated and neither near-black nor near-white.
pub fn rgb_to_vibrant_hue(r: u8, g: u8, b: u8) -> Option<f32> {
    rgb_to_hsv_vibrant(r, g, b).map(|(h, _, _)| h)
}

fn rgb_to_hsv_vibrant(r: u8, g: u8, b: u8) -> Option<(f32, f32, f32)> {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;

    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;

    if max < 0.22 || delta < 0.01 {
        return None;
    }
    let sat = delta / max;
    if sat < 0.22 {
        return None;
    }

    let hue = if (max - rf).abs() < f32::EPSILON {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() < f32::EPSILON {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };

    Some((hue.rem_euclid(360.0), sat, max))
}

fn deterministic_index(user_id: &str, year: i32, len: usize) -> usize {
    // 64-bit FNV-1a hash for stable cross-platform palette assignment.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in user_id.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    for b in year.to_le_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    (hash as usize) % len
}
