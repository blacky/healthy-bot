use super::palette::{resolve_palette, WrappedPalette};
use super::{format_compact, format_number, WrappedCardInput, MONTH_NAMES_SHORT};
use base64::Engine as _;
use resvg::tiny_skia;
use resvg::usvg;
use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};

/// True 9:16 story/poster dimensions.
pub const CARD_WIDTH: u32 = 900;
pub const CARD_HEIGHT: u32 = 1600;

// Bundled OFL fonts (IBM Plex Sans Regular/Medium/SemiBold/Bold, Instrument Serif, IBM Plex Mono).
const FONT_PLEX_SANS_REGULAR: &[u8] = include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf");
const FONT_PLEX_SANS_MEDIUM: &[u8] = include_bytes!("../../assets/fonts/IBMPlexSans-Medium.ttf");
const FONT_PLEX_SANS_SEMIBOLD: &[u8] =
    include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf");
const FONT_PLEX_SANS_BOLD: &[u8] = include_bytes!("../../assets/fonts/IBMPlexSans-Bold.ttf");
const FONT_INSTRUMENT_SERIF_REGULAR: &[u8] =
    include_bytes!("../../assets/fonts/InstrumentSerif-Regular.ttf");
const FONT_PLEX_MONO_REGULAR: &[u8] = include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf");
const FONT_PLEX_MONO_MEDIUM: &[u8] = include_bytes!("../../assets/fonts/IBMPlexMono-Medium.ttf");

static FONT_DB: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_font_data(FONT_PLEX_SANS_REGULAR.to_vec());
    db.load_font_data(FONT_PLEX_SANS_MEDIUM.to_vec());
    db.load_font_data(FONT_PLEX_SANS_SEMIBOLD.to_vec());
    db.load_font_data(FONT_PLEX_SANS_BOLD.to_vec());
    db.load_font_data(FONT_INSTRUMENT_SERIF_REGULAR.to_vec());
    db.load_font_data(FONT_PLEX_MONO_REGULAR.to_vec());
    db.load_font_data(FONT_PLEX_MONO_MEDIUM.to_vec());
    Arc::new(db)
});

// Shared structural ink tones (kept constant across all dynamic palettes so every card
// belongs to the same Mark Wrapped family).
const SEAM_INK: &str = "#0F0E11";
const TILE_INK: &str = "#151418";
const INK_DARK: &str = "#111012";
const TEXT_WHITE: &str = "#F7F6F3";

/// Render a `900×1600` dynamic modular PNG Wrapped poster from `input`.
pub fn render_wrapped_png(input: &WrappedCardInput) -> Result<Vec<u8>, String> {
    let svg = build_wrapped_svg(input);
    let options = usvg::Options {
        fontdb: Arc::clone(&FONT_DB),
        font_family: "IBM Plex Sans".to_string(),
        ..usvg::Options::default()
    };

    let tree =
        usvg::Tree::from_str(&svg, &options).map_err(|e| format!("SVG parse error: {}", e))?;

    let mut pixmap = tiny_skia::Pixmap::new(CARD_WIDTH, CARD_HEIGHT)
        .ok_or_else(|| "Failed to allocate PNG pixmap".to_string())?;

    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());

    pixmap
        .encode_png()
        .map_err(|e| format!("PNG encode error: {}", e))
}

