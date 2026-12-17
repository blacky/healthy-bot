//! HealthyBot library crate: shared application state, error visibility types,
//! Discord UI factories, cooldown/timezone helpers, and domain submodules.

pub mod chime;
pub mod commands;
pub mod db;
pub mod embeds;
pub mod events;
pub mod markov;
pub mod memory;
pub mod openai;
pub mod pagination;
pub mod recent;
pub mod settings;
pub mod tags;
pub mod tasks;
pub mod wrapped;

use crate::markov::MarkovRepository;
use crate::openai::OpenAIClient;
use poise::serenity_prelude as serenity;
use sqlx::sqlite::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

pub const BOT_OWNER_ID: u64 = 210531463932674050;

#[derive(Debug)]
pub struct Data {
    pub started_at: std::time::Instant,
    pub db_pool: SqlitePool,
    pub markov_repo: MarkovRepository,
    pub openai_client: OpenAIClient,
    pub last_markov: tokio::sync::Mutex<Option<std::time::Instant>>,
    pub last_openai: tokio::sync::Mutex<Option<std::time::Instant>>,
    pub last_tldr: tokio::sync::Mutex<Option<std::time::Instant>>,
    pub last_wrapped: tokio::sync::Mutex<Option<std::time::Instant>>,
    pub last_random_chime: tokio::sync::Mutex<Option<std::time::Instant>>,
    pub chime_tally: tokio::sync::Mutex<crate::chime::ChimeTally>,
    pub last_tag_channel:
        tokio::sync::Mutex<HashMap<serenity::ChannelId, crate::tags::ChannelCooldownState>>,
    pub settings_cache: Arc<RwLock<HashMap<String, String>>>,
}

impl Data {
    /// Read a string setting from the in-memory cache.
    pub async fn get_setting(&self, key: &str) -> Option<String> {
        let cache = self.settings_cache.read().await;
        cache.get(key).cloned()
    }

    /// Read a string setting from the in-memory cache or return a fallback default.
    pub async fn get_setting_or(&self, key: &str, default: &str) -> String {
        self.get_setting(key)
            .await
            .unwrap_or_else(|| default.to_string())
    }

