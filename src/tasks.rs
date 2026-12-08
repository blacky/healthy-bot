use crate::openai::OpenAIClient;
use crate::{create_embed, db, memory, safe_allowed_mentions, settings, truncate_str, wrapped};
use chrono::{Datelike, TimeZone, Utc};
use chrono_tz::Europe::Amsterdam;
use serenity::all::{ChannelId, ChannelType, GetMessages, GuildId, Http, Message};
use serenity::builder::CreateMessage;
use sqlx::SqlitePool;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::time::{interval, Duration};

async fn save_memory_cursor(pool: &SqlitePool, channel_id: &str, newest_id: u64) {
    let _ = db::set_setting(pool, "_memory_last_scanned_channel_id", channel_id).await;
    let _ = db::set_setting(
        pool,
        "_memory_last_scanned_message_id",
        &newest_id.to_string(),
    )
    .await;
}

pub async fn start_tasks(pool: SqlitePool, http: Arc<Http>, openai: OpenAIClient) {
    let pool_clone = pool.clone();
    let http_clone = http.clone();
    tokio::spawn(async move {
        let mut interval = interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            if let Err(e) = announce_reminders(&pool_clone, &http_clone).await {
                log::error!("Error announcing reminders: {:?}", e);
            }
        }
    });

    let pool_clone = pool.clone();
    let http_clone = http.clone();
    tokio::spawn(async move {
        let mut interval = interval(Duration::from_secs(600));
        loop {
            interval.tick().await;
            if let Err(e) = update_reminders_vc(&pool_clone, &http_clone).await {
                log::error!("Error updating reminders VC: {:?}", e);
            }
        }
    });

    // Memory extraction. The interval is read each cycle so it can be tuned at
    // runtime; sleeping first means a restart doesn't immediately trigger a pass.
    let pool_clone = pool.clone();
    let http_clone = http.clone();
    tokio::spawn(async move {
        loop {
            let interval_secs = db::get_setting(&pool_clone, "memory_extraction_interval_seconds")
                .await
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or_else(|| {
                    settings::default_u64("memory_extraction_interval_seconds", 3600)
                })
                .max(60); // never hammer the API with a tiny/zero interval
            tokio::time::sleep(Duration::from_secs(interval_secs)).await;
            if let Err(e) = extract_memory(&pool_clone, &http_clone, &openai).await {
                log::error!("Error extracting memory: {:?}", e);
            }
        }
    });
}

/// Summary of a memory extraction run.
#[derive(Debug, Default)]
pub struct ExtractionResult {
    /// `false` if the LLM response was truncated or unparseable (caller should NOT advance cursor).
    pub completed: bool,
    pub participants: usize,
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
}

