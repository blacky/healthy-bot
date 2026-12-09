//! SQLite persistence layer: row structs and typed SQLx query helpers for
//! users, reminders, settings, user memory facts, API usage, and tags.

use crate::settings;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqlitePool;

#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct User {
    pub discord_id: String,
    pub authorized: bool,
    pub role: String,
    pub last_message: Option<i64>,
}

impl User {
    pub fn last_message_utc(&self) -> Option<DateTime<Utc>> {
        self.last_message.map(to_utc)
    }
}

#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct Reminder {
    pub id: i64,
    pub message: String,
    pub date: i64,
    pub owner_discord_id: String,
}

impl Reminder {
    pub fn date_utc(&self) -> DateTime<Utc> {
        to_utc(self.date)
    }
}

pub fn to_utc(ts: i64) -> DateTime<Utc> {
    if ts > 10_000_000_000 {
        // Assume milliseconds
        DateTime::from_timestamp(ts / 1000, (ts % 1000) as u32 * 1_000_000).unwrap_or_default()
    } else {
        // Assume seconds
        DateTime::from_timestamp(ts, 0).unwrap_or_default()
    }
}

#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct Setting {
    pub k: String,
    pub v: String,
}

pub async fn get_setting(pool: &SqlitePool, key: &str) -> Option<String> {
    sqlx::query_as::<_, Setting>("SELECT k, v FROM setting WHERE k = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .map(|s| s.v)
}

pub async fn set_setting(pool: &SqlitePool, key: &str, value: &str) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO setting (k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = ?")
        .bind(key)
        .bind(value)
        .bind(value)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn get_all_settings(pool: &SqlitePool) -> sqlx::Result<Vec<Setting>> {
    sqlx::query_as::<_, Setting>("SELECT k, v FROM setting")
        .fetch_all(pool)
        .await
}

pub async fn delete_legacy_settings(pool: &SqlitePool) -> sqlx::Result<u64> {
    let res =
        sqlx::query("DELETE FROM setting WHERE k LIKE 'food_%' OR k = 'bday_announce_channel'")
            .execute(pool)
            .await?;
    Ok(res.rows_affected())
}

/// Read a known string setting from SQLite, falling back to its canonical default in [`settings::KNOWN_SETTINGS`].
pub async fn get_setting_or_default(pool: &SqlitePool, key: &str) -> String {
    get_setting(pool, key)
        .await
        .unwrap_or_else(|| settings::default_str(key).unwrap_or("").to_string())
}

/// Read a known `u64` setting from SQLite, falling back to its canonical default.
pub async fn get_setting_u64_or_default(pool: &SqlitePool, key: &str) -> u64 {
    let default = settings::default_u64(key, 0);
    get_setting(pool, key)
        .await
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Read a known `u32` setting from SQLite, falling back to its canonical default.
pub async fn get_setting_u32_or_default(pool: &SqlitePool, key: &str) -> u32 {
    let default = settings::default_u32(key, 0);
    get_setting(pool, key)
        .await
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Read a known boolean setting from SQLite, falling back to its canonical default.
pub async fn get_setting_bool_or_default(pool: &SqlitePool, key: &str) -> bool {
    let default = settings::default_bool(key, false);
    get_setting(pool, key)
        .await
        .map(|v| settings::parse_bool(&v, default))
        .unwrap_or(default)
}

/// Resolve a feature-specific OpenAI model setting from SQLite, falling back to
/// `"ai_chat_model"` and its canonical default.
pub async fn resolve_model(pool: &SqlitePool, override_key: &str) -> String {
    if let Some(m) = get_setting(pool, override_key)
        .await
        .filter(|v| !v.trim().is_empty())
    {
        return m;
    }
    get_setting(pool, "ai_chat_model")
        .await
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| {
            settings::default_str("ai_chat_model")
                .unwrap_or("gpt-4o")
                .to_string()
        })
}

pub async fn get_user(pool: &SqlitePool, discord_id: &str) -> Option<User> {
    sqlx::query_as::<_, User>("SELECT * FROM users WHERE discord_id = ?")
        .bind(discord_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

pub async fn create_user_if_not_exists(pool: &SqlitePool, discord_id: &str) -> sqlx::Result<()> {
    sqlx::query("INSERT OR IGNORE INTO users (discord_id, authorized, role) VALUES (?, ?, ?)")
        .bind(discord_id)
        .bind(false)
        .bind("USER")
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update_last_message(
    pool: &SqlitePool,
    discord_id: &str,
    time: DateTime<Utc>,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE users SET last_message = ? WHERE discord_id = ?")
        .bind(time.timestamp_millis())
        .bind(discord_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Insert a user if missing and update `last_message` in a single atomic query.
pub async fn upsert_user_last_message(
    pool: &SqlitePool,
    discord_id: &str,
    time: DateTime<Utc>,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO users (discord_id, authorized, role, last_message) VALUES (?, 0, 'USER', ?) \
         ON CONFLICT(discord_id) DO UPDATE SET last_message = excluded.last_message",
    )
    .bind(discord_id)
    .bind(time.timestamp_millis())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn toggle_user_authorized(pool: &SqlitePool, discord_id: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE users SET authorized = NOT authorized WHERE discord_id = ?")
        .bind(discord_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_user(pool: &SqlitePool, discord_id: &str) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM users WHERE discord_id = ?")
        .bind(discord_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn get_inactive_users(pool: &SqlitePool, limit: i64) -> sqlx::Result<Vec<User>> {
    sqlx::query_as::<_, User>("SELECT * FROM users ORDER BY last_message ASC LIMIT ?")
        .bind(limit)
        .fetch_all(pool)
        .await
}

pub async fn get_reminder(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<Reminder>> {
    sqlx::query_as::<_, Reminder>("SELECT * FROM reminder WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn get_all_reminders(pool: &SqlitePool) -> sqlx::Result<Vec<Reminder>> {
    sqlx::query_as::<_, Reminder>("SELECT * FROM reminder")
        .fetch_all(pool)
        .await
}

pub async fn get_all_reminders_ordered(pool: &SqlitePool) -> sqlx::Result<Vec<Reminder>> {
    sqlx::query_as::<_, Reminder>("SELECT * FROM reminder ORDER BY date ASC")
        .fetch_all(pool)
        .await
}

pub async fn get_user_reminders(
    pool: &SqlitePool,
    owner_discord_id: &str,
) -> sqlx::Result<Vec<Reminder>> {
    sqlx::query_as::<_, Reminder>("SELECT * FROM reminder WHERE owner_discord_id = ?")
        .bind(owner_discord_id)
        .fetch_all(pool)
        .await
}

pub async fn create_reminder(
    pool: &SqlitePool,
    message: &str,
    date_ms: i64,
    owner_discord_id: &str,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO reminder (message, date, owner_discord_id) VALUES (?, ?, ?)")
        .bind(message)
        .bind(date_ms)
        .bind(owner_discord_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_reminder(pool: &SqlitePool, id: i64) -> sqlx::Result<bool> {
    let res = sqlx::query("DELETE FROM reminder WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct UserFact {
    pub id: i64,
    pub discord_id: String,
    pub fact: String,
    pub created_at: i64,
    pub source: String,
    pub updated_at: Option<i64>,
}

/// A user's stored facts, oldest first (creation order).
pub async fn get_facts(pool: &SqlitePool, discord_id: &str) -> Vec<UserFact> {
    sqlx::query_as::<_, UserFact>(
        "SELECT id, discord_id, fact, created_at, source, updated_at FROM user_fact WHERE discord_id = ? ORDER BY id ASC",
    )
    .bind(discord_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

/// Fetch stored facts for multiple users in a single query, grouped by `discord_id`
/// in creation order (`id ASC`).
pub async fn get_facts_for_users(
    pool: &SqlitePool,
    discord_ids: &[String],
) -> std::collections::HashMap<String, Vec<UserFact>> {
    let mut map: std::collections::HashMap<String, Vec<UserFact>> =
        std::collections::HashMap::new();
    if discord_ids.is_empty() {
        return map;
    }
    let placeholders = vec!["?"; discord_ids.len()].join(", ");
    let sql = format!(
        "SELECT id, discord_id, fact, created_at, source, updated_at FROM user_fact \
         WHERE discord_id IN ({}) ORDER BY id ASC",
        placeholders
    );
    let mut q = sqlx::query_as::<_, UserFact>(&sql);
    for id in discord_ids {
        q = q.bind(id);
    }
    if let Ok(rows) = q.fetch_all(pool).await {
        for row in rows {
            map.entry(row.discord_id.clone()).or_default().push(row);
        }
    }
    map
}

/// List all distinct `discord_id`s that currently have at least one stored fact.
pub async fn get_users_with_facts(pool: &SqlitePool) -> sqlx::Result<Vec<String>> {
    let rows = sqlx::query_as::<_, (String,)>(
        "SELECT DISTINCT discord_id FROM user_fact ORDER BY discord_id ASC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Insert an auto-extracted fact, ignoring exact duplicates (enforced by the unique index).
/// Returns true if a new fact was inserted, false if it already existed.
pub async fn add_fact(
    pool: &SqlitePool,
    discord_id: &str,
    fact: &str,
    created_at: i64,
) -> sqlx::Result<bool> {
    add_fact_with_source(pool, discord_id, fact, created_at, "auto").await
}

/// Insert a fact with an explicit source (`"auto"` or `"manual"`), ignoring exact duplicates.
/// Returns true if a new fact was inserted, false if it already existed.
pub async fn add_fact_with_source(
    pool: &SqlitePool,
    discord_id: &str,
    fact: &str,
    created_at: i64,
    source: &str,
) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "INSERT OR IGNORE INTO user_fact (discord_id, fact, created_at, source) VALUES (?, ?, ?, ?)",
    )
    .bind(discord_id)
    .bind(fact)
    .bind(created_at)
    .bind(source)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Update an existing fact's text and `updated_at` timestamp.
/// When `allow_manual` is false, rows with `source = 'manual'` are protected and will not be modified.
/// Uses `UPDATE OR IGNORE` so colliding with an existing identical fact returns `Ok(false)` instead of an error.
pub async fn update_fact(
    pool: &SqlitePool,
    discord_id: &str,
    fact_id: i64,
    new_fact: &str,
    updated_at: i64,
    allow_manual: bool,
) -> sqlx::Result<bool> {
    let sql = if allow_manual {
        "UPDATE OR IGNORE user_fact SET fact = ?, updated_at = ? WHERE id = ? AND discord_id = ?"
    } else {
        "UPDATE OR IGNORE user_fact SET fact = ?, updated_at = ? WHERE id = ? AND discord_id = ? AND source = 'auto'"
    };
    let res = sqlx::query(sql)
        .bind(new_fact)
        .bind(updated_at)
        .bind(fact_id)
        .bind(discord_id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

/// Delete a single fact owned by `discord_id`. Returns true if a row was removed
/// (the ownership check means another user's id can never delete it).
pub async fn delete_fact(pool: &SqlitePool, discord_id: &str, fact_id: i64) -> bool {
    sqlx::query("DELETE FROM user_fact WHERE id = ? AND discord_id = ?")
        .bind(fact_id)
        .bind(discord_id)
        .execute(pool)
        .await
        .map(|r| r.rows_affected() > 0)
        .unwrap_or(false)
}

/// Delete a single auto-extracted fact owned by `discord_id`. Manual facts are protected.
pub async fn delete_auto_fact(pool: &SqlitePool, discord_id: &str, fact_id: i64) -> bool {
    sqlx::query("DELETE FROM user_fact WHERE id = ? AND discord_id = ? AND source = 'auto'")
        .bind(fact_id)
        .bind(discord_id)
        .execute(pool)
        .await
        .map(|r| r.rows_affected() > 0)
        .unwrap_or(false)
}

/// Delete multiple facts owned by `discord_id`. Returns how many rows were removed.
pub async fn delete_facts_by_ids(
    pool: &SqlitePool,
    discord_id: &str,
    fact_ids: &[i64],
) -> sqlx::Result<u64> {
    if fact_ids.is_empty() {
        return Ok(0);
    }
    let mut query = String::from("DELETE FROM user_fact WHERE discord_id = ? AND id IN (");
    for (i, _) in fact_ids.iter().enumerate() {
        if i > 0 {
            query.push_str(", ");
        }
        query.push('?');
    }
    query.push(')');
    let mut q = sqlx::query(&query).bind(discord_id);
    for &id in fact_ids {
        q = q.bind(id);
    }
    let res = q.execute(pool).await?;
    Ok(res.rows_affected())
}

/// Delete all of a user's facts, returning how many were removed.
pub async fn clear_facts(pool: &SqlitePool, discord_id: &str) -> sqlx::Result<u64> {
    let r = sqlx::query("DELETE FROM user_fact WHERE discord_id = ?")
        .bind(discord_id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected())
}

/// Keep only the `max` newest auto-extracted facts for a user, deleting any older overflow.
/// Manual facts (`source = 'manual'`) are never pruned automatically.
pub async fn prune_facts(pool: &SqlitePool, discord_id: &str, max: u32) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM user_fact WHERE discord_id = ? AND source = 'auto' AND id NOT IN \
         (SELECT id FROM user_fact WHERE discord_id = ? AND source = 'auto' \
          ORDER BY COALESCE(updated_at, created_at) DESC, id DESC LIMIT ?)",
    )
    .bind(discord_id)
    .bind(discord_id)
    .bind(max as i64)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_opt_out(pool: &SqlitePool, discord_id: &str, opt_out: bool) -> sqlx::Result<()> {
    sqlx::query("UPDATE users SET memory_opt_out = ? WHERE discord_id = ?")
        .bind(opt_out)
        .bind(discord_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn is_opted_out(pool: &SqlitePool, discord_id: &str) -> bool {
    sqlx::query_as::<_, (bool,)>("SELECT memory_opt_out FROM users WHERE discord_id = ?")
        .bind(discord_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .map(|(v,)| v)
        .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ApiUsage {
    pub user_id: String,
    pub chat_tokens: i64,
    pub memory_tokens: i64,
    pub is_restricted: bool,
}

pub async fn is_user_restricted(pool: &SqlitePool, user_id: &str) -> bool {
    sqlx::query_as::<_, (bool,)>("SELECT is_restricted FROM api_usage WHERE user_id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .map(|(v,)| v)
        .unwrap_or(false)
}

pub async fn record_chat_tokens(pool: &SqlitePool, user_id: &str, tokens: u32) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO api_usage (user_id, chat_tokens, is_restricted) VALUES (?, ?, false) \
         ON CONFLICT(user_id) DO UPDATE SET chat_tokens = chat_tokens + excluded.chat_tokens",
    )
    .bind(user_id)
    .bind(tokens as i64)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_memory_tokens(
    pool: &SqlitePool,
    user_id: &str,
    tokens: u32,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO api_usage (user_id, memory_tokens, is_restricted) VALUES (?, ?, false) \
         ON CONFLICT(user_id) DO UPDATE SET memory_tokens = memory_tokens + excluded.memory_tokens",
    )
    .bind(user_id)
    .bind(tokens as i64)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_user_restricted(
    pool: &SqlitePool,
    user_id: &str,
    restricted: bool,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO api_usage (user_id, is_restricted) VALUES (?, ?) \
         ON CONFLICT(user_id) DO UPDATE SET is_restricted = excluded.is_restricted",
    )
    .bind(user_id)
    .bind(restricted)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_usage_leaderboard(pool: &SqlitePool, limit: u32) -> sqlx::Result<Vec<ApiUsage>> {
    sqlx::query_as::<_, ApiUsage>(
        "SELECT user_id, chat_tokens, memory_tokens, is_restricted FROM api_usage \
         ORDER BY (chat_tokens + memory_tokens) DESC LIMIT ?",
    )
    .bind(limit as i64)
    .fetch_all(pool)
    .await
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Tag {
    pub id: String,
    pub server_id: String,
    pub name: String,
    pub name_normalized: String,
    pub content: String,
    pub asset_filename: Option<String>,
    pub author_id: String,
    pub author_name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub uses: i64,
}

pub async fn get_tag(pool: &SqlitePool, server_id: &str, name: &str) -> Option<Tag> {
    let name_norm = name.trim().to_lowercase();
    sqlx::query_as::<_, Tag>(
        "SELECT id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses \
         FROM tags WHERE server_id = ? AND name_normalized = ?",
    )
    .bind(server_id)
    .bind(name_norm)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

pub async fn search_tag_names(
    pool: &SqlitePool,
    server_id: &str,
    query: &str,
    limit: u32,
) -> Vec<String> {
    let query_norm = format!("{}%", escape_like_pattern(&query.trim().to_lowercase()));
    sqlx::query_as::<_, (String,)>(
        "SELECT name FROM tags WHERE server_id = ? AND name_normalized LIKE ? ESCAPE '\\' ORDER BY uses DESC LIMIT ?",
    )
    .bind(server_id)
    .bind(query_norm)
    .bind(limit as i64)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|(n,)| n)
    .collect()
}

pub async fn create_tag(pool: &SqlitePool, tag: &Tag) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO tags (id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&tag.id)
    .bind(&tag.server_id)
    .bind(&tag.name)
    .bind(&tag.name_normalized)
    .bind(&tag.content)
    .bind(&tag.asset_filename)
    .bind(&tag.author_id)
    .bind(&tag.author_name)
    .bind(tag.created_at)
    .bind(tag.last_used_at)
    .bind(tag.uses)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn update_tag(
    pool: &SqlitePool,
    tag_id: &str,
    new_content: &str,
    new_asset: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE tags SET content = ?, asset_filename = ? WHERE id = ?")
        .bind(new_content)
        .bind(new_asset)
        .bind(tag_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_tag(pool: &SqlitePool, tag_id: &str) -> sqlx::Result<bool> {
    let r = sqlx::query("DELETE FROM tags WHERE id = ?")
        .bind(tag_id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() > 0)
}

pub async fn increment_tag_uses(pool: &SqlitePool, tag_id: &str, used_at: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE tags SET uses = uses + 1, last_used_at = ? WHERE id = ?")
        .bind(used_at)
        .bind(tag_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn list_tags(
    pool: &SqlitePool,
    server_id: &str,
    offset: u32,
    limit: u32,
) -> sqlx::Result<Vec<Tag>> {
    sqlx::query_as::<_, Tag>(
        "SELECT id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses \
         FROM tags WHERE server_id = ? ORDER BY uses DESC, name_normalized ASC LIMIT ? OFFSET ?",
    )
    .bind(server_id)
    .bind(limit as i64)
    .bind(offset as i64)
    .fetch_all(pool)
    .await
}

pub async fn count_tags(pool: &SqlitePool, server_id: &str) -> sqlx::Result<i64> {
    let row = sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM tags WHERE server_id = ?")
        .bind(server_id)
        .fetch_one(pool)
        .await?;
    Ok(row.0)
}

pub async fn get_random_tag(pool: &SqlitePool, server_id: &str) -> Option<Tag> {
    sqlx::query_as::<_, Tag>(
        "SELECT id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses \
         FROM tags WHERE server_id = ? ORDER BY RANDOM() LIMIT 1",
    )
    .bind(server_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

pub async fn rename_tag(pool: &SqlitePool, tag_id: &str, new_name: &str) -> sqlx::Result<()> {
    let new_name_norm = new_name.trim().to_lowercase();
    sqlx::query("UPDATE tags SET name = ?, name_normalized = ? WHERE id = ?")
        .bind(new_name)
        .bind(new_name_norm)
        .bind(tag_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn list_tags_by_author(
    pool: &SqlitePool,
    server_id: &str,
    author_id: &str,
    offset: u32,
    limit: u32,
) -> sqlx::Result<Vec<Tag>> {
    sqlx::query_as::<_, Tag>(
        "SELECT id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses \
         FROM tags WHERE server_id = ? AND author_id = ? ORDER BY uses DESC, name_normalized ASC LIMIT ? OFFSET ?",
    )
    .bind(server_id)
    .bind(author_id)
    .bind(limit as i64)
    .bind(offset as i64)
    .fetch_all(pool)
    .await
}

pub async fn count_tags_by_author(
    pool: &SqlitePool,
    server_id: &str,
    author_id: &str,
) -> sqlx::Result<i64> {
    let row = sqlx::query_as::<_, (i64,)>(
        "SELECT COUNT(*) FROM tags WHERE server_id = ? AND author_id = ?",
    )
    .bind(server_id)
    .bind(author_id)
    .fetch_one(pool)
    .await?;
    Ok(row.0)
}

pub async fn search_tags(
    pool: &SqlitePool,
    server_id: &str,
    query: &str,
    author_id: Option<&str>,
    limit: u32,
) -> sqlx::Result<Vec<Tag>> {
    let pattern = format!("%{}%", escape_like_pattern(&query.trim().to_lowercase()));
    let sql = if author_id.is_some() {
        "SELECT id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses \
         FROM tags WHERE server_id = ? AND author_id = ? AND name_normalized LIKE ? ESCAPE '\\' \
         ORDER BY uses DESC, name_normalized ASC LIMIT ?"
    } else {
        "SELECT id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses \
         FROM tags WHERE server_id = ? AND name_normalized LIKE ? ESCAPE '\\' \
         ORDER BY uses DESC, name_normalized ASC LIMIT ?"
    };
    let mut q = sqlx::query_as::<_, Tag>(sql).bind(server_id);
    if let Some(aid) = author_id {
        q = q.bind(aid);
    }
    q.bind(&pattern).bind(limit as i64).fetch_all(pool).await
}

/// Safely resolve `filename` inside `assets_dir`, rejecting any path traversal
/// (`..`, slashes, absolute paths, or drive prefixes).
pub fn safe_asset_path(assets_dir: &std::path::Path, filename: &str) -> Option<std::path::PathBuf> {
    if filename.is_empty() || filename.contains('/') || filename.contains('\\') {
        return None;
    }
    let mut components = std::path::Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => Some(assets_dir.join(name)),
        _ => None,
    }
}

pub async fn is_asset_used_elsewhere(
    pool: &SqlitePool,
    asset_filename: &str,
    excluded_tag_id: &str,
) -> sqlx::Result<bool> {
    let row = sqlx::query_as::<_, (i64,)>(
        "SELECT COUNT(*) FROM tags WHERE asset_filename = ? AND id != ?",
    )
    .bind(asset_filename)
    .bind(excluded_tag_id)
    .fetch_one(pool)
    .await?;
    Ok(row.0 > 0)
}

/// Delete an asset file from disk if it is no longer referenced by any other tag in the database.
pub async fn delete_tag_asset_if_unused(
    pool: &SqlitePool,
    filename: &str,
    excluded_tag_id: &str,
    assets_dir: &std::path::Path,
) {
    let Some(path) = safe_asset_path(assets_dir, filename) else {
        log::warn!("Refusing to delete unsafe asset filename: {:?}", filename);
        return;
    };
    if !is_asset_used_elsewhere(pool, filename, excluded_tag_id)
        .await
        .unwrap_or(true)
    {
        let _ = tokio::fs::remove_file(path).await;
    }
}

pub async fn export_all_tags(
    pool: &SqlitePool,
    server_id: &str,
    author_id: Option<&str>,
) -> sqlx::Result<Vec<Tag>> {
    let sql = if author_id.is_some() {
        "SELECT id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses \
         FROM tags WHERE server_id = ? AND author_id = ? ORDER BY name_normalized ASC"
    } else {
        "SELECT id, server_id, name, name_normalized, content, asset_filename, author_id, author_name, created_at, last_used_at, uses \
         FROM tags WHERE server_id = ? ORDER BY name_normalized ASC"
    };
    let mut q = sqlx::query_as::<_, Tag>(sql).bind(server_id);
    if let Some(aid) = author_id {
        q = q.bind(aid);
    }
    q.fetch_all(pool).await
}

pub async fn delete_all_tags(
    pool: &SqlitePool,
    server_id: &str,
    author_id: Option<&str>,
) -> sqlx::Result<(u64, Vec<Option<String>>)> {
    let select_sql = if author_id.is_some() {
        "SELECT asset_filename FROM tags WHERE server_id = ? AND author_id = ? AND asset_filename IS NOT NULL"
    } else {
        "SELECT asset_filename FROM tags WHERE server_id = ? AND asset_filename IS NOT NULL"
    };
    let mut q_select = sqlx::query_as::<_, (Option<String>,)>(select_sql).bind(server_id);
    if let Some(aid) = author_id {
        q_select = q_select.bind(aid);
    }
    let asset_files: Vec<(Option<String>,)> = q_select.fetch_all(pool).await?;

    let delete_sql = if author_id.is_some() {
        "DELETE FROM tags WHERE server_id = ? AND author_id = ?"
    } else {
        "DELETE FROM tags WHERE server_id = ?"
    };
    let mut q_del = sqlx::query(delete_sql).bind(server_id);
    if let Some(aid) = author_id {
        q_del = q_del.bind(aid);
    }
    let count = q_del.execute(pool).await?.rows_affected();

    Ok((count, asset_files.into_iter().map(|(f,)| f).collect()))
}

pub async fn get_all_asset_filenames(
    pool: &SqlitePool,
) -> sqlx::Result<std::collections::HashSet<String>> {
    let rows = sqlx::query_as::<_, (String,)>(
        "SELECT DISTINCT asset_filename FROM tags WHERE asset_filename IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(f,)| f).collect())
}

pub async fn seed_tags_from_file_if_present(
    pool: &SqlitePool,
) -> Result<Option<std::path::PathBuf>, String> {
    let candidate_paths = if let Ok(custom) = std::env::var("TAG_SEED_FILE") {
        vec![std::path::PathBuf::from(custom)]
    } else {
        vec![
            std::path::PathBuf::from("/healthybot/data/tags_seed.sql"),
            std::path::PathBuf::from("/healthybot/data/seed.sql"),
            std::path::PathBuf::from("data/tags_seed.sql"),
            std::path::PathBuf::from("data/seed.sql"),
        ]
    };

    for path in candidate_paths {
        if path.is_file() {
            log::info!("Found tag seed SQL at {}; applying...", path.display());
            let sql_content = tokio::fs::read_to_string(&path)
                .await
                .map_err(|e| e.to_string())?;
            sqlx::raw_sql(&sql_content)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
            log::info!(
                "Successfully seeded tags from {}. Removing seed file...",
                path.display()
            );
            if let Err(e) = tokio::fs::remove_file(&path).await {
                log::warn!("Could not remove seed file {}: {}", path.display(), e);
            }
            return Ok(Some(path));
        }
    }
    Ok(None)
}

pub const WRAPPED_TABLES: [&str; 6] = [
    "user_yearly_stats",
    "user_monthly_stats",
    "user_hourly_stats",
    "user_yearly_words",
    "user_yearly_channel_stats",
    "wrapped_cache",
];

#[derive(Debug, Clone)]
pub struct HealthReport {
    pub db_ping_ms: u128,
    pub journal_mode: String,
    pub migrations_applied: i64,
    pub migrations_failed: i64,
    pub latest_migration: Option<(i64, String)>,
    pub missing_wrapped_tables: Vec<&'static str>,
    pub active_wrapped_year: i32,
    pub wrapped_users: i64,
    pub wrapped_messages: i64,
    pub wrapped_words: i64,
    pub wrapped_ai_chats: i64,
    pub wrapped_tags_used: i64,
    pub wrapped_reminders_created: i64,
    pub wrapped_cached_blurbs: i64,
    pub wrapped_last_active_date: Option<String>,
    pub total_users: i64,
    pub active_reminders: i64,
    pub total_tags: i64,
    pub markov_pairs: i64,
    pub auto_facts: i64,
    pub manual_facts: i64,
}

impl HealthReport {
    pub fn is_healthy(&self) -> bool {
        self.migrations_failed == 0 && self.missing_wrapped_tables.is_empty()
    }
}

/// Collect a snapshot of database, migration, Wrapped tracking, and core table health.
pub async fn collect_health_report(
    pool: &SqlitePool,
    active_wrapped_year: i32,
) -> sqlx::Result<HealthReport> {
    let ping_start = std::time::Instant::now();
    let _: (i64,) = sqlx::query_as("SELECT 1").fetch_one(pool).await?;
    let db_ping_ms = ping_start.elapsed().as_millis();

    let journal_mode: String = sqlx::query_as::<_, (String,)>("PRAGMA journal_mode")
        .fetch_one(pool)
        .await
        .map(|(m,)| m)
        .unwrap_or_else(|_| "unknown".to_string());

    let (migrations_applied,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM _sqlx_migrations WHERE success = 1")
            .fetch_one(pool)
            .await
            .unwrap_or((0,));
    let (migrations_failed,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM _sqlx_migrations WHERE success = 0")
            .fetch_one(pool)
            .await
            .unwrap_or((0,));
    let latest_migration: Option<(i64, String)> = sqlx::query_as(
        "SELECT version, description FROM _sqlx_migrations \
         WHERE success = 1 ORDER BY version DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let existing_tables: std::collections::HashSet<String> =
        sqlx::query_as::<_, (String,)>("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(pool)
            .await?
            .into_iter()
            .map(|(n,)| n)
            .collect();

    let missing_wrapped_tables: Vec<&'static str> = WRAPPED_TABLES
        .iter()
        .copied()
        .filter(|t| !existing_tables.contains(*t))
        .collect();

    let (
        wrapped_users,
        wrapped_messages,
        wrapped_words,
        wrapped_ai_chats,
        wrapped_tags_used,
        wrapped_reminders_created,
        wrapped_last_active_date,
    ) = if existing_tables.contains("user_yearly_stats") {
        sqlx::query_as::<_, (i64, i64, i64, i64, i64, i64, Option<String>)>(
            "SELECT COUNT(*), \
                    COALESCE(SUM(messages_sent), 0), \
                    COALESCE(SUM(words_sent), 0), \
                    COALESCE(SUM(ai_chats), 0), \
                    COALESCE(SUM(tags_used), 0), \
                    COALESCE(SUM(reminders_created), 0), \
                    MAX(last_active_date) \
             FROM user_yearly_stats WHERE year = ?",
        )
        .bind(active_wrapped_year)
        .fetch_one(pool)
        .await?
    } else {
        (0, 0, 0, 0, 0, 0, None)
    };

    let wrapped_cached_blurbs = if existing_tables.contains("wrapped_cache") {
        sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM wrapped_cache WHERE year = ?")
            .bind(active_wrapped_year)
            .fetch_one(pool)
            .await
            .map(|(c,)| c)
            .unwrap_or(0)
    } else {
        0
    };

    let (total_users,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(pool)
        .await?;
    let (active_reminders,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM reminder")
        .fetch_one(pool)
        .await?;
    let (total_tags,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tags")
        .fetch_one(pool)
        .await?;
    let (markov_pairs,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM markov_model")
        .fetch_one(pool)
        .await?;
    let (auto_facts,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM user_fact WHERE source = 'auto'")
            .fetch_one(pool)
            .await
            .unwrap_or((0,));
    let (manual_facts,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM user_fact WHERE source = 'manual'")
            .fetch_one(pool)
            .await
            .unwrap_or((0,));

    Ok(HealthReport {
        db_ping_ms,
        journal_mode,
        migrations_applied,
        migrations_failed,
        latest_migration,
        missing_wrapped_tables,
        active_wrapped_year,
        wrapped_users,
        wrapped_messages,
        wrapped_words,
        wrapped_ai_chats,
        wrapped_tags_used,
        wrapped_reminders_created,
        wrapped_cached_blurbs,
        wrapped_last_active_date,
        total_users,
        active_reminders,
        total_tags,
        markov_pairs,
        auto_facts,
        manual_facts,
    })
}