/// Build the `900×1600` dynamic modular poster SVG.
pub fn build_wrapped_svg(input: &WrappedCardInput) -> String {
    let stats = &input.stats;
    let blurb = &input.blurb;
    let palette = resolve_palette(
        input.avatar_bytes.as_deref(),
        input.role_color_rgb,
        &stats.user_id,
        stats.year,
    );

    let display_name = sanitize_for_svg(&input.display_name);
    let display_name = if display_name.is_empty() {
        sanitize_for_svg(&input.username)
    } else {
        display_name
    };
    let display_name = truncate_chars(&display_name, 20);
    let username = truncate_chars(&sanitize_for_svg(&input.username), 22);
    let vibe_title = truncate_chars(&sanitize_for_svg(&blurb.vibe_title), 36);

    let (peak_hour, chronotype) = stats.peak_hour_and_chronotype();
    let (busiest_idx, busiest_count) = stats.busiest_month();
    let busiest_month_short = MONTH_NAMES_SHORT[busiest_idx];
    let fav_channel = input
        .favorite_channel_name
        .as_deref()
        .map(|n| format!("#{}", truncate_chars(&sanitize_for_svg(n), 16)))
        .unwrap_or_else(|| "#general".to_string());

    let mut svg = String::with_capacity(22_000);
    let _ = writeln!(
        svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"##,
        w = CARD_WIDTH,
        h = CARD_HEIGHT
    );

    // Defs: hero clip & avatar clip
    let _ = writeln!(
        svg,
        r##"  <defs>
    <clipPath id="hero-clip">
      <rect x="0" y="0" width="900" height="404"/>
    </clipPath>
    <clipPath id="avatar-clip">
      <rect x="48" y="136" width="212" height="212" rx="16"/>
    </clipPath>
  </defs>"##
    );

    // Base seam ink (3px crisp seams appear naturally between modular tiles)
    let _ = writeln!(
        svg,
        r##"  <rect width="{w}" height="{h}" fill="{seam}"/>"##,
        w = CARD_WIDTH,
        h = CARD_HEIGHT,
        seam = SEAM_INK
    );

    // =========================================================================
    // BLOCK 1: Hero Header Band (y = 0..404) with dynamic chronotype motif
    // =========================================================================
    let _ = writeln!(
        svg,
        r##"  <rect x="0" y="0" width="900" height="404" fill="{td}"/>"##,
        td = palette.tinted_dark
    );
    write_chronotype_motif(&mut svg, chronotype, palette);

    // Top masthead row inside hero (editorial stamps, no bubble pills)
    let _ = writeln!(
        svg,
        r##"  <text x="48" y="68" font-family="IBM Plex Sans" font-size="18" font-weight="700" letter-spacing="1.2" fill="{pri}">MARK WRAPPED {year}</text>"##,
        pri = palette.primary,
        year = stats.year
    );
    if input.is_preview {
        let _ = writeln!(
            svg,
            r##"  <rect x="274" y="47" width="84" height="26" rx="4" fill="{pri}"/>
  <text x="316" y="65" text-anchor="middle" font-family="IBM Plex Mono" font-size="12" font-weight="500" fill="{ink}">PREVIEW</text>"##,
            pri = palette.primary,
            ink = INK_DARK
        );
    }
    let rank_meta = format!(
        "@{}  ·  RANK #{} / {}",
        username, stats.message_rank, stats.total_ranked_users
    );
    let _ = writeln!(
        svg,
        r##"  <text x="852" y="68" text-anchor="end" font-family="IBM Plex Mono" font-size="14" font-weight="500" fill="{muted}">{meta}</text>
  <line x1="48" y1="96" x2="852" y2="96" stroke="{bar}" stroke-width="1"/>"##,
        muted = palette.muted_on_dark,
        meta = xml_escape(&rank_meta),
        bar = palette.muted_bar
    );

    // Hero Avatar (212x212 framed square-rounded with subtle offset accent corner)
    let avatar_data_uri = input
        .avatar_bytes
        .as_deref()
        .and_then(encode_avatar_data_uri);

    // Offset accent shadow frame behind portrait
    let _ = writeln!(
        svg,
        r##"  <rect x="56" y="144" width="212" height="212" rx="16" fill="{pri}"/>"##,
        pri = palette.primary
    );
    if let Some(uri) = avatar_data_uri {
        let _ = writeln!(
            svg,
            r##"  <rect x="48" y="136" width="212" height="212" rx="16" fill="{ink}"/>
  <image x="48" y="136" width="212" height="212" href="{uri}" preserveAspectRatio="xMidYMid slice" clip-path="url(#avatar-clip)"/>
  <rect x="48" y="136" width="212" height="212" rx="16" fill="none" stroke="{ink}" stroke-width="2"/>"##,
            ink = INK_DARK,
            uri = uri
        );
    } else {
        let initial = display_name
            .chars()
            .next()
            .unwrap_or('M')
            .to_uppercase()
            .to_string();
        let _ = writeln!(
            svg,
            r##"  <rect x="48" y="136" width="212" height="212" rx="16" fill="{tile}" stroke="{ink}" stroke-width="2"/>
  <text x="154" y="284" text-anchor="middle" font-family="Instrument Serif" font-size="136" fill="{white}">{init}</text>"##,
            tile = TILE_INK,
            ink = INK_DARK,
            white = TEXT_WHITE,
            init = xml_escape(&initial)
        );
    }

    // Hero Identity Text (right of avatar)
    let name_size = if display_name.chars().count() > 15 {
        42
    } else {
        52
    };
    let hero_sub = format!(
        "{}  ·  Peak {} {:02}:00  ·  {}",
        chronotype, busiest_month_short, peak_hour, fav_channel
    );
    let _ = writeln!(
        svg,
        r##"  <text x="298" y="206" font-family="IBM Plex Sans" font-size="{ns}" font-weight="700" fill="{white}">{name}</text>
  <text x="298" y="260" font-family="Instrument Serif" font-size="36" font-weight="400" fill="{pri}">{vibe}</text>
  <line x1="298" y1="290" x2="852" y2="290" stroke="{bar}" stroke-width="1"/>
  <text x="298" y="328" font-family="IBM Plex Mono" font-size="14" font-weight="500" fill="{muted}">{sub}</text>"##,
        ns = name_size,
        white = TEXT_WHITE,
        name = xml_escape(&display_name),
        pri = palette.primary,
        vibe = xml_escape(&vibe_title),
        bar = palette.muted_bar,
        muted = palette.muted_on_dark,
        sub = xml_escape(&hero_sub),
    );

    // =========================================================================
    // BLOCK 2: 2-Column Big Stat Split (y = 407..663, 256px tall)
    //   Left:  palette.primary (vibrant) + dark ink
    //   Right: palette.paper (high-contrast light) + dark ink
    // =========================================================================
    let msgs_val = format_number(stats.messages_sent);
    let msgs_sub = format!(
        "{} words · {:.1}/msg",
        format_number(stats.words_sent),
        stats.avg_words_per_message()
    );
    let active_val = format_number(stats.active_days);
    let streak_sub = if stats.longest_streak == 1 {
        "1 day longest streak".to_string()
    } else {
        format!("{} day longest streak", format_number(stats.longest_streak))
    };

    let _ = writeln!(
        svg,
        r##"  <rect x="0" y="407" width="448" height="256" fill="{pri}"/>
  <text x="44" y="454" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{ink}" opacity="0.72">MESSAGES SENT</text>
  <text x="42" y="568" font-family="IBM Plex Sans" font-size="84" font-weight="700" fill="{ink}">{mval}</text>
  <text x="44" y="618" font-family="IBM Plex Mono" font-size="15" font-weight="500" fill="{ink}" opacity="0.78">{msub}</text>

  <rect x="451" y="407" width="449" height="256" fill="{paper}"/>
  <text x="495" y="454" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{mp}">ACTIVE DAYS</text>
  <text x="493" y="568" font-family="IBM Plex Sans" font-size="84" font-weight="700" fill="{ink}">{aval}</text>
  <text x="495" y="618" font-family="IBM Plex Mono" font-size="15" font-weight="500" fill="{mp}">{ssub}</text>"##,
        pri = palette.primary,
        ink = INK_DARK,
        mval = xml_escape(&msgs_val),
        msub = xml_escape(&msgs_sub),
        paper = palette.paper,
        mp = palette.muted_on_paper,
        aval = xml_escape(&active_val),
        ssub = xml_escape(&streak_sub),
    );

    // =========================================================================
    // BLOCK 3: Top Words (Left) + 12-Month Rhythm Chart (Right) (y = 666..978)
    // =========================================================================
    let _ = writeln!(
        svg,
        r##"  <rect x="0" y="666" width="448" height="312" fill="{tile}"/>
  <text x="44" y="712" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{muted}">TOP WORDS</text>"##,
        tile = TILE_INK,
        muted = palette.muted_on_dark,
    );

    if stats.top_words.is_empty() {
        let _ = writeln!(
            svg,
            r##"  <text x="44" y="768" font-family="IBM Plex Sans" font-size="22" font-weight="500" fill="{muted}">No word history yet</text>"##,
            muted = palette.muted_on_dark
        );
    } else {
        for (i, (word, count)) in stats.top_words.iter().take(5).enumerate() {
            let y = 762 + i * 44;
            let clean_word = truncate_chars(&sanitize_for_svg(word), 13);
            let _ = writeln!(
                svg,
                r##"  <text x="44" y="{y}" font-family="IBM Plex Mono" font-size="16" font-weight="500" fill="{pri}">0{idx}</text>
  <text x="82" y="{y}" font-family="IBM Plex Sans" font-size="26" font-weight="700" fill="{white}">{w}</text>
  <text x="406" y="{y}" text-anchor="end" font-family="IBM Plex Mono" font-size="15" font-weight="400" fill="{muted}">{cnt}</text>"##,
                y = y,
                pri = palette.primary,
                idx = i + 1,
                white = TEXT_WHITE,
                w = xml_escape(&clean_word),
                muted = palette.muted_on_dark,
                cnt = format_number(*count),
            );
        }
    }

    // Right tile: 12-Month Rhythm Bar Chart
    let _ = writeln!(
        svg,
        r##"  <rect x="451" y="666" width="449" height="312" fill="{td}"/>
  <text x="495" y="712" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{muted}">MONTHLY RHYTHM</text>
  <text x="856" y="712" text-anchor="end" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{pri}">Peak: {bm} ({bc})</text>"##,
        td = palette.tinted_dark,
        muted = palette.muted_on_dark,
        pri = palette.primary,
        bm = busiest_month_short,
        bc = format_number(busiest_count),
    );

    let chart_bottom = 918.0_f64;
    let chart_max_h = 166.0_f64;
    let max_m = stats
        .monthly_messages
        .iter()
        .copied()
        .max()
        .unwrap_or(0)
        .max(1) as f64;

    let _ = writeln!(
        svg,
        r##"  <line x1="495" y1="835" x2="856" y2="835" stroke="{bar}" stroke-width="1" stroke-dasharray="3 4"/>
  <line x1="495" y1="918" x2="856" y2="918" stroke="{bar}" stroke-width="1.5"/>"##,
        bar = palette.muted_bar
    );

    // 12 flat-bottomed bars across x = 497..855 (width 358 => 12*22 + 11*8.5)
    let bar_w = 22.0_f64;
    let bar_step = 30.2_f64;
    for (i, &cnt) in stats.monthly_messages.iter().enumerate() {
        let bx = 497.0 + i as f64 * bar_step;
        let cx = bx + bar_w / 2.0;
        let ratio = (cnt as f64 / max_m).clamp(0.0, 1.0);
        let bh = if cnt > 0 {
            (ratio * chart_max_h).max(8.0)
        } else {
            3.0
        };
        let by = chart_bottom - bh;
        let is_peak = i == busiest_idx && busiest_count > 0;
        let fill = if is_peak {
            palette.primary
        } else {
            palette.muted_bar
        };
        let lbl_fill = if is_peak {
            TEXT_WHITE
        } else {
            palette.muted_on_dark
        };

        let _ = writeln!(
            svg,
            r##"  <rect x="{bx:.1}" y="{by:.1}" width="{bw:.1}" height="{bh:.1}" fill="{fill}"/>
  <text x="{cx:.1}" y="942" text-anchor="middle" font-family="IBM Plex Mono" font-size="11" font-weight="{mw}" fill="{lf}">{m}</text>"##,
            bx = bx,
            by = by,
            bw = bar_w,
            bh = bh,
            fill = fill,
            cx = cx,
            mw = if is_peak { "500" } else { "400" },
            lf = lbl_fill,
            m = &MONTH_NAMES_SHORT[i][..1],
        );
    }

    // =========================================================================
    // BLOCK 4: 2-Column Bot Interaction Split (y = 981..1221, 240px tall)
    // =========================================================================
    let tokens_val = format_compact(stats.total_ai_tokens());
    let tokens_sub = format!(
        "{} chats · {} tldr · {} memories",
        format_number(stats.ai_chats),
        format_number(stats.tldr_calls),
        format_number(stats.facts_learned)
    );
    let footprint_sub = format!(
        "{} tags used · {} reminders set",
        format_number(stats.tags_used),
        format_number(stats.reminders_created)
    );

    let _ = writeln!(
        svg,
        r##"  <rect x="0" y="981" width="448" height="240" fill="{td}"/>
  <text x="44" y="1028" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{muted}">MARK AI TOKENS</text>
  <text x="42" y="1132" font-family="IBM Plex Sans" font-size="74" font-weight="700" fill="{pri}">{tval}</text>
  <text x="44" y="1178" font-family="IBM Plex Mono" font-size="14" font-weight="400" fill="{muted}">{tsub}</text>

  <rect x="451" y="981" width="449" height="240" fill="{tile}"/>
  <text x="495" y="1028" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{muted}">PEAK HOUR</text>
  <text x="493" y="1132" font-family="IBM Plex Sans" font-size="74" font-weight="700" fill="{white}">{ph:02}:00</text>
  <text x="495" y="1178" font-family="IBM Plex Mono" font-size="14" font-weight="400" fill="{muted}">{fsub}</text>"##,
        td = palette.tinted_dark,
        tile = TILE_INK,
        muted = palette.muted_on_dark,
        pri = palette.primary,
        white = TEXT_WHITE,
        tval = xml_escape(&tokens_val),
        tsub = xml_escape(&tokens_sub),
        ph = peak_hour,
        fsub = xml_escape(&footprint_sub),
    );

    // =========================================================================
    // BLOCK 5: Full-Width Markov Quote + Mark's Verdict (y = 1224..1528)
    // =========================================================================
    let markov_raw = blurb
        .markov_quote
        .as_deref()
        .map(sanitize_for_svg)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Not enough Markov chain history yet.".to_string());
    let quoted_markov = format!("\u{201C}{}\u{201D}", markov_raw);
    let markov_lines = wrap_text(&quoted_markov, 62, 2);

    let roast_clean = sanitize_for_svg(&blurb.roast_text);
    let roast_lines = wrap_text(&roast_clean, 68, 3);

    let _ = writeln!(
        svg,
        r##"  <rect x="0" y="1224" width="900" height="304" fill="{paper}"/>
  <rect x="0" y="1224" width="12" height="304" fill="{pri}"/>
  <text x="52" y="1268" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{mp}">MARKOV QUOTE</text>"##,
        paper = palette.paper,
        pri = palette.primary,
        mp = palette.muted_on_paper,
    );

    for (idx, line) in markov_lines.iter().enumerate() {
        let ly = 1310 + idx * 38;
        let _ = writeln!(
            svg,
            r##"  <text x="52" y="{ly}" font-family="Instrument Serif" font-size="34" font-weight="400" fill="{ink}">{text}</text>"##,
            ly = ly,
            ink = INK_DARK,
            text = xml_escape(line),
        );
    }

    let _ = writeln!(
        svg,
        r##"  <line x1="52" y1="1376" x2="852" y2="1376" stroke="{ink}" stroke-width="1.5" opacity="0.16"/>
  <text x="52" y="1410" font-family="IBM Plex Mono" font-size="13" font-weight="500" fill="{mp}">MARK'S VERDICT</text>"##,
        ink = INK_DARK,
        mp = palette.muted_on_paper,
    );

    for (idx, line) in roast_lines.iter().enumerate() {
        let ly = 1444 + idx * 28;
        let _ = writeln!(
            svg,
            r##"  <text x="52" y="{ly}" font-family="IBM Plex Sans" font-size="20" font-weight="600" fill="{ink}">{text}</text>"##,
            ly = ly,
            ink = INK_DARK,
            text = xml_escape(line),
        );
    }

    // =========================================================================
    // BLOCK 6: Colophon Footer Bar (y = 1531..1600)
    // =========================================================================
    let _ = writeln!(
        svg,
        r##"  <rect x="0" y="1531" width="900" height="69" fill="{seam}"/>
  <rect x="48" y="1548" width="34" height="34" rx="6" fill="{pri}"/>
  <text x="65" y="1572" text-anchor="middle" font-family="IBM Plex Sans" font-size="22" font-weight="700" fill="{ink}">M</text>
  <text x="96" y="1571" font-family="IBM Plex Mono" font-size="13" font-weight="400" fill="{muted}">HealthyBot</text>
  <text x="852" y="1571" text-anchor="end" font-family="IBM Plex Sans" font-size="16" font-weight="700" letter-spacing="1.2" fill="{pri}">MARK WRAPPED {year}</text>
</svg>"##,
        seam = SEAM_INK,
        pri = palette.primary,
        ink = INK_DARK,
        muted = palette.muted_on_dark,
        year = stats.year
    );

    svg
}

