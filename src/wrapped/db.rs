use super::{compute_streak_update, year_cutoff_bounds_ms, WrappedBlurb, WrappedStats};
use chrono::{DateTime, Datelike, Timelike};
use chrono_tz::Tz;
use sqlx::SqlitePool;
use std::collections::HashMap;

/// Record a human message's yearly, monthly, hourly, channel, and word stats
/// in a single SQLite transaction.
#[allow(clippy::too_many_arguments)]
pub async fn record_message_activity(
    pool: &SqlitePool,
    user_id: &str,
    channel_id: &str,
    now_ams: DateTime<Tz>,
    words: i64,
    chars: i64,
    attachments: i64,
    is_reply: bool,
    word_counts: &HashMap<String, i64>,
) -> sqlx::Result<()> {
    let year = now_ams.year();
    let month = now_ams.month() as i64;
    let hour = now_ams.hour() as i64;
    let today = now_ams.date_naive();
    let today_str = today.format("%Y-%m-%d").to_string();
    let reply_inc: i64 = i64::from(is_reply);

    let mut tx = pool.begin().await?;

    let existing: Option<(i64, i64, i64, Option<String>)> = sqlx::query_as(
        "SELECT active_days, current_streak, longest_streak, last_active_date \
         FROM user_yearly_stats WHERE user_id = ? AND year = ?",
    )
    .bind(user_id)
    .bind(year)
    .fetch_optional(&mut *tx)
    .await?;

    let (active_days, current_streak, longest_streak) = match existing {
        Some((ad, cs, ls, last_date)) => {
            compute_streak_update(last_date.as_deref(), today, ad, cs, ls)
        }
        None => (1, 1, 1),
    };

    sqlx::query(
        "INSERT INTO user_yearly_stats \
         (user_id, year, messages_sent, words_sent, chars_sent, attachments_sent, replies_sent, \
          active_days, current_streak, longest_streak, last_active_date) \
         VALUES (?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(user_id, year) DO UPDATE SET \
             messages_sent = messages_sent + 1, \
             words_sent = words_sent + excluded.words_sent, \
             chars_sent = chars_sent + excluded.chars_sent, \
             attachments_sent = attachments_sent + excluded.attachments_sent, \
             replies_sent = replies_sent + excluded.replies_sent, \
             active_days = excluded.active_days, \
             current_streak = excluded.current_streak, \
             longest_streak = excluded.longest_streak, \
             last_active_date = excluded.last_active_date",
    )
    .bind(user_id)
    .bind(year)
    .bind(words)
    .bind(chars)
    .bind(attachments)
    .bind(reply_inc)
    .bind(active_days)
    .bind(current_streak)
    .bind(longest_streak)
    .bind(&today_str)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO user_monthly_stats (user_id, year, month, messages_sent) \
         VALUES (?, ?, ?, 1) \
         ON CONFLICT(user_id, year, month) DO UPDATE SET messages_sent = messages_sent + 1",
    )
    .bind(user_id)
    .bind(year)
    .bind(month)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO user_hourly_stats (user_id, year, hour, messages_sent) \
         VALUES (?, ?, ?, 1) \
         ON CONFLICT(user_id, year, hour) DO UPDATE SET messages_sent = messages_sent + 1",
    )
    .bind(user_id)
    .bind(year)
    .bind(hour)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO user_yearly_channel_stats (user_id, year, channel_id, messages_sent) \
         VALUES (?, ?, ?, 1) \
         ON CONFLICT(user_id, year, channel_id) DO UPDATE SET messages_sent = messages_sent + 1",
    )
    .bind(user_id)
    .bind(year)
    .bind(channel_id)
    .execute(&mut *tx)
    .await?;

    for (word, &count) in word_counts {
        sqlx::query(
            "INSERT INTO user_yearly_words (user_id, year, word, count) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(user_id, year, word) DO UPDATE SET count = count + excluded.count",
        )
        .bind(user_id)
        .bind(year)
        .bind(word)
        .bind(count)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

pub async fn record_ai_chat(
    pool: &SqlitePool,
    user_id: &str,
    year: i32,
    tokens: u32,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, ai_chats, ai_chat_tokens) \
         VALUES (?, ?, 1, ?) \
         ON CONFLICT(user_id, year) DO UPDATE SET \
             ai_chats = ai_chats + 1, \
             ai_chat_tokens = ai_chat_tokens + excluded.ai_chat_tokens",
    )
    .bind(user_id)
    .bind(year)
    .bind(tokens as i64)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_memory_tokens_yearly(
    pool: &SqlitePool,
    user_id: &str,
    year: i32,
    tokens: u32,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, ai_memory_tokens) \
         VALUES (?, ?, ?) \
         ON CONFLICT(user_id, year) DO UPDATE SET \
             ai_memory_tokens = ai_memory_tokens + excluded.ai_memory_tokens",
    )
    .bind(user_id)
    .bind(year)
    .bind(tokens as i64)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_markov_call(
    pool: &SqlitePool,
    caller_id: &str,
    target_id: &str,
    year: i32,
) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, markov_calls_made) \
         VALUES (?, ?, 1) \
         ON CONFLICT(user_id, year) DO UPDATE SET markov_calls_made = markov_calls_made + 1",
    )
    .bind(caller_id)
    .bind(year)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, markov_calls_received) \
         VALUES (?, ?, 1) \
         ON CONFLICT(user_id, year) DO UPDATE SET markov_calls_received = markov_calls_received + 1",
    )
    .bind(target_id)
    .bind(year)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(())
}

