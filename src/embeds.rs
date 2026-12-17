//! Discord embed extraction, full Twitter/X & Spotify link enrichment,
//! lead-in context merging, and outgoing `@mention` resolution for OpenAI replies.
//!
//! Pure data types and formatting/parsing helpers are decoupled from Serenity's
//! gateway types so they can be unit-tested cleanly without mocking Discord.

use crate::openai::read_bounded_bytes;
use crate::truncate_str;
use poise::serenity_prelude as serenity;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Maximum bytes read from FxTwitter / VxTwitter JSON endpoints.
const MAX_TWEET_API_BYTES: usize = 256 * 1024;
/// Maximum bytes read from Spotify's oEmbed endpoint.
const MAX_SPOTIFY_OEMBED_BYTES: usize = 64 * 1024;
/// Maximum character length for a single formatted Discord embed.
const MAX_SINGLE_EMBED_CHARS: usize = 1500;
/// Maximum total character length for all formatted embeds on one message.
const MAX_TOTAL_EMBEDS_CHARS: usize = 3000;
/// Maximum character length for a fetched tweet body.
const MAX_TWEET_TEXT_CHARS: usize = 2500;

static METADATA_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("healthy-bot/0.1 (+https://github.com/healthy-bot)")
        .build()
        .expect("Failed to build metadata HTTP client")
});

static TWEET_URL_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)https?://(?:www\.)?(?:(?:mobile\.)?(?:twitter|x)|fxtwitter|vxtwitter|fixupx|fixvx|xcancel)\.com/(?:[A-Za-z0-9_]{1,32}|i/web)/status/(\d{1,25})",
    )
    .unwrap()
});

static SPOTIFY_URL_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)https?://open\.spotify\.com/(?:intl-[a-z-]+/)?(track|album|playlist|artist|episode|show)/([A-Za-z0-9]{10,40})",
    )
    .unwrap()
});

/// Decoupled representation of a Discord embed's text and media fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmbedSummary {
    pub provider: Option<String>,
    pub author: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub url: Option<String>,
    pub fields: Vec<(String, String)>,
    pub footer: Option<String>,
    pub image_url: Option<String>,
}

