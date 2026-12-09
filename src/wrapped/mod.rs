//! Mark / HealthyBot Wrapped (2027+): year-scoped stats domain types, word
//! filtering, streak math, chronotype detection, cutoff date gating, and mock previews.

pub mod db;
pub mod palette;
pub mod render;
pub mod roast;

use chrono::{DateTime, Datelike, NaiveDate};
use chrono_tz::Tz;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Matches Discord mentions (`<@id>`, `<@!id>`, `<@&id>`, `<#id>`), custom emoji
/// (`<:name:id>`, `<a:name:id>`), and URLs.
static STRIP_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?:https?://\S+|<a?:[A-Za-z0-9_]+:\d+>|<[@#][!&]?\d+>)").unwrap()
});

/// Common English & Dutch stopwords excluded from `user_yearly_words` so Top 5
/// words stay meaningful and table growth remains small.
static STOPWORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        // English
        "the", "and", "for", "that", "this", "with", "you", "your", "are", "was", "were", "have",
        "has", "had", "not", "but", "what", "all", "can", "just", "like", "from", "they", "them",
        "their", "there", "here", "when", "where", "which", "who", "how", "why", "will", "would",
        "could", "should", "about", "into", "out", "over", "then", "than", "also", "been", "being",
        "some", "more", "most", "very", "too", "only", "even", "much", "many", "really",
        "actually", "still", "well", "now", "one", "two", "get", "got", "going", "know", "think",
        "don", "dont", "doesn", "doesnt", "didn", "didnt", "isn", "isnt", "wasn", "wasnt", "aren",
        "arent", "won", "wont", "cant", "can't", "don't", "doesn't", "didn't", "isn't", "it's",
        "its", "i'm", "i've", "you're", "that's", "there's", "she", "her", "him", "his", "our",
        "ours", "its", "yeah", "yes", "yep", "nah", "nope", "okay", "tho", "though", "because",
        "cause", "maybe", "gonna", "wanna", "gotta", "idk", "tbh", "imo", "lmao", "lol", "haha",
        "hahaha", "omg", // Dutch
        "een", "het", "dat", "die", "van", "voor", "met", "niet", "maar", "ook", "nog", "wel",
        "dan", "als", "bij", "uit", "aan", "naar", "over", "door", "tot", "onder", "tegen", "zijn",
        "was", "waren", "heb", "hebt", "heeft", "hebben", "had", "hadden", "kan", "kunt", "kunnen",
        "kon", "zou", "zouden", "zal", "zullen", "moet", "moeten", "mag", "mogen", "wil", "willen",
        "ben", "bent", "wordt", "worden", "werd", "werden", "deze", "dit", "wat", "wie", "waar",
        "wanneer", "hoe", "waarom", "ik", "jij", "hij", "zij", "wij", "jullie", "hun", "mijn",
        "jouw", "ons", "onze", "haar", "hem", "geen", "meer", "veel", "heel", "echt", "gewoon",
        "alleen", "altijd", "nooit", "weer", "even", "toch", "dus", "want", "omdat", "terwijl",
        "hier", "daar", "toen", "nu", "al", "zo", "zeer", "alles", "iets", "niets",
    ]
    .into_iter()
    .collect()
});

#[derive(Debug, Clone)]
pub struct WrappedStats {
    pub user_id: String,
    pub year: i32,
    pub messages_sent: i64,
    pub words_sent: i64,
    pub chars_sent: i64,
    pub attachments_sent: i64,
    pub replies_sent: i64,
    pub active_days: i64,
    pub longest_streak: i64,
    pub ai_chats: i64,
    pub ai_chat_tokens: i64,
    pub ai_memory_tokens: i64,
    pub markov_calls_made: i64,
    pub markov_calls_received: i64,
    pub tldr_calls: i64,
    pub tags_used: i64,
    pub tags_created: i64,
    pub reminders_created: i64,
    pub chimes_received: i64,
    pub facts_learned: i64,
    pub message_rank: i64,
    pub total_ranked_users: i64,
    pub ai_token_rank: Option<i64>,
    pub monthly_messages: [i64; 12],
    pub hourly_messages: [i64; 24],
    pub top_words: Vec<(String, i64)>,
    pub favorite_channel_id: Option<String>,
    pub favorite_channel_messages: i64,
}

impl WrappedStats {
    pub fn avg_words_per_message(&self) -> f64 {
        if self.messages_sent <= 0 {
            0.0
        } else {
            self.words_sent as f64 / self.messages_sent as f64
        }
    }

    pub fn total_ai_tokens(&self) -> i64 {
        self.ai_chat_tokens + self.ai_memory_tokens
    }