pub async fn record_tldr_call(
    pool: &SqlitePool,
    user_id: &str,
    year: i32,
    tokens: u32,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, tldr_calls, ai_chat_tokens) \
         VALUES (?, ?, 1, ?) \
         ON CONFLICT(user_id, year) DO UPDATE SET \
             tldr_calls = tldr_calls + 1, \
             ai_chat_tokens = ai_chat_tokens + excluded.ai_chat_tokens",
    )
    .bind(user_id)
    .bind(year)
    .bind(tokens as i64)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_tag_use(pool: &SqlitePool, user_id: &str, year: i32) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, tags_used) \
         VALUES (?, ?, 1) \
         ON CONFLICT(user_id, year) DO UPDATE SET tags_used = tags_used + 1",
    )
    .bind(user_id)
    .bind(year)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_tag_create(pool: &SqlitePool, user_id: &str, year: i32) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, tags_created) \
         VALUES (?, ?, 1) \
         ON CONFLICT(user_id, year) DO UPDATE SET tags_created = tags_created + 1",
    )
    .bind(user_id)
    .bind(year)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_reminder_create(
    pool: &SqlitePool,
    user_id: &str,
    year: i32,
    count: i64,
) -> sqlx::Result<()> {
    if count <= 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, reminders_created) \
         VALUES (?, ?, ?) \
         ON CONFLICT(user_id, year) DO UPDATE SET \
             reminders_created = reminders_created + excluded.reminders_created",
    )
    .bind(user_id)
    .bind(year)
    .bind(count)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_chime_received(
    pool: &SqlitePool,
    user_id: &str,
    year: i32,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO user_yearly_stats (user_id, year, chimes_received) \
         VALUES (?, ?, 1) \
         ON CONFLICT(user_id, year) DO UPDATE SET chimes_received = chimes_received + 1",
    )
    .bind(user_id)
    .bind(year)
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct YearlyRow {
    messages_sent: i64,
    words_sent: i64,
    chars_sent: i64,
    attachments_sent: i64,
    replies_sent: i64,
    active_days: i64,
    longest_streak: i64,
    ai_chats: i64,
    ai_chat_tokens: i64,
    ai_memory_tokens: i64,
    markov_calls_made: i64,
    markov_calls_received: i64,
    tldr_calls: i64,
    tags_used: i64,
    tags_created: i64,
    reminders_created: i64,
    chimes_received: i64,
}