    /// Read a `u64` setting from the in-memory cache or return a fallback default.
    pub async fn get_setting_u64(&self, key: &str, default: u64) -> u64 {
        let cache = self.settings_cache.read().await;
        cache
            .get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// Read a `u32` setting from the in-memory cache or return a fallback default.
    pub async fn get_setting_u32(&self, key: &str, default: u32) -> u32 {
        let cache = self.settings_cache.read().await;
        cache
            .get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// Read an `f64` setting from the in-memory cache or return a fallback default.
    pub async fn get_setting_f64(&self, key: &str, default: f64) -> f64 {
        let cache = self.settings_cache.read().await;
        cache
            .get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// Read a boolean setting from the in-memory cache or return a fallback default.
    pub async fn get_setting_bool(&self, key: &str, default: bool) -> bool {
        let cache = self.settings_cache.read().await;
        cache
            .get(key)
            .map(|v| settings::parse_bool(v, default))
            .unwrap_or(default)
    }

    /// Read a known string setting from cache, falling back to its canonical default in [`settings::KNOWN_SETTINGS`].
    pub async fn setting_str(&self, key: &str) -> String {
        self.get_setting_or(key, settings::default_str(key).unwrap_or(""))
            .await
    }

    /// Read a known `u64` setting from cache, falling back to its canonical default in [`settings::KNOWN_SETTINGS`].
    pub async fn setting_u64(&self, key: &str) -> u64 {
        self.get_setting_u64(key, settings::default_u64(key, 0))
            .await
    }

    /// Read a known `u32` setting from cache, falling back to its canonical default in [`settings::KNOWN_SETTINGS`].
    pub async fn setting_u32(&self, key: &str) -> u32 {
        self.get_setting_u32(key, settings::default_u32(key, 0))
            .await
    }

    /// Read a known `f64` setting from cache, falling back to its canonical default in [`settings::KNOWN_SETTINGS`].
    pub async fn setting_f64(&self, key: &str) -> f64 {
        self.get_setting_f64(key, settings::default_f64(key, 0.0))
            .await
    }

    /// Read a known boolean setting from cache, falling back to its canonical default in [`settings::KNOWN_SETTINGS`].
    pub async fn setting_bool(&self, key: &str) -> bool {
        self.get_setting_bool(key, settings::default_bool(key, false))
            .await
    }

    /// Resolve a feature-specific OpenAI model setting (e.g. `"memory_model"` or
    /// `"random_chime_model"`), falling back to `"ai_chat_model"` and its canonical default.
    pub async fn resolve_model(&self, override_key: &str) -> String {
        let cache = self.settings_cache.read().await;
        cache
            .get(override_key)
            .filter(|v| !v.trim().is_empty())
            .or_else(|| cache.get("ai_chat_model").filter(|v| !v.trim().is_empty()))
            .cloned()
            .unwrap_or_else(|| {
                settings::default_str("ai_chat_model")
                    .unwrap_or("gpt-4o")
                    .to_string()
            })
    }

    /// Update a setting in both the SQLite database and the in-memory cache.
    pub async fn set_setting(&self, key: &str, value: &str) -> sqlx::Result<()> {
        db::set_setting(&self.db_pool, key, value).await?;
        let mut cache = self.settings_cache.write().await;
        cache.insert(key.to_string(), value.to_string());
        Ok(())
    }

    /// Return the active Wrapped recording year for `now_ams`, or `None` if the
    /// current year has reached its `wrapped_unlock_date` cutoff and is frozen.
    /// Reads only from the in-memory settings cache.
    pub async fn wrapped_recording_year(
        &self,
        now_ams: chrono::DateTime<chrono_tz::Tz>,
    ) -> Option<i32> {
        let unlock_date = self.setting_str("wrapped_unlock_date").await;
        wrapped::active_recording_year(now_ams, &unlock_date)
    }

    /// Return the active Wrapped recording year for the current `Europe/Amsterdam` time.
    pub async fn current_wrapped_recording_year(&self) -> Option<i32> {
        self.wrapped_recording_year(now_amsterdam()).await
    }
}

/// Return the current timestamp in the bot's canonical `Europe/Amsterdam` timezone.
pub fn now_amsterdam() -> chrono::DateTime<chrono_tz::Tz> {
    chrono::Utc::now().with_timezone(&chrono_tz::Europe::Amsterdam)
}

/// Check and atomically consume a global cooldown mutex.
///
/// Returns `None` if the action is permitted (recording `Instant::now()`), or
/// `Some(remaining_secs)` if the cooldown window has not yet elapsed.
pub async fn check_cooldown(
    last: &tokio::sync::Mutex<Option<std::time::Instant>>,
    cooldown_secs: u64,
) -> Option<u64> {
    if cooldown_secs == 0 {
        return None;
    }
    let mut guard = last.lock().await;
    if let Some(prev) = *guard {
        let elapsed = prev.elapsed().as_secs();
        if elapsed < cooldown_secs {
            return Some(cooldown_secs.saturating_sub(elapsed).max(1));
        }
    }
    *guard = Some(std::time::Instant::now());
    None
}

/// Build a Discord [`serenity::ActivityData`] from a status type string and message.
pub fn parse_activity(activity_type: &str, message: &str) -> Option<serenity::ActivityData> {
    match activity_type {
        "playing" => Some(serenity::ActivityData::playing(message)),
        "watching" => Some(serenity::ActivityData::watching(message)),
        "listening" => Some(serenity::ActivityData::listening(message)),
        "competing" => Some(serenity::ActivityData::competing(message)),
        "custom" => Some(serenity::ActivityData::custom(message)),
        _ => None,
    }
}

/// Resolve a user's preferred display name: explicit member nick → guild nick cache → global name → username.
pub fn resolve_display_name(
    user: &serenity::User,
    member_nick: Option<&str>,
    guild_nicks: &HashMap<u64, String>,
) -> String {
    member_nick
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .or_else(|| guild_nicks.get(&user.id.get()).cloned())
        .or_else(|| {
            user.global_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_else(|| user.name.clone())
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// An error whose message is intended to be shown to the end user verbatim
/// (e.g. "You are not authorized"). The error handler shows a generic message
/// for any error that is *not* a `UserError`, so internal failures (database
/// errors, parse errors, …) never leak their raw text into chat.
#[derive(Debug)]
pub struct UserError(pub String);

impl std::fmt::Display for UserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UserError {}

/// Build a user-facing [`UserError`] as a boxed [`Error`].
pub fn user_error(msg: impl Into<String>) -> Error {
    Box::new(UserError(msg.into()))
}

/// Centralized factory for consistent bot embed styling (HealthyBot Yellow).
pub fn create_embed(title: &str) -> serenity::builder::CreateEmbed {
    create_embed_with_color(title, 0xFFFF00)
}

/// Centralized factory for consistent bot embed styling with a custom accent color.
pub fn create_embed_with_color(title: &str, color: u32) -> serenity::builder::CreateEmbed {
    serenity::builder::CreateEmbed::new()
        .title(title)
        .color(color)
        .footer(serenity::builder::CreateEmbedFooter::new("Healthy Bot"))
}

/// Allowed-mentions policy for bot messages: allows user mentions (`<@id>`),
/// while blocking `@everyone`, `@here`, and role pings.
pub fn safe_allowed_mentions() -> serenity::builder::CreateAllowedMentions {
    serenity::builder::CreateAllowedMentions::new().all_users(true)
}

/// Allowed-mentions policy that suppresses all pings (used for silent admin/memory confirmations).
pub fn no_allowed_mentions() -> serenity::builder::CreateAllowedMentions {
    serenity::builder::CreateAllowedMentions::new().empty_users()
}

/// Truncate `s` to at most `max` characters (Unicode scalar values, which is how
/// Discord counts), appending '…' if it was shortened. Discord rejects an entire
/// embed/message when any field exceeds its limit (field name 256, field value
/// 1024, channel name 100, …), so user-controlled strings must pass through here
/// before being placed into one. Borrows when no truncation is needed.
pub fn truncate_str(s: &str, max: usize) -> std::borrow::Cow<'_, str> {
    if s.chars().count() <= max {
        std::borrow::Cow::Borrowed(s)
    } else {
        // Reserve one character for the ellipsis so the result fits within `max`.
        let kept: String = s.chars().take(max.saturating_sub(1)).collect();
        std::borrow::Cow::Owned(format!("{}…", kept))
    }
}

/// Split `content` into consecutive chunks each at most `limit` bytes long,
/// without ever splitting a UTF-8 codepoint. Discord rejects any single message
/// longer than 2000 characters, so long replies must be sent as several
/// messages. Chunks borrow from `content`; an empty input yields no chunks.
///
/// `limit` is a byte bound. Since a byte count is always >= the character count,
/// a 2000-byte chunk never exceeds Discord's 2000-character limit.
pub fn split_message(content: &str, limit: usize) -> Vec<&str> {
    if content.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < content.len() {
        let mut end = std::cmp::min(start + limit, content.len());
        // Walk back to the nearest char boundary so we never slice a codepoint.
        while end > start && !content.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            // `limit` is smaller than this character's UTF-8 byte length; advance
            // by one character to guarantee forward progress.
            if let Some(ch) = content[start..].chars().next() {
                end = start + ch.len_utf8();
            } else {
                break;
            }
        }
        chunks.push(&content[start..end]);
        start = end;
    }
    chunks
}