    /// Returns `(month_index_0_based, message_count)` for the busiest month.
    pub fn busiest_month(&self) -> (usize, i64) {
        self.monthly_messages
            .iter()
            .enumerate()
            .max_by_key(|(_, &count)| count)
            .map(|(i, &c)| (i, c))
            .unwrap_or((0, 0))
    }

    pub fn peak_hour_and_chronotype(&self) -> (u8, &'static str) {
        determine_chronotype(&self.hourly_messages)
    }

    pub fn has_any_activity(&self) -> bool {
        self.messages_sent > 0
            || self.ai_chats > 0
            || self.tags_used > 0
            || self.tags_created > 0
            || self.reminders_created > 0
            || self.markov_calls_made > 0
            || self.tldr_calls > 0
    }
}

#[derive(Debug, Clone)]
pub struct WrappedBlurb {
    pub vibe_title: String,
    pub roast_text: String,
    pub markov_quote: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WrappedCardInput {
    pub display_name: String,
    pub username: String,
    pub avatar_bytes: Option<Vec<u8>>,
    pub role_color_rgb: Option<u32>,
    pub favorite_channel_name: Option<String>,
    pub stats: WrappedStats,
    pub blurb: WrappedBlurb,
    pub is_preview: bool,
}

/// Extract normalized, non-stopword tokens (3..=32 Unicode alphabetic chars)
/// from a message for `user_yearly_words`.
pub fn extract_trackable_words(content: &str) -> HashMap<String, i64> {
    let cleaned = STRIP_REGEX.replace_all(content, " ");
    let mut counts = HashMap::new();

    for raw in cleaned.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        let char_count = lower.chars().count();
        if !(3..=32).contains(&char_count) {
            continue;
        }
        // Skip pure numbers or tokens containing digits/punctuation noise.
        if !lower.chars().all(|c| c.is_alphabetic() || c == '\'') {
            continue;
        }
        if STOPWORDS.contains(lower.as_str()) {
            continue;
        }
        *counts.entry(lower).or_insert(0) += 1;
    }

    counts
}

/// Compute updated `(active_days, current_streak, longest_streak)` given the
/// previous active date (`YYYY-MM-DD`) and today's Amsterdam date.
pub fn compute_streak_update(
    last_active_date: Option<&str>,
    today: NaiveDate,
    active_days: i64,
    current_streak: i64,
    longest_streak: i64,
) -> (i64, i64, i64) {
    let parsed_last = last_active_date.and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    match parsed_last {
        Some(prev) if prev == today => (
            active_days.max(1),
            current_streak.max(1),
            longest_streak.max(1),
        ),
        Some(prev) if prev.succ_opt() == Some(today) => {
            let new_active = active_days + 1;
            let new_current = current_streak + 1;
            let new_longest = longest_streak.max(new_current);
            (new_active, new_current, new_longest)
        }
        Some(prev) if prev > today => {
            // Clock skew or out-of-order date: preserve existing counters safely.
            (
                active_days.max(1),
                current_streak.max(1),
                longest_streak.max(1),
            )
        }
        _ => {
            let new_active = active_days + 1;
            let new_current = 1;
            let new_longest = longest_streak.max(new_current);
            (new_active, new_current, new_longest)
        }
    }
}

/// Return `(peak_hour, chronotype_label)` from a 24-hour message histogram.
pub fn determine_chronotype(hourly: &[i64; 24]) -> (u8, &'static str) {
    let (peak_hour, peak_count) = hourly
        .iter()
        .enumerate()
        .max_by_key(|(_, &c)| c)
        .map(|(h, &c)| (h as u8, c))
        .unwrap_or((12, 0));

    if peak_count == 0 {
        return (12, "Quiet observer");
    }

    let night: i64 = hourly[0..6].iter().sum();
    let morning: i64 = hourly[6..12].iter().sum();
    let afternoon: i64 = hourly[12..18].iter().sum();
    let evening: i64 = hourly[18..24].iter().sum();

    let label = [
        (night, "Night owl"),
        (morning, "Early bird"),
        (afternoon, "Daytime regular"),
        (evening, "Prime-time chatter"),
    ]
    .into_iter()
    .max_by_key(|(sum, _)| *sum)
    .map(|(_, l)| l)
    .unwrap_or("Prime-time chatter");

    (peak_hour, label)
}

