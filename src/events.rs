use crate::chime;
use crate::commands;
use crate::db;
use crate::memory;
use crate::openai::{build_message_content, sanitize_name, ChatMessage, ChatMessageRequestContent};
use crate::recent;
use crate::settings;
use crate::wrapped;
use crate::{safe_allowed_mentions, split_message, truncate_str, Data, Error};
use poise::serenity_prelude as serenity;
use serenity::builder::CreateMessage;

async fn fetch_parent_message(
    ctx: &serenity::Context,
    msg: &serenity::Message,
) -> Option<serenity::Message> {
    let reference = msg.message_reference.as_ref()?;
    let mid = reference.message_id?;
    reference.channel_id.message(ctx, mid).await.ok()
}

async fn reply_safe(
    ctx: &serenity::Context,
    target: &serenity::Message,
    content: impl Into<String>,
) -> Result<serenity::Message, Box<serenity::Error>> {
    let builder = CreateMessage::new()
        .content(content)
        .reference_message(target)
        .allowed_mentions(safe_allowed_mentions());
    target
        .channel_id
        .send_message(&ctx.http, builder)
        .await
        .map_err(Box::new)
}

/// System prompt for the relevance pre-check — a cheap yes/no gate that runs
/// after the probability roll but before generating a full interjection.
pub const RELEVANCE_SYSTEM_PROMPT: &str =
    "You decide whether a chat bot should spontaneously chime into an ongoing \
     conversation. Given the recent messages, answer with only 'YES' if a short \
     interjection would be welcome and add value, or 'NO' otherwise. Prefer NO \
     when the conversation is private, sensitive, heated, or would not benefit \
     from a bot interjecting.";