impl EmbedSummary {
    pub fn from_serenity(embed: &serenity::Embed) -> Self {
        Self {
            provider: embed
                .provider
                .as_ref()
                .and_then(|p| p.name.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            author: embed
                .author
                .as_ref()
                .map(|a| a.name.trim())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            title: embed
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            description: embed
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            url: embed
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            fields: embed
                .fields
                .iter()
                .filter_map(|f| {
                    let name = f.name.trim();
                    let val = f.value.trim();
                    if name.is_empty() && val.is_empty() {
                        None
                    } else {
                        Some((name.to_string(), val.to_string()))
                    }
                })
                .collect(),
            footer: embed
                .footer
                .as_ref()
                .map(|f| f.text.trim())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            image_url: embed
                .image
                .as_ref()
                .map(|img| img.url.trim())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
        }
    }
}

/// Format a slice of Discord embeds into a concise text block for OpenAI.
///
/// Any embed whose `url` contains a tweet ID in `skip_tweet_ids` is omitted so
/// that full tweets fetched via FxTwitter/VxTwitter are not duplicated by
/// Discord's truncated auto-embed.
pub fn format_embeds(embeds: &[EmbedSummary], skip_tweet_ids: &HashSet<String>) -> Option<String> {
    let mut rendered: Vec<String> = Vec::new();

    for embed in embeds {
        if let Some(url) = embed.url.as_deref() {
            if let Some(cap) = TWEET_URL_REGEX.captures(url) {
                if let Some(id) = cap.get(1) {
                    if skip_tweet_ids.contains(id.as_str()) {
                        continue;
                    }
                }
            }
        }

        let header = match (&embed.provider, &embed.title) {
            (Some(p), Some(t)) => format!("Embed ({}): {}", p, t),
            (Some(p), None) => format!("Embed ({})", p),
            (None, Some(t)) => format!("Embed: {}", t),
            (None, None) => "Embed".to_string(),
        };

        let mut body_lines: Vec<String> = Vec::new();
        if let Some(author) = embed.author.as_deref() {
            let dup_title = embed.title.as_deref() == Some(author);
            let dup_provider = embed.provider.as_deref() == Some(author);
            if !dup_title && !dup_provider {
                body_lines.push(format!("Author: {}", author));
            }
        }
        if let Some(desc) = embed.description.as_deref() {
            body_lines.push(desc.to_string());
        }
        for (name, value) in &embed.fields {
            if name.is_empty() {
                body_lines.push(value.clone());
            } else if value.is_empty() {
                body_lines.push(name.clone());
            } else {
                body_lines.push(format!("{}: {}", name, value));
            }
        }
        if let Some(footer) = embed.footer.as_deref() {
            body_lines.push(format!("({})", footer));
        }

        // Skip embeds that contain no meaningful text (e.g., bare image previews).
        if embed.title.is_none() && body_lines.is_empty() {
            continue;
        }

        let block = if body_lines.is_empty() {
            format!("[{}]", header)
        } else if body_lines.len() == 1
            && !body_lines[0].contains('\n')
            && body_lines[0].len() < 160
        {
            format!("[{} — {}]", header, body_lines[0])
        } else {
            format!("[{}\n{}]", header, body_lines.join("\n"))
        };

        rendered.push(truncate_str(&block, MAX_SINGLE_EMBED_CHARS).into_owned());
    }

    if rendered.is_empty() {
        None
    } else {
        let joined = rendered.join("\n");
        Some(truncate_str(&joined, MAX_TOTAL_EMBEDS_CHARS).into_owned())
    }
}

/// Pure, zero-network helper to format all Discord embeds on a `serenity::Message`.
pub fn format_message_embeds_plain(msg: &serenity::Message) -> Option<String> {
    if msg.embeds.is_empty() {
        return None;
    }
    let summaries: Vec<EmbedSummary> = msg.embeds.iter().map(EmbedSummary::from_serenity).collect();
    format_embeds(&summaries, &HashSet::new())
}

/// Extract deduplicated Twitter/X status IDs from message text and embed URLs.
pub fn extract_tweet_ids(text: &str, embed_urls: &[&str]) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for source in std::iter::once(text).chain(embed_urls.iter().copied()) {
        for cap in TWEET_URL_REGEX.captures_iter(source) {
            if let Some(id_match) = cap.get(1) {
                let id = id_match.as_str().to_string();
                if seen.insert(id.clone()) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Extract deduplicated Spotify `(kind, id)` pairs from message text.
pub fn extract_spotify_links(text: &str) -> Vec<(String, String)> {
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for cap in SPOTIFY_URL_REGEX.captures_iter(text) {
        if let (Some(kind), Some(id)) = (cap.get(1), cap.get(2)) {
            let pair = (kind.as_str().to_ascii_lowercase(), id.as_str().to_string());
            if seen.insert(pair.clone()) {
                links.push(pair);
            }
        }
    }
    links
}

/// Returns `true` if any embed already represents a Spotify preview.
pub fn has_spotify_embed(embeds: &[EmbedSummary]) -> bool {
    embeds.iter().any(|e| {
        e.provider
            .as_deref()
            .map(|p| p.eq_ignore_ascii_case("spotify"))
            .unwrap_or(false)
            || e.url
                .as_deref()
                .map(|u| u.to_ascii_lowercase().contains("open.spotify.com"))
                .unwrap_or(false)
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotedTweet {
    pub author_name: String,
    pub author_handle: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedTweet {
    pub author_name: String,
    pub author_handle: String,
    pub text: String,
    pub article_title: Option<String>,
    pub article_text: Option<String>,
    pub quote: Option<Box<QuotedTweet>>,
    pub photo_urls: Vec<String>,
    pub image_alts: Vec<String>,
}

// --- FxTwitter API JSON schema ---

#[derive(Deserialize)]
struct FxTwitterResponse {
    tweet: Option<FxTweet>,
}

#[derive(Deserialize)]
struct FxTweet {
    #[serde(default)]
    text: String,
    author: Option<FxAuthor>,
    quote: Option<Box<FxTweet>>,
    media: Option<FxMedia>,
    article: Option<FxArticle>,
}

#[derive(Deserialize)]
struct FxAuthor {
    #[serde(default)]
    name: String,
    #[serde(default)]
    screen_name: String,
}

#[derive(Deserialize)]
struct FxMedia {
    #[serde(default)]
    photos: Vec<FxPhoto>,
    #[serde(default)]
    videos: Vec<FxVideo>,
}

#[derive(Deserialize)]
struct FxPhoto {
    url: String,
    #[serde(rename = "altText", alias = "alt_text", default)]
    alt_text: Option<String>,
}

#[derive(Deserialize)]
struct FxVideo {
    #[serde(default)]
    thumbnail_url: String,
}

#[derive(Deserialize)]
struct FxArticle {
    #[serde(default)]
    title: String,
    #[serde(default)]
    preview_text: String,
    content: Option<FxArticleContent>,
}

#[derive(Deserialize)]
struct FxArticleContent {
    #[serde(default)]
    blocks: Vec<FxArticleBlock>,
}

#[derive(Deserialize)]
struct FxArticleBlock {
    #[serde(default)]
    text: String,
}

/// Parse an FxTwitter (`api.fxtwitter.com/status/{id}`) JSON payload.
pub fn parse_fxtwitter_response(raw: &str) -> Option<FetchedTweet> {
    let parsed: FxTwitterResponse = serde_json::from_str(raw).ok()?;
    let tweet = parsed.tweet?;
    let (author_name, author_handle) = match tweet.author {
        Some(a) => (a.name.trim().to_string(), a.screen_name.trim().to_string()),
        None => (String::new(), String::new()),
    };

    let text = tweet.text.trim().to_string();

    let (article_title, article_text) = match tweet.article {
        Some(article) => {
            let title = {
                let t = article.title.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            };
            let blocks_text: Vec<&str> = article
                .content
                .as_ref()
                .map(|c| {
                    c.blocks
                        .iter()
                        .map(|b| b.text.trim())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let body = if !blocks_text.is_empty() {
                Some(blocks_text.join("\n"))
            } else {
                let preview = article.preview_text.trim();
                if preview.is_empty() {
                    None
                } else {
                    Some(preview.to_string())
                }
            };
            (title, body)
        }
        None => (None, None),
    };

    // Collect media URLs in priority order (capped at 2):
    // outer photos -> quoted photos -> outer video thumbnails -> quoted video thumbnails.
    let mut photo_urls: Vec<String> = Vec::new();
    let mut image_alts: Vec<String> = Vec::new();
    let mut video_thumbs: Vec<String> = Vec::new();

    let push_unique = |list: &mut Vec<String>, url: &str, max: usize| {
        let trimmed = url.trim();
        if !trimmed.is_empty() && list.len() < max && !list.iter().any(|u| u == trimmed) {
            list.push(trimmed.to_string());
        }
    };

    let mut collect_media = |media: Option<&FxMedia>| {
        if let Some(m) = media {
            for photo in &m.photos {
                push_unique(&mut photo_urls, &photo.url, 2);
                if let Some(alt) = photo
                    .alt_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if image_alts.len() < 2 {
                        image_alts.push(alt.to_string());
                    }
                }
            }
            for video in &m.videos {
                push_unique(&mut video_thumbs, &video.thumbnail_url, 2);
            }
        }
    };

    collect_media(tweet.media.as_ref());
    if let Some(q) = tweet.quote.as_deref() {
        collect_media(q.media.as_ref());
    }
    for thumb in video_thumbs {
        push_unique(&mut photo_urls, &thumb, 2);
    }

    let quote = tweet.quote.and_then(|q| {
        let qtext = q.text.trim().to_string();
        if qtext.is_empty() {
            return None;
        }
        let (qname, qhandle) = match q.author {
            Some(a) => (a.name.trim().to_string(), a.screen_name.trim().to_string()),
            None => (String::new(), String::new()),
        };
        Some(Box::new(QuotedTweet {
            author_name: qname,
            author_handle: qhandle,
            text: qtext,
        }))
    });

    if text.is_empty() && article_title.is_none() && article_text.is_none() && photo_urls.is_empty()
    {
        return None;
    }

    Some(FetchedTweet {
        author_name,
        author_handle,
        text,
        article_title,
        article_text,
        quote,
        photo_urls,
        image_alts,
    })
}

// --- VxTwitter API JSON schema ---

#[derive(Deserialize)]
struct VxTwitterResponse {
    #[serde(default)]
    text: String,
    #[serde(default)]
    user_name: String,
    #[serde(default)]
    user_screen_name: String,
    #[serde(default)]
    media_extended: Vec<VxMediaItem>,
    qrt: Option<Box<VxTwitterResponse>>,
}

#[derive(Deserialize)]
struct VxMediaItem {
    #[serde(rename = "type", default)]
    media_type: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    thumbnail_url: String,
    #[serde(rename = "altText", alias = "alt_text", default)]
    alt_text: Option<String>,
}

/// Parse a VxTwitter (`api.vxtwitter.com/Twitter/status/{id}`) JSON payload.
pub fn parse_vxtwitter_response(raw: &str) -> Option<FetchedTweet> {
    let parsed: VxTwitterResponse = serde_json::from_str(raw).ok()?;
    let text = parsed.text.trim().to_string();

    let mut photo_urls: Vec<String> = Vec::new();
    let mut image_alts: Vec<String> = Vec::new();
    let mut video_thumbs: Vec<String> = Vec::new();

    let push_unique = |list: &mut Vec<String>, url: &str, max: usize| {
        let trimmed = url.trim();
        if !trimmed.is_empty() && list.len() < max && !list.iter().any(|u| u == trimmed) {
            list.push(trimmed.to_string());
        }
    };

    let mut collect_vx_media = |items: &[VxMediaItem]| {
        for m in items {
            if m.media_type.eq_ignore_ascii_case("image") {
                push_unique(&mut photo_urls, &m.url, 2);
                if let Some(alt) = m
                    .alt_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if image_alts.len() < 2 {
                        image_alts.push(alt.to_string());
                    }
                }
            } else if !m.thumbnail_url.trim().is_empty() {
                push_unique(&mut video_thumbs, &m.thumbnail_url, 2);
            }
        }
    };

    collect_vx_media(&parsed.media_extended);
    if let Some(q) = parsed.qrt.as_deref() {
        collect_vx_media(&q.media_extended);
    }
    for thumb in video_thumbs {
        push_unique(&mut photo_urls, &thumb, 2);
    }

    if text.is_empty() && photo_urls.is_empty() {
        return None;
    }

    let quote = parsed.qrt.and_then(|q| {
        let qtext = q.text.trim().to_string();
        if qtext.is_empty() {
            None
        } else {
            Some(Box::new(QuotedTweet {
                author_name: q.user_name.trim().to_string(),
                author_handle: q.user_screen_name.trim().to_string(),
                text: qtext,
            }))
        }
    });

    Some(FetchedTweet {
        author_name: parsed.user_name.trim().to_string(),
        author_handle: parsed.user_screen_name.trim().to_string(),
        text,
        article_title: None,
        article_text: None,
        quote,
        photo_urls,
        image_alts,
    })
}

/// Format a [`FetchedTweet`] as a readable context block for OpenAI.
pub fn format_fetched_tweet(tweet: &FetchedTweet) -> String {
    let author_label = match (tweet.author_name.is_empty(), tweet.author_handle.is_empty()) {
        (false, false) => format!("{} (@{})", tweet.author_name, tweet.author_handle),
        (true, false) => format!("@{}", tweet.author_handle),
        (false, true) => tweet.author_name.clone(),
        (true, true) => "Unknown".to_string(),
    };

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("Tweet by {}:", author_label));

    if !tweet.text.is_empty() {
        lines.push(truncate_str(&tweet.text, MAX_TWEET_TEXT_CHARS).into_owned());
    }
    for alt in &tweet.image_alts {
        lines.push(format!("Image description: {}", truncate_str(alt, 400)));
    }
    if let Some(title) = tweet.article_title.as_deref() {
        lines.push(format!("Article: {}", title));
    }
    if let Some(body) = tweet.article_text.as_deref() {
        lines.push(truncate_str(body, 2000).into_owned());
    }
    if let Some(quote) = tweet.quote.as_deref() {
        let q_author = match (quote.author_name.is_empty(), quote.author_handle.is_empty()) {
            (false, false) => format!("{} (@{})", quote.author_name, quote.author_handle),
            (true, false) => format!("@{}", quote.author_handle),
            (false, true) => quote.author_name.clone(),
            (true, true) => "Unknown".to_string(),
        };
        lines.push(format!(
            "Quoting {}: {}",
            q_author,
            truncate_str(&quote.text, 1000)
        ));
    }

    format!("[{}]", lines.join("\n"))
}

/// Fetch full tweet details via FxTwitter, falling back to VxTwitter on failure.
///
/// Only accepts strictly numeric tweet IDs and calls hardcoded trusted hosts
/// with no redirects, a 5-second timeout, and a 256 KiB response cap.
pub async fn fetch_tweet(tweet_id: &str) -> Option<FetchedTweet> {
    if tweet_id.is_empty() || !tweet_id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    // 1. Primary: FxTwitter
    let fx_url = format!("https://api.fxtwitter.com/status/{}", tweet_id);
    if let Ok(resp) = METADATA_CLIENT.get(&fx_url).send().await {
        if resp.status().is_success() {
            if let Some(bytes) = read_bounded_bytes(resp, MAX_TWEET_API_BYTES).await {
                if let Ok(raw) = std::str::from_utf8(&bytes) {
                    if let Some(tweet) = parse_fxtwitter_response(raw) {
                        return Some(tweet);
                    }
                }
            }
        }
    }

    // 2. Fallback: VxTwitter
    let vx_url = format!("https://api.vxtwitter.com/Twitter/status/{}", tweet_id);
    if let Ok(resp) = METADATA_CLIENT.get(&vx_url).send().await {
        if resp.status().is_success() {
            if let Some(bytes) = read_bounded_bytes(resp, MAX_TWEET_API_BYTES).await {
                if let Ok(raw) = std::str::from_utf8(&bytes) {
                    if let Some(tweet) = parse_vxtwitter_response(raw) {
                        return Some(tweet);
                    }
                }
            }
        }
    }

    log::debug!(
        "Failed to fetch tweet {} from FxTwitter and VxTwitter",
        tweet_id
    );
    None
}

// --- Spotify oEmbed fallback ---

#[derive(Deserialize)]
struct SpotifyOEmbedResponse {
    #[serde(default)]
    title: String,
}

/// Parse a Spotify oEmbed JSON payload into a formatted embed line.
pub fn parse_spotify_oembed(raw: &str, kind: &str) -> Option<String> {
    let parsed: SpotifyOEmbedResponse = serde_json::from_str(raw).ok()?;
    let title = parsed.title.trim();
    if title.is_empty() {
        return None;
    }
    Some(format!("[Embed (Spotify {}): {}]", kind, title))
}

/// Fetch Spotify metadata via Spotify's public oEmbed endpoint when Discord has
/// not unfurled the embed yet.
pub async fn fetch_spotify_oembed(kind: &str, id: &str) -> Option<String> {
    if !matches!(
        kind,
        "track" | "album" | "playlist" | "artist" | "episode" | "show"
    ) || id.is_empty()
        || !id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }

    let url = format!(
        "https://open.spotify.com/oembed?url=https://open.spotify.com/{}/{}",
        kind, id
    );
    let resp = METADATA_CLIENT.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = read_bounded_bytes(resp, MAX_SPOTIFY_OEMBED_BYTES).await?;
    let raw = std::str::from_utf8(&bytes).ok()?;
    parse_spotify_oembed(raw, kind)
}

/// Result of enriching a Discord message with tweet/Spotify/embed contents.
#[derive(Debug, Clone, Default)]
pub struct EnrichedMessage {
    pub text: String,
    pub image_urls: Vec<String>,
}

/// Enrich a Discord message's text with full tweet contents, Spotify oEmbed
/// fallback (when Discord hasn't unfurled yet), and formatted Discord embeds.
///
/// `remaining_external_fetches` bounds total outbound metadata HTTP calls across
/// an entire OpenAI request.
pub async fn enrich_message(
    msg: &serenity::Message,
    display_text: &str,
    remaining_external_fetches: &mut usize,
) -> EnrichedMessage {
    let summaries: Vec<EmbedSummary> = msg.embeds.iter().map(EmbedSummary::from_serenity).collect();
    let embed_urls: Vec<&str> = summaries.iter().filter_map(|e| e.url.as_deref()).collect();

    let mut sections: Vec<String> = Vec::new();
    let trimmed = display_text.trim();
    if !trimmed.is_empty() {
        sections.push(trimmed.to_string());
    }

    let mut image_urls: Vec<String> = Vec::new();
    let mut fetched_tweet_ids: HashSet<String> = HashSet::new();

    // 1. Full tweet fetch (FxTwitter -> VxTwitter) for any Twitter/X links.
    let tweet_ids = extract_tweet_ids(&msg.content, &embed_urls);
    for tweet_id in tweet_ids.into_iter().take(2) {
        if *remaining_external_fetches == 0 {
            break;
        }
        *remaining_external_fetches -= 1;
        if let Some(tweet) = fetch_tweet(&tweet_id).await {
            fetched_tweet_ids.insert(tweet_id);
            sections.push(format_fetched_tweet(&tweet));
            for photo in tweet.photo_urls {
                if !image_urls.contains(&photo) {
                    image_urls.push(photo);
                }
            }
        }
    }

    // 2. Spotify oEmbed fallback only when Discord hasn't unfurled a Spotify embed yet.
    if !has_spotify_embed(&summaries) {
        let spotify_links = extract_spotify_links(&msg.content);
        for (kind, id) in spotify_links.into_iter().take(2) {
            if *remaining_external_fetches == 0 {
                break;
            }
            *remaining_external_fetches -= 1;
            if let Some(line) = fetch_spotify_oembed(&kind, &id).await {
                sections.push(line);
            }
        }
    }

    // 3. Remaining Discord embeds (skipping any tweet embeds we already fetched in full).
    if let Some(embed_block) = format_embeds(&summaries, &fetched_tweet_ids) {
        sections.push(embed_block);
    }

    // Collect embed images for vision (up to 2 total including tweet photos).
    for summary in &summaries {
        if let Some(url) = summary.image_url.as_deref() {
            if !image_urls.iter().any(|existing| existing == url) {
                image_urls.push(url.to_string());
            }
        }
    }

    EnrichedMessage {
        text: sections.join("\n"),
        image_urls,
    }
}

/// Merge channel lead-in messages (returned newest-first by Discord) into
/// chronological (oldest-first) order, dropping any message whose ID is in
/// `excluded_ids` or duplicated.
pub fn merge_lead_in_messages<T, F>(
    lead_in_newest_first: Vec<T>,
    excluded_ids: &HashSet<u64>,
    id_of: F,
) -> Vec<T>
where
    F: Fn(&T) -> u64,
{
    let mut seen = excluded_ids.clone();
    let mut out = Vec::with_capacity(lead_in_newest_first.len());
    for item in lead_in_newest_first.into_iter().rev() {
        let id = id_of(&item);
        if seen.insert(id) {
            out.push(item);
        }
    }
    out
}

/// A guild member candidate for resolving outgoing `@name` mentions into real
/// Discord `<@user_id>` pings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionCandidate {
    pub user_id: u64,
    /// Candidate names (server nickname, global display name, username, sanitized username).
    pub names: Vec<String>,
    /// Whether this user is an active participant in the current conversation (used to break ties).
    pub is_participant: bool,
}

fn is_mention_prefix_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | '[' | '"' | '\'' | '*' | '~' | '>' | ',' | ':')
}

fn is_mention_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Match `name_lower` (already lowercased) case-insensitively against the prefix
/// of `haystack`, returning the exact byte length consumed in `haystack` if it
/// matches and ends on a non-word boundary.
fn match_name_at_prefix(haystack: &str, name_lower: &str, name_char_len: usize) -> Option<usize> {
    let mut byte_len = 0usize;
    let mut count = 0usize;
    let mut chars = haystack.chars();

    while count < name_char_len {
        let ch = chars.next()?;
        byte_len += ch.len_utf8();
        count += 1;
    }

    // Require a non-word boundary immediately after the matched name so
    // `@al` does not match inside `@alice`, while `@alice,`, `@alice's`, and
    // `@alice!` all match cleanly.
    if let Some(next_ch) = chars.next() {
        if is_mention_word_char(next_ch) {
            return None;
        }
    }

    if haystack[..byte_len].to_lowercase() == name_lower {
        Some(byte_len)
    } else {
        None
    }
}

/// Resolve plain-text `@name` mentions in Mark's outgoing text into real
/// Discord `<@user_id>` mentions so they link and ping the target user.
///
/// - Skips fenced code blocks (`` ```...``` ``) and inline code (`` `...` ``).
/// - Never rewrites `@everyone`, `@here`, emails (`foo@bar.com`), URLs, or
///   existing `<@123>` mentions.
/// - Matches longest name first (so multi-word nicknames work cleanly).
/// - On ambiguous names shared by two members, prefers an active conversation
///   participant; if still ambiguous, leaves the text unchanged.
pub fn resolve_outgoing_mentions(text: &str, candidates: &[MentionCandidate]) -> String {
    if candidates.is_empty() || !text.contains('@') {
        return text.to_string();
    }

    // Map lowercased name -> unique (user_id, is_participant) entries.
    let mut by_name: HashMap<String, Vec<(u64, bool)>> = HashMap::new();
    for cand in candidates {
        for raw_name in &cand.names {
            let trimmed = raw_name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_lowercase();
            if lower == "everyone" || lower == "here" {
                continue;
            }
            let entry = by_name.entry(lower).or_default();
            if let Some(existing) = entry.iter_mut().find(|(uid, _)| *uid == cand.user_id) {
                existing.1 |= cand.is_participant;
            } else {
                entry.push((cand.user_id, cand.is_participant));
            }
        }
    }

    // Build sorted list of resolvable (name_lower, char_len, Option<user_id>)
    // ordered longest-first so multi-word nicknames take priority over prefixes.
    // Ambiguous names are still kept with `None` so a shorter prefix cannot
    // falsely hijack an ambiguous longer name.
    let mut entries: Vec<(String, usize, Option<u64>)> = by_name
        .into_iter()
        .map(|(name_lower, users)| {
            let resolved = if users.len() == 1 {
                Some(users[0].0)
            } else {
                let participants: Vec<u64> = users
                    .iter()
                    .filter(|(_, is_p)| *is_p)
                    .map(|(uid, _)| *uid)
                    .collect();
                if participants.len() == 1 {
                    Some(participants[0])
                } else {
                    None
                }
            };
            let char_len = name_lower.chars().count();
            (name_lower, char_len, resolved)
        })
        .collect();

    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out = String::with_capacity(text.len() + 32);
    let mut i = 0usize;
    let mut in_fenced_code = false;
    let mut in_inline_code = false;
    let mut prev_char: Option<char> = None;

    while i < text.len() {
        let rest = &text[i..];

        // Toggle fenced code blocks (```).
        if !in_inline_code && rest.starts_with("```") {
            in_fenced_code = !in_fenced_code;
            out.push_str("```");
            i += 3;
            prev_char = Some('`');
            continue;
        }

        // Toggle inline code (`...`) when not inside a fenced block.
        if !in_fenced_code && rest.starts_with('`') {
            in_inline_code = !in_inline_code;
            out.push('`');
            i += 1;
            prev_char = Some('`');
            continue;
        }

        if !in_fenced_code
            && !in_inline_code
            && rest.starts_with('@')
            && prev_char.map(is_mention_prefix_boundary).unwrap_or(true)
        {
            let after_at = &rest[1..];
            // Never rewrite @everyone or @here.
            if match_name_at_prefix(after_at, "everyone", 8).is_some()
                || match_name_at_prefix(after_at, "here", 4).is_some()
            {
                out.push('@');
                i += 1;
                prev_char = Some('@');
                continue;
            }

            let mut matched = false;
            for (name_lower, char_len, resolved_uid) in &entries {
                if let Some(consumed_bytes) = match_name_at_prefix(after_at, name_lower, *char_len)
                {
                    if let Some(uid) = resolved_uid {
                        out.push_str(&format!("<@{}>", uid));
                        prev_char = Some('>');
                    } else {
                        // Ambiguous exact match: preserve original text verbatim.
                        out.push_str(&rest[..1 + consumed_bytes]);
                        prev_char = rest[..1 + consumed_bytes].chars().last();
                    }
                    i += 1 + consumed_bytes;
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }
        }

        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
        prev_char = Some(ch);
    }

    out
}