/// Validate a `wrapped_unlock_date` setting (`"off"` or `"MM-DD"`).
pub fn parse_unlock_date(value: &str) -> Result<Option<(u32, u32)>, String> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    let Some((m_str, d_str)) = trimmed.split_once('-') else {
        return Err("Expected `MM-DD` (e.g. `12-01`) or `off`.".to_string());
    };
    let month: u32 = m_str
        .parse()
        .map_err(|_| "Invalid month in unlock date. Use `MM-DD` (e.g. `12-01`).".to_string())?;
    let day: u32 = d_str
        .parse()
        .map_err(|_| "Invalid day in unlock date. Use `MM-DD` (e.g. `12-01`).".to_string())?;
    // Validate calendar date against a non-leap reference year (or leap year for 02-29).
    if NaiveDate::from_ymd_opt(2024, month, day).is_none() {
        return Err(format!(
            "`{}` is not a valid calendar date. Use `MM-DD` (e.g. `12-01`) or `off`.",
            trimmed
        ));
    }
    Ok(Some((month, day)))
}

/// Resolve the target Wrapped year and enforce `wrapped_enabled` + `wrapped_unlock_date`
/// for non-admins. Admins always bypass the enable and date gates.
///
/// When `wrapped_unlock_date` is set (e.g. `12-10`), non-admins can view the current year's
/// Wrapped ONLY from that cutoff date through December 31. On January 1 of the next year,
/// recording resets for the new year and Wrapped locks again until the new year's cutoff.
pub fn check_availability(
    enabled: bool,
    unlock_date_setting: &str,
    now_ams: DateTime<Tz>,
    requested_year: Option<i32>,
    is_admin: bool,
) -> Result<i32, String> {
    let current_year = now_ams.year();
    let current_month = now_ams.month();
    let current_day = now_ams.day();

    let target_year = requested_year.unwrap_or(current_year);

    if is_admin {
        return Ok(target_year);
    }

    if !enabled {
        return Err("Mark Wrapped is currently disabled.".to_string());
    }

    if target_year > current_year {
        return Err(format!("Mark Wrapped {} isn't available yet.", target_year));
    }

    if let Ok(Some((cutoff_month, cutoff_day))) = parse_unlock_date(unlock_date_setting) {
        let month_name = MONTH_NAMES_FULL
            .get((cutoff_month - 1) as usize)
            .copied()
            .unwrap_or("December");

        if target_year < current_year {
            return Err(format!(
                "Mark Wrapped {} is no longer available. Mark Wrapped {} unlocks on {} {}, {}.",
                target_year, current_year, month_name, cutoff_day, current_year
            ));
        }

        if (current_month, current_day) < (cutoff_month, cutoff_day) {
            return Err(format!(
                "Mark Wrapped {} unlocks on {} {}, {}.",
                target_year, month_name, cutoff_day, target_year
            ));
        }
    }

    Ok(target_year)
}

/// Return the Wrapped year to record activity into, or `None` if the current year
/// has reached its cutoff date (`wrapped_unlock_date`) and is frozen until Jan 1.
pub fn active_recording_year(now_ams: DateTime<Tz>, unlock_date_setting: &str) -> Option<i32> {
    if let Ok(Some((cutoff_month, cutoff_day))) = parse_unlock_date(unlock_date_setting) {
        if (now_ams.month(), now_ams.day()) >= (cutoff_month, cutoff_day) {
            return None;
        }
    }
    Some(now_ams.year())
}

/// Return `(start_ms, end_ms)` Unix millisecond bounds in `Europe/Amsterdam` for
/// time-windowed Wrapped queries (such as `facts_learned`). When `unlock_date_setting`
/// is an `MM-DD` cutoff, `end_ms` stops at `00:00:00` on that date so post-cutoff
/// data does not affect the frozen year.
pub fn year_cutoff_bounds_ms(year: i32, unlock_date_setting: &str) -> (i64, i64) {
    use chrono::TimeZone;
    use chrono_tz::Europe::Amsterdam;

    let start_ms = Amsterdam
        .with_ymd_and_hms(year, 1, 1, 0, 0, 0)
        .earliest()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0);

    let end_ms = match parse_unlock_date(unlock_date_setting) {
        Ok(Some((cutoff_month, cutoff_day))) => Amsterdam
            .with_ymd_and_hms(year, cutoff_month, cutoff_day, 0, 0, 0)
            .earliest()
            .or_else(|| {
                // Handle 02-29 on non-leap years cleanly by falling back to 03-01.
                Amsterdam.with_ymd_and_hms(year, 3, 1, 0, 0, 0).earliest()
            })
            .map(|dt| dt.timestamp_millis())
            .unwrap_or(i64::MAX),
        _ => Amsterdam
            .with_ymd_and_hms(year + 1, 1, 1, 0, 0, 0)
            .earliest()
            .map(|dt| dt.timestamp_millis())
            .unwrap_or(i64::MAX),
    };

    (start_ms, end_ms)
}

pub const MONTH_NAMES_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub const MONTH_NAMES_FULL: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Format an integer with comma thousands separators (`12480` → `"12,480"`).
pub fn format_number(n: i64) -> String {
    let negative = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if negative {
        out.push('-');
    }
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Format large token counts compactly (`48210` → `"48.2K"`, `1250000` → `"1.25M"`).
pub fn format_compact(n: i64) -> String {
    let abs = n.unsigned_abs();
    if abs >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if abs >= 10_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        format_number(n)
    }
}