/// Handle incoming Discord events for message tracking, Markov training, and AI interactions.
pub async fn event_handler(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    _framework: poise::FrameworkContext<'_, Data, Error>,
    data: &Data,
) -> Result<(), Error> {
    if let serenity::FullEvent::Message { new_message } = event {
        let is_allowed_bot = if new_message.author.bot {
            data.get_setting("allowed_bot_id")
                .await
                .map(|id| id == new_message.author.id.to_string())
                .unwrap_or(false)
        } else {
            false
        };

        if new_message.author.bot && !is_allowed_bot {
            return Ok(());
        }

        let author_id_str = new_message.author.id.to_string();
        let self_id = ctx.cache.current_user().id;
        let bot_id_str = self_id.to_string();

        // Update last message time in a single atomic upsert
        let _ =
            db::upsert_user_last_message(&data.db_pool, &author_id_str, chrono::Utc::now()).await;

        // Store Markov
        data.markov_repo
            .store(&author_id_str, &bot_id_str, &new_message.content)
            .await;

        if new_message.author.bot {
            return Ok(());
        }

        // Record yearly Wrapped activity stats for human messages (paused after cutoff)
        {
            let now_ams = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Amsterdam);
            if data.wrapped_recording_year(now_ams).await.is_some() {
                let channel_id_str = new_message.channel_id.to_string();
                let words = new_message.content.split_whitespace().count() as i64;
                let chars = new_message.content.chars().count() as i64;
                let attachments = new_message.attachments.len() as i64;
                let is_reply = new_message.message_reference.is_some();
                let word_counts = wrapped::extract_trackable_words(&new_message.content);
                if let Err(e) = wrapped::db::record_message_activity(
                    &data.db_pool,
                    &author_id_str,
                    &channel_id_str,
                    now_ams,
                    words,
                    chars,
                    attachments,
                    is_reply,
                    &word_counts,
                )
                .await
                {
                    log::warn!("Failed to record wrapped message stats: {}", e);
                }
            }
        }

        // OpenAI Reply Logic (AiListener.kt)
        let mentioned = new_message.mentions.iter().any(|u| u.id == self_id);
        let replied = new_message
            .referenced_message
            .as_ref()
            .map(|m| m.author.id == self_id)
            .unwrap_or(false);

        if mentioned || replied {
            if db::is_user_restricted(&data.db_pool, &author_id_str).await {
                let _ = reply_safe(
                    ctx,
                    new_message,
                    "❌ You have been restricted from using the AI.",
                )
                .await;
                return Ok(());
            }

            let cooldown_secs = data
                .get_setting_u64(
                    "ai_cooldown_seconds",
                    settings::default_u64("ai_cooldown_seconds", 60),
                )
                .await;

            let mut last_inv = data.last_openai.lock().await;
            if last_inv.is_some_and(|t| t.elapsed().as_secs() < cooldown_secs) {
                return Ok(());
            }
            *last_inv = Some(std::time::Instant::now());
            drop(last_inv);

            log::info!(
                "OpenAI trigger from {} in channel {}: {}",
                new_message.author.name,
                new_message.channel_id,
                new_message.content.trim()
            );

            let bot_context = data
                .get_setting_or(
                    "ai_initial_prompt",
                    settings::default_str("ai_initial_prompt")
                        .unwrap_or(commands::HARDENED_SYSTEM_PROMPT),
                )
                .await;
            let chat_model = data
                .get_setting_or(
                    "ai_chat_model",
                    settings::default_str("ai_chat_model").unwrap_or("gpt-4o"),
                )
                .await;

            let bot_name = ctx.cache.current_user().name.clone();

            let supports_vision = {
                let model_lower = chat_model.to_lowercase();
                model_lower.contains("gpt-4o")
                    || model_lower.contains("gpt-5")
                    || model_lower.contains("o1")
                    || model_lower.contains("o3")
            };

            // Build conversation context by walking up the reply chain. Discord
            // only includes the immediate parent inline (`referenced_message`);
            // deeper ancestors come back with an empty `referenced_message`, so
            // each one must be fetched explicitly via its `message_reference`
            // pointer. Capped at 10 hops for token/rate-limit safety.
            let mut chain_messages: Vec<serenity::Message> = Vec::new();
            let mut parent = new_message.referenced_message.as_deref().cloned();
            for _hop in 0..10 {
                let Some(msg) = parent else {
                    break;
                };
                let next_parent = fetch_parent_message(ctx, &msg).await;
                chain_messages.push(msg);
                parent = next_parent;
            }
            chain_messages.reverse(); // Chronological (oldest-first)

            // Collect all unique human participants from the trigger message and
            // the entire reply chain so Mark has memory for everyone involved.
            let guild_nicks = collect_guild_nicks(ctx, new_message.guild_id);
            let mut memory_users: Vec<serenity::User> = Vec::new();
            memory_users.push(new_message.author.clone());
            memory_users.extend(new_message.mentions.iter().cloned());
            for ancestor in &chain_messages {
                memory_users.push(ancestor.author.clone());
                memory_users.extend(ancestor.mentions.iter().cloned());
            }

            // Append what the bot remembers about all participants, if anything.
            let bot_context =
                match build_memory_prefix_for_users(data, &memory_users, self_id, &guild_nicks)
                    .await
                {
                    Some(mem) => format!("{}\n\n{}", bot_context, mem),
                    None => bot_context,
                };

            let mut messages = Vec::new();
            // Add the system prompt at the very beginning
            messages.push(ChatMessage {
                role: "system".to_string(),
                name: Some(sanitize_name(&bot_name)),
                content: ChatMessageRequestContent::Text(bot_context),
            });

            let chain_len = chain_messages.len();
            for (idx, msg) in chain_messages.iter().enumerate() {
                let content_trimmed = msg.content.trim();
                if content_trimmed.is_empty() && msg.attachments.is_empty() {
                    continue;
                }

                let role = if msg.author.id == self_id {
                    "assistant"
                } else {
                    "user"
                };

                // Strip images from older ancestors to save tokens; keep only for immediate parent.
                let is_immediate_parent = idx + 1 == chain_len;
                let include_images = supports_vision && is_immediate_parent;
                let content_payload = build_message_content(
                    &data.openai_client.client,
                    content_trimmed,
                    &msg.attachments,
                    include_images,
                )
                .await;

                messages.push(ChatMessage {
                    role: role.to_string(),
                    name: Some(sanitize_name(&msg.author.name)),
                    content: content_payload,
                });
            }

            let prompt = new_message.content.trim();
            if prompt.is_empty() && new_message.attachments.is_empty() {
                return Ok(());
            }

            let prompt_payload = build_message_content(
                &data.openai_client.client,
                prompt,
                &new_message.attachments,
                supports_vision,
            )
            .await;

            messages.push(ChatMessage {
                role: "user".to_string(),
                name: Some(sanitize_name(&new_message.author.name)),
                content: prompt_payload,
            });

            let ai_debug = data
                .get_setting_bool("ai_debug", settings::default_bool("ai_debug", false))
                .await;

            if ai_debug {
                log::info!("=== OpenAI Message Chain ===");
                for (i, msg) in messages.iter().enumerate() {
                    log::info!(
                        "  [{}] Role: {} | Name: {} | Content: {}",
                        i,
                        msg.role,
                        msg.name.as_deref().unwrap_or("-"),
                        msg.content
                    );
                }
                log::info!("============================");
            }

            let thinking_reaction = serenity::all::ReactionType::Unicode("💭".to_string());
            let _ = new_message.react(ctx, thinking_reaction.clone()).await;
            let _typing = new_message.channel_id.start_typing(&ctx.http);

            let max_tokens = data
                .get_setting_u32("ai_max_tokens", settings::default_u32("ai_max_tokens", 300))
                .await;

            let mut final_response = data
                .openai_client
                .create_chat_with_max_tokens(&chat_model, messages.clone(), Some(max_tokens))
                .await;

            // If the response ran out of tokens before generating output (or generated empty output),
            // record its tokens first, then attempt 1 retry with an explicit brevity directive.
            if let Ok(ref resp) = final_response {
                if let Some(choice) = resp.choices.first() {
                    if choice.message.content_text().is_empty()
                        && choice.finish_reason.as_deref() == Some("length")
                    {
                        if let Some(usage) = &resp.usage {
                            let _ = db::record_chat_tokens(
                                &data.db_pool,
                                &author_id_str,
                                usage.total_tokens,
                            )
                            .await;
                        }
                        log::info!(
                            "OpenAI hit token limit ({} tokens) for {}, attempting auto-retry with brevity directive...",
                            max_tokens,
                            new_message.author.name
                        );
                        messages.push(ChatMessage {
                            role: "system".to_string(),
                            name: None,
                            content: ChatMessageRequestContent::Text(
                                "CRITICAL INSTRUCTION: Your previous attempt ran out of tokens. Give a concise response in 1-2 short paragraphs max to stay strictly under the token limit.".to_string(),
                            ),
                        });
                        if let Ok(retry_resp) = data
                            .openai_client
                            .create_chat_with_max_tokens(&chat_model, messages, Some(max_tokens))
                            .await
                        {
                            final_response = Ok(retry_resp);
                        }
                    }
                }
            }

            match final_response {
                Ok(response) => {
                    let tokens = response.usage.as_ref().map(|u| u.total_tokens).unwrap_or(0);
                    if tokens > 0 {
                        let _ = db::record_chat_tokens(&data.db_pool, &author_id_str, tokens).await;
                    }
                    let now_ams = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Amsterdam);
                    if let Some(year) = data.wrapped_recording_year(now_ams).await {
                        let _ = wrapped::db::record_ai_chat(
                            &data.db_pool,
                            &author_id_str,
                            year,
                            tokens,
                        )
                        .await;
                    }
                    if let Some(choice) = response.choices.first() {
                        let content = choice.message.content_text();
                        if content.is_empty() {
                            if let Some(refusal) = &choice.message.refusal {
                                log::warn!(
                                    "OpenAI refusal for {}: {}",
                                    new_message.author.name,
                                    refusal
                                );
                                let _ = reply_safe(
                                    ctx,
                                    new_message,
                                    format!("OpenAI declined to respond: {}", refusal),
                                )
                                .await;
                            } else if choice.finish_reason.as_deref() == Some("length") {
                                log::warn!(
                                    "OpenAI response reached max token limit (max_tokens: {}) for {}",
                                    max_tokens,
                                    new_message.author.name
                                );
                                let _ = reply_safe(
                                    ctx,
                                    new_message,
                                    format!(
                                        "OpenAI response reached the token limit ({} tokens) before completing.",
                                        max_tokens
                                    ),
                                )
                                .await;
                            } else {
                                log::warn!(
                                    "OpenAI returned empty response for {} (finish_reason: {:?})",
                                    new_message.author.name,
                                    choice.finish_reason
                                );
                                let _ =
                                    reply_safe(ctx, new_message, "OpenAI did not respond.").await;
                            }
                        } else {
                            if choice.finish_reason.as_deref() == Some("length") {
                                log::warn!(
                                    "OpenAI response was truncated at token limit (max_tokens: {}) for {}",
                                    max_tokens,
                                    new_message.author.name
                                );
                            }
                            if content.len() <= 2000 {
                                // Discord 2000 char limit handling
                                let _ = reply_safe(ctx, new_message, content).await;
                                log::info!("OpenAI replied to {}", new_message.author.name);
                            } else {
                                log::info!(
                                    "OpenAI response too long ({} chars), splitting...",
                                    content.len()
                                );
                                let mut last_sent: Option<serenity::Message> = None;
                                for chunk in split_message(content, 2000) {
                                    let sent = if let Some(ref prev) = last_sent {
                                        reply_safe(ctx, prev, chunk).await.ok()
                                    } else {
                                        reply_safe(ctx, new_message, chunk).await.ok()
                                    };
                                    last_sent = sent;
                                }
                                log::info!("OpenAI replied to {}", new_message.author.name);
                            }
                        }
                    }
                }
                Err(e) => {
                    log::error!("OpenAI API error: {:?}", e);
                    let _ = reply_safe(
                        ctx,
                        new_message,
                        "An error occurred while communicating with OpenAI",
                    )
                    .await;
                }
            }

            // Remove the "thinking" reaction now that we're done (success or error),
            // so the bot never leaves a 💭 hanging on the message.
            let _ = new_message
                .delete_reaction(&ctx.http, None, thinking_reaction)
                .await;

            // Optionally extract durable facts from direct `@Mark` / reply conversations
            // in any channel, asynchronously so it never delays the reply.
            let memory_enabled = data
                .get_setting_bool(
                    "memory_enabled",
                    settings::default_bool("memory_enabled", true),
                )
                .await;
            let extract_on_chat = data
                .get_setting_bool(
                    "memory_extract_on_chat",
                    settings::default_bool("memory_extract_on_chat", true),
                )
                .await;
            if memory_enabled && extract_on_chat {
                let stripped = strip_bot_mentions(new_message.content.trim(), self_id);
                let word_count = stripped.split_whitespace().count();
                if word_count >= 3 || stripped.chars().count() >= 15 {
                    let pool_clone = data.db_pool.clone();
                    let openai_clone = data.openai_client.clone();
                    let mut extract_msgs = chain_messages;
                    extract_msgs.push(new_message.clone());
                    let nicks_clone = guild_nicks;
                    tokio::spawn(async move {
                        if let Err(e) = crate::tasks::extract_memory_from_messages(
                            &pool_clone,
                            &openai_clone,
                            &extract_msgs,
                            &nicks_clone,
                        )
                        .await
                        {
                            log::warn!("Direct-chat memory extraction failed: {:?}", e);
                        }
                    });
                }
            }
        }

        // Not addressed directly — consider a spontaneous random chime.
        if !mentioned && !replied {
            try_random_chime(ctx, data, new_message).await;
        }
    }
    Ok(())
}