/// Fetch full year-scoped Wrapped stats for `user_id` in `year`.
/// Returns `Ok(None)` if the user has no recorded row for `year`.
pub async fn fetch_wrapped_stats(
    pool: &SqlitePool,
    user_id: &str,
    year: i32,
    unlock_date_setting: &str,
) -> sqlx::Result<Option<WrappedStats>> {
    let row = sqlx::query_as::<_, YearlyRow>(
        "SELECT messages_sent, words_sent, chars_sent, attachments_sent, replies_sent, \
                active_days, longest_streak, ai_chats, ai_chat_tokens, ai_memory_tokens, \
                markov_calls_made, markov_calls_received, tldr_calls, tags_used, tags_created, \
                reminders_created, chimes_received \
         FROM user_yearly_stats WHERE user_id = ? AND year = ?",
    )
    .bind(user_id)
    .bind(year)
    .fetch_optional(pool)
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };

    // Server rank by messages sent in `year`
    let (higher_msgs,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM user_yearly_stats WHERE year = ? AND messages_sent > ?",
    )
    .bind(year)
    .bind(row.messages_sent)
    .fetch_one(pool)
    .await?;

    let (total_ranked_users,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM user_yearly_stats WHERE year = ? AND messages_sent > 0",
    )
    .bind(year)
    .fetch_one(pool)
    .await?;

    let user_ai_tokens = row.ai_chat_tokens + row.ai_memory_tokens;
    let ai_token_rank = if user_ai_tokens > 0 {
        let (higher_tokens,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM user_yearly_stats \
             WHERE year = ? AND (ai_chat_tokens + ai_memory_tokens) > ?",
        )
        .bind(year)
        .bind(user_ai_tokens)
        .fetch_one(pool)
        .await?;
        Some(higher_tokens + 1)
    } else {
        None
    };

    // Monthly breakdown
    let monthly_rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT month, messages_sent FROM user_monthly_stats WHERE user_id = ? AND year = ?",
    )
    .bind(user_id)
    .bind(year)
    .fetch_all(pool)
    .await?;
    let mut monthly_messages = [0i64; 12];
    for (m, c) in monthly_rows {
        if (1..=12).contains(&m) {
            monthly_messages[(m - 1) as usize] = c;
        }
    }

    // Hourly breakdown
    let hourly_rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT hour, messages_sent FROM user_hourly_stats WHERE user_id = ? AND year = ?",
    )
    .bind(user_id)
    .bind(year)
    .fetch_all(pool)
    .await?;
    let mut hourly_messages = [0i64; 24];
    for (h, c) in hourly_rows {
        if (0..=23).contains(&h) {
            hourly_messages[h as usize] = c;
        }
    }

    // Top 5 words
    let top_words: Vec<(String, i64)> = sqlx::query_as(
        "SELECT word, count FROM user_yearly_words \
         WHERE user_id = ? AND year = ? \
         ORDER BY count DESC, word ASC LIMIT 5",
    )
    .bind(user_id)
    .bind(year)
    .fetch_all(pool)
    .await?;

    // Favorite channel
    let fav_channel: Option<(String, i64)> = sqlx::query_as(
        "SELECT channel_id, messages_sent FROM user_yearly_channel_stats \
         WHERE user_id = ? AND year = ? \
         ORDER BY messages_sent DESC LIMIT 1",
    )
    .bind(user_id)
    .bind(year)
    .fetch_optional(pool)
    .await?;

    // Facts learned in `year` up to the cutoff date (Europe/Amsterdam bounds).
    // `user_fact.created_at` is stored in Unix milliseconds (with a legacy seconds fallback).
    let (year_start_ms, year_end_ms) = year_cutoff_bounds_ms(year, unlock_date_setting);
    let year_start_s = year_start_ms / 1000;
    let year_end_s = year_end_ms / 1000;

    let (facts_learned,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM user_fact \
         WHERE discord_id = ? \
           AND ((created_at >= ? AND created_at < ?) \
             OR (created_at < 10000000000 AND created_at >= ? AND created_at < ?))",
    )
    .bind(user_id)
    .bind(year_start_ms)
    .bind(year_end_ms)
    .bind(year_start_s)
    .bind(year_end_s)
    .fetch_one(pool)
    .await?;

    let (favorite_channel_id, favorite_channel_messages) = match fav_channel {
        Some((cid, cnt)) => (Some(cid), cnt),
        None => (None, 0),
    };

    Ok(Some(WrappedStats {
        user_id: user_id.to_string(),
        year,
        messages_sent: row.messages_sent,
        words_sent: row.words_sent,
        chars_sent: row.chars_sent,
        attachments_sent: row.attachments_sent,
        replies_sent: row.replies_sent,
        active_days: row.active_days,
        longest_streak: row.longest_streak,
        ai_chats: row.ai_chats,
        ai_chat_tokens: row.ai_chat_tokens,
        ai_memory_tokens: row.ai_memory_tokens,
        markov_calls_made: row.markov_calls_made,
        markov_calls_received: row.markov_calls_received,
        tldr_calls: row.tldr_calls,
        tags_used: row.tags_used,
        tags_created: row.tags_created,
        reminders_created: row.reminders_created,
        chimes_received: row.chimes_received,
        facts_learned,
        message_rank: higher_msgs + 1,
        total_ranked_users: total_ranked_users.max(1),
        ai_token_rank,
        monthly_messages,
        hourly_messages,
        top_words,
        favorite_channel_id,
        favorite_channel_messages,
    }))
}

pub async fn get_cached_blurb(pool: &SqlitePool, user_id: &str, year: i32) -> Option<WrappedBlurb> {
    let row: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT vibe_title, roast_text, markov_quote FROM wrapped_cache \
         WHERE user_id = ? AND year = ?",
    )
    .bind(user_id)
    .bind(year)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    row.map(|(vibe_title, roast_text, markov_quote)| WrappedBlurb {
        vibe_title,
        roast_text,
        markov_quote,
    })
}

pub async fn save_cached_blurb(
    pool: &SqlitePool,
    user_id: &str,
    year: i32,
    blurb: &WrappedBlurb,
    generated_at: i64,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO wrapped_cache (user_id, year, vibe_title, roast_text, markov_quote, generated_at) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(user_id, year) DO UPDATE SET \
             vibe_title = excluded.vibe_title, \
             roast_text = excluded.roast_text, \
             markov_quote = excluded.markov_quote, \
             generated_at = excluded.generated_at",
    )
    .bind(user_id)
    .bind(year)
    .bind(&blurb.vibe_title)
    .bind(&blurb.roast_text)
    .bind(&blurb.markov_quote)
    .bind(generated_at)
    .execute(pool)
    .await?;
    Ok(())
}