/// Build realistic placeholder data so admins can preview the 2027 Wrapped card
/// design before a full year of activity has accumulated.
///
/// Varies the chronotype (`hourly_messages`), busiest month, and vibe title
/// deterministically by `user_id` so previewing different users showcases all 4
/// hero background motifs alongside each user's dynamic avatar/role palette.
pub fn mock_preview_input(
    user_id: String,
    display_name: String,
    username: String,
    avatar_bytes: Option<Vec<u8>>,
    role_color_rgb: Option<u32>,
    year: i32,
) -> WrappedCardInput {
    // 64-bit FNV-1a hash mod 4 to cycle deterministically across all 4 chronotypes.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in user_id.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let archetype_idx = (hash % 4) as usize;

    let (monthly_messages, hourly_messages, vibe_title) = match archetype_idx {
        // 0: Prime-time chatter (kinetic wave contours)
        0 => (
            [
                940, 1_120, 1_280, 1_050, 1_310, 1_190, 870, 980, 1_440, 1_890, 1_510, 1_240,
            ],
            [
                410, 290, 140, 60, 25, 18, 35, 110, 240, 390, 480, 560, 620, 690, 740, 810, 880,
                960, 1_120, 1_310, 1_480, 1_620, 1_140, 702,
            ],
            "Late-night server architect",
        ),
        // 1: Night owl (orbital lunar arcs)
        1 => (
            [
                640, 790, 920, 1_680, 1_120, 980, 760, 810, 1_050, 1_210, 1_140, 990,
            ],
            [
                1_280, 1_490, 1_760, 1_320, 860, 420, 140, 60, 80, 120, 190, 240, 310, 350, 380,
                420, 460, 510, 620, 710, 790, 840, 920, 1_060,
            ],
            "3 AM chaos theorist",
        ),
        // 2: Early bird (architectural sunrise beams)
        2 => (
            [
                1_180, 1_040, 1_260, 1_190, 1_840, 1_320, 960, 1_020, 1_290, 1_210, 1_150, 1_090,
            ],
            [
                90, 45, 20, 15, 40, 180, 680, 1_240, 1_710, 1_480, 1_190, 940, 780, 690, 620, 580,
                540, 510, 460, 390, 310, 220, 150, 110,
            ],
            "First-coffee server mayor",
        ),
        // 3: Daytime regular (diagonal architectural stripes)
        _ => (
            [
                890, 960, 1_140, 1_080, 1_210, 1_150, 1_020, 1_090, 1_790, 1_380, 1_240, 1_110,
            ],
            [
                120, 70, 35, 20, 15, 30, 140, 320, 580, 840, 1_020, 1_180, 1_390, 1_560, 1_690,
                1_480, 1_290, 1_040, 810, 640, 510, 390, 260, 180,
            ],
            "Midday banter specialist",
        ),
    };

    let stats = WrappedStats {
        user_id,
        year,
        messages_sent: 14_820,
        words_sent: 128_934,
        chars_sent: 694_110,
        attachments_sent: 312,
        replies_sent: 2_419,
        active_days: 284,
        longest_streak: 41,
        ai_chats: 148,
        ai_chat_tokens: 61_400,
        ai_memory_tokens: 4_850,
        markov_calls_made: 39,
        markov_calls_received: 64,
        tldr_calls: 17,
        tags_used: 93,
        tags_created: 11,
        reminders_created: 26,
        chimes_received: 14,
        facts_learned: 19,
        message_rank: 2,
        total_ranked_users: 28,
        ai_token_rank: Some(3),
        monthly_messages,
        hourly_messages,
        top_words: vec![
            ("bro".to_string(), 612),
            ("gaming".to_string(), 488),
            ("wait".to_string(), 431),
            ("deploy".to_string(), 319),
            ("coffee".to_string(), 274),
        ],
        favorite_channel_id: Some("0".to_string()),
        favorite_channel_messages: 9_840,
    };

    let blurb = WrappedBlurb {
        vibe_title: vibe_title.to_string(),
        roast_text: "Fourteen thousand messages and somehow still asking Mark for a tldr every Friday night. At least your 41-day streak proves you never actually closed Discord.".to_string(),
        markov_quote: Some(
            "Honestly if we just reboot the container after coffee it will probably stop screaming at midnight."
                .to_string(),
        ),
    };

    WrappedCardInput {
        display_name,
        username,
        avatar_bytes,
        role_color_rgb,
        favorite_channel_name: Some("general".to_string()),
        stats,
        blurb,
        is_preview: true,
    }
}