/// Strip `<@bot_id>` and `<@!bot_id>` mentions from a message string.
fn strip_bot_mentions(content: &str, bot_id: serenity::UserId) -> String {
    let raw = format!("<@{}>", bot_id.get());
    let nick = format!("<@!{}>", bot_id.get());
    content
        .replace(&raw, "")
        .replace(&nick, "")
        .trim()
        .to_string()
}

/// Build a `user_id -> server_nickname` lookup map from the serenity guild cache.
fn collect_guild_nicks(
    ctx: &serenity::Context,
    guild_id: Option<serenity::GuildId>,
) -> std::collections::HashMap<u64, String> {
    let mut nicks = std::collections::HashMap::new();
    let Some(gid) = guild_id else {
        return nicks;
    };
    if let Some(guild) = ctx.cache.guild(gid) {
        for (uid, member) in &guild.members {
            if let Some(nick) = member.nick.as_deref().filter(|n| !n.trim().is_empty()) {
                nicks.insert(uid.get(), nick.trim().to_string());
            }
        }
    }
    nicks
}

/// Gather stored facts for a set of users (excluding bots and `bot_id`), and
/// format them as a hardened memory block to append to Mark's system prompt.
/// Returns `None` when memory is disabled, everyone involved is opted out, or nothing is known.
pub async fn build_memory_prefix_for_users(
    data: &Data,
    users: &[serenity::User],
    bot_id: serenity::UserId,
    guild_nicks: &std::collections::HashMap<u64, String>,
) -> Option<String> {
    let enabled = data
        .get_setting_bool(
            "memory_enabled",
            settings::default_bool("memory_enabled", true),
        )
        .await;
    if !enabled {
        return None;
    }

    let mut unique_users: Vec<&serenity::User> = Vec::new();
    let mut seen: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for user in users {
        if user.id == bot_id || user.bot {
            continue;
        }
        if !seen.insert(user.id.get()) {
            continue;
        }
        let id = user.id.to_string();
        if db::is_opted_out(&data.db_pool, &id).await {
            continue;
        }
        unique_users.push(user);
    }

    if unique_users.is_empty() {
        return None;
    }

    let ids: Vec<String> = unique_users.iter().map(|u| u.id.to_string()).collect();
    let facts_by_user = db::get_facts_for_users(&data.db_pool, &ids).await;

    let mut entries: Vec<memory::MemoryEntry> = Vec::new();
    for user in unique_users {
        let id = user.id.to_string();
        let Some(rows) = facts_by_user.get(&id) else {
            continue;
        };
        if rows.is_empty() {
            continue;
        }
        let display_name = guild_nicks.get(&user.id.get()).cloned().or_else(|| {
            user.global_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string())
        });
        entries.push(memory::MemoryEntry {
            sanitized_name: sanitize_name(&user.name),
            display_name,
            facts: rows.iter().map(|f| f.fact.clone()).collect(),
        });
    }

    memory::format_memory_entries(&entries)
}