fn resolve_display_name(
    user: &serenity::all::User,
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

/// Extract and consolidate durable per-user facts from a chronological slice of Discord messages.
/// Shared by both the hourly `main_text_channel` background task and direct `@Mark` chat extraction.
pub async fn extract_memory_from_messages(
    pool: &SqlitePool,
    openai: &OpenAIClient,
    messages_chronological: &[Message],
    guild_nicks: &HashMap<u64, String>,
) -> Result<ExtractionResult, Box<dyn std::error::Error + Send + Sync>> {
    if messages_chronological.is_empty() {
        return Ok(ExtractionResult {
            completed: true,
            ..Default::default()
        });
    }

    // Pass 1: discover eligible human participants, opt-out states, and author lookups.
    let mut opt_out_cache: HashMap<String, bool> = HashMap::new();
    let mut tag_by_id: HashMap<String, String> = HashMap::new();
    let mut id_by_tag: HashMap<String, String> = HashMap::new();
    let mut participant_meta: Vec<(String, String, String, String)> = Vec::new(); // (tag, id, username, display_name)
    let mut msg_author_lookup: HashMap<u64, (Option<String>, String, bool)> = HashMap::new();

    for m in messages_chronological {
        let member_nick = m.member.as_deref().and_then(|mem| mem.nick.as_deref());
        let display_name = resolve_display_name(&m.author, member_nick, guild_nicks);

        if m.author.bot {
            msg_author_lookup.insert(m.id.get(), (None, display_name, true));
            continue;
        }

        let id = m.author.id.to_string();
        let opted_out = match opt_out_cache.get(&id) {
            Some(&val) => val,
            None => {
                let val = db::is_opted_out(pool, &id).await;
                opt_out_cache.insert(id.clone(), val);
                val
            }
        };

        if opted_out {
            msg_author_lookup.insert(m.id.get(), (None, "another user".to_string(), false));
            continue;
        }

        let tag = if !m.content.trim().is_empty() {
            if let Some(existing_tag) = tag_by_id.get(&id) {
                Some(existing_tag.clone())
            } else {
                let new_tag = format!("U{}", participant_meta.len() + 1);
                tag_by_id.insert(id.clone(), new_tag.clone());
                id_by_tag.insert(new_tag.clone(), id.clone());
                participant_meta.push((
                    new_tag.clone(),
                    id.clone(),
                    m.author.name.clone(),
                    display_name.clone(),
                ));
                Some(new_tag)
            }
        } else {
            tag_by_id.get(&id).cloned()
        };

        msg_author_lookup.insert(m.id.get(), (tag, display_name, false));
    }

    if participant_meta.is_empty() {
        return Ok(ExtractionResult {
            completed: true,
            ..Default::default()
        });
    }

    // Build mention resolution map: roster participants get `@Name [Ux]`, others get `@Name (not in roster)`.
    let mut mention_map: HashMap<String, String> = HashMap::new();
    for (tag, id, _, display_name) in &participant_meta {
        mention_map.insert(id.clone(), format!("@{} [{}]", display_name, tag));
    }
    for m in messages_chronological {
        for mentioned in &m.mentions {
            let mid = mentioned.id.to_string();
            mention_map.entry(mid).or_insert_with(|| {
                let dname = resolve_display_name(mentioned, None, guild_nicks);
                format!("@{} (not in roster)", dname)
            });
        }
    }

    // Fetch existing facts for all participants in one batch so the extractor avoids duplicates.
    let participant_ids: Vec<String> = participant_meta
        .iter()
        .map(|(_, id, _, _)| id.clone())
        .collect();
    let existing_by_user = db::get_facts_for_users(pool, &participant_ids).await;

    let participants: Vec<memory::ParticipantInfo> = participant_meta
        .iter()
        .map(|(tag, id, username, display_name)| {
            let existing_facts = existing_by_user
                .get(id)
                .map(|rows| {
                    rows.iter()
                        .map(|r| memory::ExistingFact {
                            id: r.id,
                            fact: r.fact.clone(),
                            is_manual: r.source == "manual",
                        })
                        .collect()
                })
                .unwrap_or_default();
            memory::ParticipantInfo {
                tag: tag.clone(),
                discord_id: id.clone(),
                username: username.clone(),
                display_name: display_name.clone(),
                existing_facts,
            }
        })
        .collect();

    // Pass 2: build the tagged, mention-resolved, reply-annotated transcript.
    let mut lines: Vec<memory::TranscriptLine> = Vec::with_capacity(messages_chronological.len());
    for m in messages_chronological {
        let id = m.author.id.to_string();
        if m.author.bot || opt_out_cache.get(&id).copied().unwrap_or(false) {
            lines.push(memory::TranscriptLine::Omitted);
            continue;
        }
        if m.content.trim().is_empty() {
            continue;
        }
        let Some(speaker_tag) = tag_by_id.get(&id).cloned() else {
            continue;
        };
        let member_nick = m.member.as_deref().and_then(|mem| mem.nick.as_deref());
        let display_name = resolve_display_name(&m.author, member_nick, guild_nicks);

        // Resolve reply target from inline referenced_message or our batch lookup.
        let reply_to = if let Some(ref_msg) = m.referenced_message.as_deref() {
            let ref_id = ref_msg.author.id.to_string();
            if ref_msg.author.bot {
                Some("bot".to_string())
            } else if let Some(ref_tag) = tag_by_id.get(&ref_id) {
                let ref_dname = resolve_display_name(&ref_msg.author, None, guild_nicks);
                Some(format!("[{}] {}", ref_tag, ref_dname))
            } else if opt_out_cache.get(&ref_id).copied().unwrap_or(false) {
                Some("another user".to_string())
            } else {
                let ref_dname = resolve_display_name(&ref_msg.author, None, guild_nicks);
                Some(format!("{} (not in roster)", ref_dname))
            }
        } else if let Some(ref_ptr) = &m.message_reference {
            ref_ptr
                .message_id
                .and_then(|mid| msg_author_lookup.get(&mid.get()))
                .map(|(opt_tag, dname, is_bot)| {
                    if *is_bot {
                        "bot".to_string()
                    } else if let Some(t) = opt_tag {
                        format!("[{}] {}", t, dname)
                    } else {
                        dname.clone()
                    }
                })
        } else {
            None
        };

        let resolved_content = memory::resolve_mentions(&m.content, &mention_map);
        lines.push(memory::TranscriptLine::Message {
            speaker_tag,
            display_name,
            username: m.author.name.clone(),
            reply_to,
            content: resolved_content,
        });
    }

    let Some(transcript) = memory::build_tagged_transcript(&lines) else {
        return Ok(ExtractionResult {
            completed: true,
            ..Default::default()
        });
    };

    let model = match db::get_setting(pool, "memory_model")
        .await
        .filter(|v| !v.trim().is_empty())
    {
        Some(m) => m,
        None => db::get_setting(pool, "ai_chat_model")
            .await
            .unwrap_or_else(|| {
                settings::default_str("ai_chat_model")
                    .unwrap_or("gpt-4o")
                    .to_string()
            }),
    };
    let max_facts = db::get_setting(pool, "memory_max_facts_per_user")
        .await
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or_else(|| settings::default_u32("memory_max_facts_per_user", 20));

    let memory_max_tokens = db::get_setting(pool, "memory_max_tokens")
        .await
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or_else(|| settings::default_u32("memory_max_tokens", 1000));

    let request = memory::build_extraction_messages_v2(&participants, &transcript);
    let response = openai
        .create_chat_structured(
            &model,
            request,
            Some(memory_max_tokens),
            Some(memory::json_object_response_format()),
        )
        .await?;

    if let Some(usage) = &response.usage {
        let tokens_per_user = usage.total_tokens / (participants.len() as u32);
        let now_ams = Utc::now().with_timezone(&Amsterdam);
        let unlock_date = db::get_setting(pool, "wrapped_unlock_date")
            .await
            .unwrap_or_else(|| {
                settings::default_str("wrapped_unlock_date")
                    .unwrap_or("12-01")
                    .to_string()
            });
        let wrapped_year = wrapped::active_recording_year(now_ams, &unlock_date);
        for p in &participants {
            let _ = db::record_memory_tokens(pool, &p.discord_id, tokens_per_user).await;
            if let Some(year) = wrapped_year {
                let _ = wrapped::db::record_memory_tokens_yearly(
                    pool,
                    &p.discord_id,
                    year,
                    tokens_per_user,
                )
                .await;
            }
        }
    }

    let Some(choice) = response.choices.first() else {
        return Ok(ExtractionResult {
            completed: false,
            participants: participants.len(),
            ..Default::default()
        });
    };

    let ops = match memory::parse_memory_ops(choice.message.content_text()) {
        Ok(ops) => ops,
        Err(err) => {
            log::warn!(
                "Memory extraction parse failed (finish_reason={:?}): {}",
                choice.finish_reason,
                err
            );
            return Ok(ExtractionResult {
                completed: false,
                participants: participants.len(),
                ..Default::default()
            });
        }
    };

    let mut result = ExtractionResult {
        completed: true,
        participants: participants.len(),
        ..Default::default()
    };

    if !ops.is_empty() {
        // Track current fact texts per user for deterministic near-duplicate guarding.
        let mut current_facts: HashMap<String, Vec<(i64, String)>> = existing_by_user
            .iter()
            .map(|(uid, rows)| {
                (
                    uid.clone(),
                    rows.iter().map(|r| (r.id, r.fact.clone())).collect(),
                )
            })
            .collect();

        let now_ms = Utc::now().timestamp_millis();
        let mut touched: HashSet<String> = HashSet::new();

        for op in ops {
            match op {
                memory::MemoryOp::Add { user_tag, fact } => {
                    let Some(discord_id) = id_by_tag.get(&user_tag) else {
                        continue;
                    };
                    let existing_texts: Vec<String> = current_facts
                        .get(discord_id)
                        .map(|v| v.iter().map(|(_, f)| f.clone()).collect())
                        .unwrap_or_default();
                    if memory::is_near_duplicate(&fact, &existing_texts) {
                        continue;
                    }
                    if matches!(
                        db::add_fact_with_source(pool, discord_id, &fact, now_ms, "auto").await,
                        Ok(true)
                    ) {
                        current_facts
                            .entry(discord_id.clone())
                            .or_default()
                            .push((-1, fact));
                        touched.insert(discord_id.clone());
                        result.added += 1;
                    }
                }
                memory::MemoryOp::Update {
                    user_tag,
                    fact_id,
                    fact,
                } => {
                    let Some(discord_id) = id_by_tag.get(&user_tag) else {
                        continue;
                    };
                    let other_texts: Vec<String> = current_facts
                        .get(discord_id)
                        .map(|v| {
                            v.iter()
                                .filter(|(id, _)| *id != fact_id)
                                .map(|(_, f)| f.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    if memory::is_near_duplicate(&fact, &other_texts) {
                        // Updating to something already covered by another fact: delete this redundant auto row instead.
                        if db::delete_auto_fact(pool, discord_id, fact_id).await {
                            if let Some(list) = current_facts.get_mut(discord_id) {
                                list.retain(|(id, _)| *id != fact_id);
                            }
                            result.deleted += 1;
                        }
                        continue;
                    }
                    if matches!(
                        db::update_fact(pool, discord_id, fact_id, &fact, now_ms, false).await,
                        Ok(true)
                    ) {
                        if let Some(list) = current_facts.get_mut(discord_id) {
                            for (id, f) in list.iter_mut() {
                                if *id == fact_id {
                                    *f = fact.clone();
                                }
                            }
                        }
                        touched.insert(discord_id.clone());
                        result.updated += 1;
                    }
                }
                memory::MemoryOp::Delete { user_tag, fact_id } => {
                    let Some(discord_id) = id_by_tag.get(&user_tag) else {
                        continue;
                    };
                    if db::delete_auto_fact(pool, discord_id, fact_id).await {
                        if let Some(list) = current_facts.get_mut(discord_id) {
                            list.retain(|(id, _)| *id != fact_id);
                        }
                        result.deleted += 1;
                    }
                }
            }
        }

        for id in &touched {
            let _ = db::prune_facts(pool, id, max_facts).await;
        }

        log::info!(
            "Memory extraction: {} participants, +{} added, ~{} updated, -{} deleted",
            result.participants,
            result.added,
            result.updated,
            result.deleted
        );
    }

    Ok(result)
}

/// Read recent main-channel messages and extract durable per-user facts into the
/// database. No-op when memory is disabled or no main channel is configured.
async fn extract_memory(
    pool: &SqlitePool,
    http: &Http,
    openai: &OpenAIClient,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let enabled = db::get_setting(pool, "memory_enabled")
        .await
        .map(|v| v.trim().to_lowercase() != "false")
        .unwrap_or_else(|| settings::default_bool("memory_enabled", true));
    if !enabled {
        return Ok(());
    }

    let Some(channel_id_str) = db::get_setting(pool, "main_text_channel").await else {
        return Ok(());
    };
    let channel_id: u64 = channel_id_str.parse()?;

    let stored_channel_id = db::get_setting(pool, "_memory_last_scanned_channel_id").await;
    let stored_message_id = db::get_setting(pool, "_memory_last_scanned_message_id").await;
    let last_scanned_id = if stored_channel_id.as_deref() == Some(&channel_id_str) {
        stored_message_id.and_then(|s| s.parse::<u64>().ok())
    } else {
        None
    };

    let mut messages = ChannelId::new(channel_id)
        .messages(http, GetMessages::new().limit(100))
        .await?;

    if messages.is_empty() {
        return Ok(());
    }

    // Discord returns messages newest-first; sort descending to identify newest_id cleanly.
    messages.sort_by_key(|m| std::cmp::Reverse(m.id));
    let newest_id = messages[0].id.get();

    if let Some(last_id) = last_scanned_id {
        if newest_id <= last_id {
            log::debug!(
                "Memory extraction: chat has not moved in channel {} (latest msg {} <= last scanned {}), skipping",
                channel_id,
                newest_id,
                last_id
            );
            return Ok(());
        }
        messages.retain(|m| m.id.get() > last_id);
    }

    // Reverse into chronological (oldest-first) order for transcript building.
    messages.reverse();

    // Best-effort guild nickname map (if DISCORD_GUILD_ID is configured).
    let mut guild_nicks: HashMap<u64, String> = HashMap::new();
    if let Ok(guild_id_str) = std::env::var("DISCORD_GUILD_ID") {
        if let Ok(guild_id) = guild_id_str.parse::<u64>() {
            let unique_author_ids: HashSet<u64> = messages
                .iter()
                .filter(|m| !m.author.bot)
                .map(|m| m.author.id.get())
                .chain(
                    messages
                        .iter()
                        .flat_map(|m| m.mentions.iter().map(|u| u.id.get())),
                )
                .collect();
            for uid in unique_author_ids {
                if let Ok(member) = GuildId::new(guild_id)
                    .member(http, serenity::all::UserId::new(uid))
                    .await
                {
                    if let Some(nick) = member.nick.filter(|n| !n.trim().is_empty()) {
                        guild_nicks.insert(uid, nick);
                    }
                }
            }
        }
    }

    let outcome = extract_memory_from_messages(pool, openai, &messages, &guild_nicks).await?;

    if outcome.completed {
        save_memory_cursor(pool, &channel_id_str, newest_id).await;
    } else {
        log::warn!(
            "Memory extraction did not complete cleanly; preserving cursor so channel {} messages can be retried.",
            channel_id
        );
    }

    Ok(())
}

async fn announce_reminders(
    pool: &SqlitePool,
    http: &Http,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let now = chrono::Utc::now();
    let all_reminders: Vec<db::Reminder> =
        sqlx::query_as::<_, db::Reminder>("SELECT * FROM reminder")
            .fetch_all(pool)
            .await?;

    let reminders: Vec<db::Reminder> = all_reminders
        .into_iter()
        .filter(|r| r.date_utc() <= now)
        .collect();

    if reminders.is_empty() {
        return Ok(());
    }

    log::info!("Announcing {} expired reminders", reminders.len());

    let channel_id_str = db::get_setting(pool, "main_text_channel")
        .await
        .ok_or("main_text_channel not set")?;
    let channel_id: u64 = channel_id_str.parse()?;

    let reminder_pings = db::get_setting(pool, "reminder_pings")
        .await
        .map(|v| v.trim().to_lowercase() == "true")
        .unwrap_or_else(|| settings::default_bool("reminder_pings", true));

    // Chunk reminders to stay safely below Discord's 25-field / 6000-char embed limits.
    // Delete each chunk only after its message is successfully delivered.
    for chunk in reminders.chunks(5) {
        let mut embed = create_embed("Reminders");
        let mut pings = Vec::new();
        for reminder in chunk {
            let body = if reminder.message.trim().is_empty() {
                "(no message)".to_string()
            } else {
                truncate_str(&reminder.message, 1024).into_owned()
            };
            embed = embed.field(format!("#{}", reminder.id), body, false);
            let ping = format!("<@{}>", reminder.owner_discord_id);
            if !pings.contains(&ping) {
                pings.push(ping);
            }
        }

        let mut message = CreateMessage::new()
            .embed(embed)
            .allowed_mentions(safe_allowed_mentions());
        if reminder_pings && !pings.is_empty() {
            message = message.content(pings.join(" "));
        }

        match ChannelId::new(channel_id).send_message(http, message).await {
            Ok(_) => {
                for reminder in chunk {
                    log::info!("Deleting processed reminder #{}", reminder.id);
                    sqlx::query("DELETE FROM reminder WHERE id = ?")
                        .bind(reminder.id)
                        .execute(pool)
                        .await?;
                }
            }
            Err(e) => {
                log::error!(
                    "Failed to announce {} reminder(s); leaving them for the next tick: {:?}",
                    chunk.len(),
                    e
                );
            }
        }
    }

    Ok(())
}

async fn update_reminders_vc(
    pool: &SqlitePool,
    http: &Http,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let category_id_str = db::get_setting(pool, "reminder_category")
        .await
        .ok_or("reminder_category not set")?;
    let category_id: u64 = category_id_str.parse()?;
    let guild_id_str = std::env::var("DISCORD_GUILD_ID")?;
    let guild_id: u64 = guild_id_str.parse()?;

    let now_ams = Utc::now().with_timezone(&Amsterdam);
    let Some(today_start) = Amsterdam
        .with_ymd_and_hms(now_ams.year(), now_ams.month(), now_ams.day(), 0, 0, 0)
        .earliest()
    else {
        // Local midnight doesn't exist (a DST spring-forward gap); skip this
        // tick rather than panicking in the background task.
        log::warn!("Could not resolve local midnight (DST gap); skipping VC update this tick.");
        return Ok(());
    };
    let today_start = today_start.with_timezone(&Utc);
    let today_end = today_start + chrono::Duration::days(1);

    let all_reminders: Vec<db::Reminder> =
        sqlx::query_as::<_, db::Reminder>("SELECT * FROM reminder ORDER BY date ASC")
            .fetch_all(pool)
            .await?;

    let reminders: Vec<db::Reminder> = all_reminders
        .into_iter()
        .filter(|r| {
            let utc = r.date_utc();
            utc >= today_start && utc < today_end
        })
        .take(3)
        .collect();

    let guild = GuildId::new(guild_id);
    let channels = guild.channels(http).await?;

    let mut existing_vcs = Vec::new();
    for channel in channels.values() {
        if let Some(parent) = channel.parent_id {
            if parent.get() == category_id && channel.kind == ChannelType::Voice {
                existing_vcs.push(channel.clone());
            }
        }
    }
    existing_vcs.sort_by_key(|c| c.position);

    let desired_names: Vec<String> = reminders
        .iter()
        .map(|r| {
            let time_str = r
                .date_utc()
                .with_timezone(&Amsterdam)
                .format("%H:%M")
                .to_string();
            // Discord caps channel names at 100 characters.
            truncate_str(&format!("{} - {}", time_str, r.message), 100).into_owned()
        })
        .collect();

    let current_names: Vec<String> = existing_vcs.iter().map(|c| c.name.clone()).collect();

    if desired_names == current_names {
        return Ok(());
    }

    log::info!(
        "Updating VC reminders (found {} for today, reconciling channels)",
        reminders.len()
    );

    // Reconcile in place instead of deleting and recreating everything: channel
    // create/delete are heavily rate-limited, so we only touch what changed.
    let common = existing_vcs.len().min(desired_names.len());

    // 1. Rename channels whose name no longer matches (one edit per changed slot).
    for i in 0..common {
        if existing_vcs[i].name != desired_names[i] {
            log::info!(
                "Renaming VC reminder '{}' -> '{}'",
                existing_vcs[i].name,
                desired_names[i]
            );
            if let Err(e) = existing_vcs[i]
                .edit(
                    http,
                    serenity::all::EditChannel::new().name(&desired_names[i]),
                )
                .await
            {
                log::error!("Failed to rename VC reminder: {:?}", e);
            }
        }
    }

    // 2. Delete any surplus channels (more exist than are needed today).
    for channel in existing_vcs.iter().skip(desired_names.len()) {
        log::info!("Deleting surplus VC reminder: {}", channel.name);
        if let Err(e) = channel.delete(http).await {
            log::error!("Failed to delete VC reminder: {:?}", e);
        }
    }

    // 3. Create channels for any remaining desired names (fewer exist than needed).
    for name in desired_names.iter().skip(existing_vcs.len()) {
        log::info!("Creating new VC reminder: {}", name);
        if let Err(e) = guild
            .create_channel(
                http,
                serenity::all::CreateChannel::new(name)
                    .kind(ChannelType::Voice)
                    .category(ChannelId::new(category_id)),
            )
            .await
        {
            log::error!("Failed to create VC reminder: {:?}", e);
        }
    }

    Ok(())
}