/// Draw a subtle, crisp geometric vector motif in the hero band tailored to
/// the user's chronotype so cards vary structurally as well as by color.
fn write_chronotype_motif(svg: &mut String, chronotype: &str, palette: &WrappedPalette) {
    let _ = writeln!(svg, r##"  <g clip-path="url(#hero-clip)">"##);
    match chronotype {
        "Night owl" => {
            // Concentric orbital lunar arcs on the right side of the hero
            let _ = writeln!(
                svg,
                r##"    <circle cx="820" cy="220" r="240" fill="none" stroke="{pri}" stroke-width="2" opacity="0.16"/>
    <circle cx="820" cy="220" r="185" fill="none" stroke="{sec}" stroke-width="1.5" opacity="0.18"/>
    <circle cx="820" cy="220" r="130" fill="none" stroke="{pri}" stroke-width="2" opacity="0.22"/>
    <circle cx="820" cy="220" r="75" fill="{pri}" opacity="0.10"/>"##,
                pri = palette.primary,
                sec = palette.secondary
            );
        }
        "Early bird" => {
            // Architectural rising sunburst beams from the lower-right horizon
            let _ = writeln!(
                svg,
                r##"    <path d="M 780 420 L 520 0 L 590 0 Z" fill="{pri}" opacity="0.09"/>
    <path d="M 780 420 L 660 0 L 740 0 Z" fill="{sec}" opacity="0.10"/>
    <path d="M 780 420 L 810 0 L 900 0 Z" fill="{pri}" opacity="0.12"/>
    <circle cx="780" cy="404" r="110" fill="{pri}" opacity="0.14"/>"##,
                pri = palette.primary,
                sec = palette.secondary
            );
        }
        "Daytime regular" => {
            // Crisp diagonal architectural stripe bands across the upper right
            let _ = writeln!(
                svg,
                r##"    <path d="M 560 0 L 620 0 L 420 404 L 360 404 Z" fill="{pri}" opacity="0.07"/>
    <path d="M 670 0 L 730 0 L 530 404 L 470 404 Z" fill="{sec}" opacity="0.09"/>
    <path d="M 780 0 L 840 0 L 640 404 L 580 404 Z" fill="{pri}" opacity="0.11"/>"##,
                pri = palette.primary,
                sec = palette.secondary
            );
        }
        _ => {
            // Prime-time chatter: smooth kinetic wave contours
            let _ = writeln!(
                svg,
                r##"    <path d="M 0 340 C 240 240, 560 410, 900 260" fill="none" stroke="{pri}" stroke-width="2.5" opacity="0.20"/>
    <path d="M 0 370 C 260 280, 580 430, 900 300" fill="none" stroke="{sec}" stroke-width="2" opacity="0.18"/>
    <path d="M 0 310 C 220 200, 540 380, 900 220" fill="none" stroke="{pri}" stroke-width="1.5" opacity="0.12"/>"##,
                pri = palette.primary,
                sec = palette.secondary
            );
        }
    }
    let _ = writeln!(svg, r##"  </g>"##);
}

fn encode_avatar_data_uri(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 12 {
        return None;
    }
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else {
        return None;
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{};base64,{}", mime, b64))
}

/// Strip control chars and non-BMP glyphs (e.g. emojis) that bundled fonts
/// lack, preventing tofu boxes in the rendered PNG.
pub fn sanitize_for_svg(input: &str) -> String {
    input
        .chars()
        .filter(|&c| {
            !c.is_control()
                && (c as u32) < 0x1_0000
                && !matches!(c as u32, 0x2600..=0x27BF | 0xFE00..=0xFE0F)
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let chars: Vec<char> = input.chars().collect();
    if chars.len() <= max_chars {
        input.to_string()
    } else {
        let mut s: String = chars[..max_chars.saturating_sub(1)].iter().collect();
        s = s.trim_end().to_string();
        s.push('…');
        s
    }
}

/// Word-wrap `text` into at most `max_lines` lines of roughly `max_chars`
/// characters each, appending an ellipsis if truncated on the final line.
pub fn wrap_text(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    if max_lines == 0 || max_chars == 0 {
        return Vec::new();
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }

    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut i = 0;

    while i < words.len() {
        let word = words[i];
        let candidate_len = if current.is_empty() {
            word.chars().count()
        } else {
            current.chars().count() + 1 + word.chars().count()
        };

        if candidate_len <= max_chars || current.is_empty() {
            if !current.is_empty() {
                current.push(' ');
            }
            if current.is_empty() && word.chars().count() > max_chars {
                current.push_str(&truncate_chars(word, max_chars));
            } else {
                current.push_str(word);
            }
            i += 1;
        } else {
            lines.push(std::mem::take(&mut current));
            if lines.len() == max_lines {
                if let Some(last) = lines.last_mut() {
                    *last = truncate_chars(last, max_chars.saturating_sub(1));
                    if !last.ends_with('…') {
                        last.push('…');
                    }
                }
                return lines;
            }
        }
    }

    if !current.is_empty() && lines.len() < max_lines {
        lines.push(current);
    }

    lines
}