/// Gather stored facts for the message author and any users they mention, and
/// format them as a memory block to append to a system prompt.
pub async fn build_memory_prefix(data: &Data, new_message: &serenity::Message) -> Option<String> {
    let mut users = Vec::with_capacity(1 + new_message.mentions.len());
    users.push(new_message.author.clone());
    users.extend(new_message.mentions.iter().cloned());
    build_memory_prefix_for_users(
        data,
        &users,
        serenity::UserId::new(1),
        &std::collections::HashMap::new(),
    )
    .await
}

/// Occasionally join a conversation on the bot's own initiative.
///
/// Called for human messages in which the bot was *not* mentioned or replied to.
/// The pure gate chain ([`chime::evaluate`]) decides whether to act based on the
/// enable flag, eligibility, a daily cap, a cooldown, and a probability roll.
/// When it fires, an optional relevance pre-check asks a cheap model whether an
/// interjection is actually warranted (failing closed) before the recent
/// conversation is fed to OpenAI and a standalone message is posted. All
/// failures are logged and swallowed — a chime is best-effort.
pub async fn try_random_chime(
    ctx: &serenity::Context,
    data: &Data,
    new_message: &serenity::Message,
) {
    let (settings, main_channel, prefix, base_prompt, chat_model, relevance_check) = {
        let cache = data.settings_cache.read().await;
        let settings = chime::ChimeSettings {
            chance: cache
                .get("random_chime_chance")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or_else(|| settings::default_f64("random_chime_chance", 0.0)),
            cooldown_secs: cache
                .get("random_chime_cooldown_seconds")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or_else(|| settings::default_u64("random_chime_cooldown_seconds", 1800)),
            daily_cap: cache
                .get("random_chime_daily_cap")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or_else(|| settings::default_u32("random_chime_daily_cap", 3)),
        };
        // A dedicated chime persona/model falls back to the shared AI settings.
        let base_prompt = cache
            .get("random_chime_prompt")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| cache.get("ai_initial_prompt"))
            .cloned()
            .unwrap_or_else(|| {
                settings::default_str("ai_initial_prompt")
                    .unwrap_or(commands::HARDENED_SYSTEM_PROMPT)
                    .to_string()
            });
        let chat_model = cache
            .get("random_chime_model")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| cache.get("ai_chat_model"))
            .cloned()
            .unwrap_or_else(|| {
                settings::default_str("ai_chat_model")
                    .unwrap_or("gpt-4o")
                    .to_string()
            });
        let relevance_check = cache
            .get("random_chime_relevance_check")
            .map(|v| v.trim().to_lowercase() != "false")
            .unwrap_or_else(|| settings::default_bool("random_chime_relevance_check", true));
        (
            settings,
            cache.get("main_text_channel").cloned(),
            cache.get("command_prefix").cloned().unwrap_or_else(|| {
                settings::default_str("command_prefix")
                    .unwrap_or("!")
                    .to_string()
            }),
            base_prompt,
            chat_model,
            relevance_check,
        )
    };

    let in_main_channel =
        main_channel.as_deref() == Some(new_message.channel_id.to_string().as_str());
    let today = chrono::Utc::now()
        .with_timezone(&chrono_tz::Europe::Amsterdam)
        .date_naive();

    // Evaluate the gate chain under the state locks. A fire consumes the cooldown
    // and records the daily-cap tally *now* — before the relevance check and the
    // reply — so both extra API calls stay bounded to ~one per cooldown window,
    // even when relevance often declines. `mentioned`/`replied` are already false
    // here (checked by the caller).
    let fire = {
        let mut last = data.last_random_chime.lock().await;
        let mut tally = data.chime_tally.lock().await;
        let inputs = chime::ChimeInputs {
            content: &new_message.content,
            prefix: &prefix,
            in_main_channel,
            mentioned: false,
            replied: false,
            elapsed_since_last: last
                .map(|t| t.elapsed())
                .unwrap_or(std::time::Duration::MAX),
            chimes_today: tally.count_for(today),
            roll: rand::random::<f64>(),
        };
        match chime::evaluate(&settings, &inputs) {
            chime::ChimeDecision::Fire => {
                *last = Some(std::time::Instant::now());
                tally.record(today);
                true
            }
            chime::ChimeDecision::Skip(_) => false,
        }
    };
    if !fire {
        return;
    }

    let recent_messages = match new_message
        .channel_id
        .messages(&ctx.http, serenity::builder::GetMessages::new().limit(10))
        .await
    {
        Ok(msgs) => msgs,
        Err(e) => {
            log::error!("Random chime: failed to fetch recent messages: {:?}", e);
            return;
        }
    };

    let bot_id = ctx.cache.current_user().id;
    let entries: Vec<recent::RecentMessage> = recent_messages
        .iter()
        .map(|m| recent::RecentMessage {
            author_name: m.author.name.clone(),
            content: m.content_safe(&ctx.cache),
            is_bot: m.author.id == bot_id,
        })
        .collect();

    // Relevance pre-check: a cheap yes/no on whether an interjection is warranted.
    // Fails closed — an error, an empty transcript, or a "no" keeps the bot quiet.
    if relevance_check {
        let Some(transcript) = recent::build_transcript(&entries) else {
            return;
        };
        let judge = vec![
            ChatMessage {
                role: "system".to_string(),
                name: None,
                content: ChatMessageRequestContent::Text(RELEVANCE_SYSTEM_PROMPT.to_string()),
            },
            ChatMessage {
                role: "user".to_string(),
                name: None,
                content: ChatMessageRequestContent::Text(transcript),
            },
        ];
        let welcome = match data.openai_client.create_chat(&chat_model, judge).await {
            Ok(resp) => resp
                .choices
                .first()
                .map(|c| chime::is_affirmative(c.message.content_text()))
                .unwrap_or(false),
            Err(e) => {
                log::error!("Random chime: relevance check failed: {:?}", e);
                false
            }
        };
        if !welcome {
            log::info!("Random chime: relevance check declined; staying quiet.");
            return;
        }
    }

    let mut system_prompt = format!(
        "{}\n\nYou are spontaneously joining an ongoing conversation in a chat channel. \
         Keep your interjection short, casual, and relevant to what is being discussed. \
         Do not introduce yourself or explain that you are a bot.",
        base_prompt
    );
    let guild_nicks = collect_guild_nicks(ctx, new_message.guild_id);
    let mut chime_users: Vec<serenity::User> = Vec::new();
    for m in &recent_messages {
        chime_users.push(m.author.clone());
        chime_users.extend(m.mentions.iter().cloned());
    }
    if let Some(mem) = build_memory_prefix_for_users(data, &chime_users, bot_id, &guild_nicks).await
    {
        system_prompt = format!("{}\n\n{}", system_prompt, mem);
    }
    let messages = recent::build_chat_messages(&system_prompt, &entries);

    log::info!(
        "Random chime triggered in channel {}",
        new_message.channel_id
    );
    let _typing = new_message.channel_id.start_typing(&ctx.http);

    match data.openai_client.create_chat(&chat_model, messages).await {
        Ok(response) => {
            if let Some(choice) = response.choices.first() {
                let content = choice.message.content_text().trim();
                if !content.is_empty() {
                    // Post as a standalone message (no reply-ping) so it reads as
                    // casually joining in. Chimes are meant to be short; truncate
                    // to Discord's 2000-char limit rather than splitting.
                    if new_message
                        .channel_id
                        .send_message(
                            &ctx.http,
                            CreateMessage::new()
                                .content(truncate_str(content, 2000).into_owned())
                                .allowed_mentions(safe_allowed_mentions()),
                        )
                        .await
                        .is_ok()
                    {
                        let now_ams =
                            chrono::Utc::now().with_timezone(&chrono_tz::Europe::Amsterdam);
                        if let Some(year) = data.wrapped_recording_year(now_ams).await {
                            let _ = wrapped::db::record_chime_received(
                                &data.db_pool,
                                &new_message.author.id.to_string(),
                                year,
                            )
                            .await;
                        }
                    }
                }
            }
        }
        Err(e) => log::error!("Random chime OpenAI error: {:?}", e),
    }
}
