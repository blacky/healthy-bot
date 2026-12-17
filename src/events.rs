//! Discord gateway event handler: message activity tracking, Markov training,
//! Wrapped stat recording, OpenAI mention/reply conversations, and random chimes.

use crate::chime;
use crate::commands;
use crate::db;
use crate::embeds;
use crate::memory;
use crate::openai::{
    build_message_content, model_supports_vision, sanitize_name, ChatMessage,
    ChatMessageRequestContent,
};
use crate::recent;
use crate::settings;
use crate::wrapped;
use crate::{
    check_cooldown, now_amsterdam, safe_allowed_mentions, split_message, truncate_str, Data, Error,
};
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

const MENTION_PROMPT_HINT: &str =
    "To mention/ping someone in this server, write @name using their username or \
     nickname — it will automatically become a real Discord ping. Only ping someone \
     when it actually fits.";

/// Format slash-command metadata on a bot message (e.g. `/markov` invoked by Alice)
/// so Mark knows what command produced an earlier bot response.
#[allow(deprecated)]
fn format_interaction_prefix(msg: &serenity::Message) -> Option<String> {
    let inter = msg.interaction.as_ref()?;
    let cmd = inter.name.trim();
    if cmd.is_empty() {
        return None;
    }
    Some(format!(
        "[Response to /{} invoked by {}]",
        cmd, inter.user.name
    ))
}

/// Render a message's text with human-readable `@mentions` and any slash-command
/// interaction header.
fn display_message_text(ctx: &serenity::Context, msg: &serenity::Message) -> String {
    let safe = msg.content_safe(&ctx.cache);
    let trimmed = safe.trim();
    match format_interaction_prefix(msg) {
        Some(prefix) if trimmed.is_empty() => prefix,
        Some(prefix) => format!("{}\n{}", prefix, trimmed),
        None => trimmed.to_string(),
    }
}

/// Build the list of server members Mark can `@mention` (excluding the bot itself),
/// marking active conversation participants so ambiguous nicknames resolve to them.
fn collect_mention_candidates(
    ctx: &serenity::Context,
    guild_id: Option<serenity::GuildId>,
    self_id: serenity::UserId,
    participants: &[serenity::User],
) -> Vec<embeds::MentionCandidate> {
    let participant_ids: std::collections::HashSet<u64> = participants
        .iter()
        .filter(|u| u.id != self_id)
        .map(|u| u.id.get())
        .collect();

    let mut seen: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut candidates: Vec<embeds::MentionCandidate> = Vec::new();

    let push_user = |candidates: &mut Vec<embeds::MentionCandidate>,
                     uid: u64,
                     username: &str,
                     global_name: Option<&str>,
                     nick: Option<&str>| {
        let mut names = Vec::new();
        if let Some(n) = nick.map(str::trim).filter(|s| !s.is_empty()) {
            names.push(n.to_string());
        }
        if let Some(g) = global_name.map(str::trim).filter(|s| !s.is_empty()) {
            names.push(g.to_string());
        }
        let u_trimmed = username.trim();
        if !u_trimmed.is_empty() {
            names.push(u_trimmed.to_string());
            let sanitized = sanitize_name(u_trimmed);
            if sanitized != u_trimmed {
                names.push(sanitized);
            }
        }
        if !names.is_empty() {
            candidates.push(embeds::MentionCandidate {
                user_id: uid,
                names,
                is_participant: participant_ids.contains(&uid),
            });
        }
    };

    if let Some(gid) = guild_id {
        if let Some(guild) = ctx.cache.guild(gid) {
            for (uid, member) in &guild.members {
                if *uid == self_id {
                    continue;
                }
                if seen.insert(uid.get()) {
                    push_user(
                        &mut candidates,
                        uid.get(),
                        &member.user.name,
                        member.user.global_name.as_deref(),
                        member.nick.as_deref(),
                    );
                }
            }
        }
    }

    for user in participants {
        if user.id == self_id || !seen.insert(user.id.get()) {
            continue;
        }
        push_user(
            &mut candidates,
            user.id.get(),
            &user.name,
            user.global_name.as_deref(),
            None,
        );
    }

    candidates
}

/// Handle incoming Discord events for message tracking, Markov training, and AI interactions.
pub async fn event_handler(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    _framework: poise::FrameworkContext<'_, Data, Error>,
    data: &Data,
) -> Result<(), Error> {
    if let serenity::FullEvent::Message { new_message } = event {
        handle_message(ctx, data, new_message).await?;
    }
    Ok(())
}

async fn handle_message(
    ctx: &serenity::Context,
    data: &Data,
    new_message: &serenity::Message,
) -> Result<(), Error> {
    // Ignore DMs: all bot features are guild-only.
    if new_message.guild_id.is_none() {
        return Ok(());
    }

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
    let _ = db::upsert_user_last_message(&data.db_pool, &author_id_str, chrono::Utc::now()).await;

    // Store Markov
    data.markov_repo
        .store(&author_id_str, &bot_id_str, &new_message.content)
        .await;

    if new_message.author.bot {
        return Ok(());
    }

    // Record yearly Wrapped activity stats for human messages (paused after cutoff)
    let now_ams = now_amsterdam();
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

    // OpenAI Reply Logic (mention or reply to bot)
    let mentioned = new_message.mentions.iter().any(|u| u.id == self_id);
    let replied = new_message
        .referenced_message
        .as_ref()
        .map(|m| m.author.id == self_id)
        .unwrap_or(false);

    if mentioned || replied {
        handle_ai_reply(ctx, data, new_message, self_id, &author_id_str).await?;
    } else {
        // Not addressed directly — consider a spontaneous random chime.
        try_random_chime(ctx, data, new_message).await;
    }

    Ok(())
}

async fn handle_ai_reply(
    ctx: &serenity::Context,
    data: &Data,
    new_message: &serenity::Message,
    self_id: serenity::UserId,
    author_id_str: &str,
) -> Result<(), Error> {
    if db::is_user_restricted(&data.db_pool, author_id_str).await {
        let _ = reply_safe(
            ctx,
            new_message,
            "❌ You have been restricted from using the AI.",
        )
        .await;
        return Ok(());
    }

    let cooldown_secs = data.setting_u64("ai_cooldown_seconds").await;
    if check_cooldown(&data.last_openai, cooldown_secs)
        .await
        .is_some()
    {
        return Ok(());
    }

    log::info!(
        "OpenAI trigger from {} in channel {}: {}",
        new_message.author.name,
        new_message.channel_id,
        new_message.content.trim()
    );

    let bot_context = data.setting_str("ai_initial_prompt").await;
    let chat_model = data.setting_str("ai_chat_model").await;
    let bot_name = ctx.cache.current_user().name.clone();
    let supports_vision = model_supports_vision(&chat_model);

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

    // Fetch recent channel messages immediately before the oldest message in the
    // reply chain (or before `new_message` when there is no reply chain). This
    // gives Mark surrounding context such as `!markov @user` posted right before
    // a Markov output, or recent chat before a standalone `@Mark` ping.
    let context_limit = data.setting_u32("ai_context_messages").await.min(20) as u8;
    let lead_in_messages: Vec<serenity::Message> = if context_limit > 0 {
        let anchor_id = chain_messages
            .first()
            .map(|m| m.id)
            .unwrap_or(new_message.id);
        let mut excluded_ids: std::collections::HashSet<u64> =
            chain_messages.iter().map(|m| m.id.get()).collect();
        excluded_ids.insert(new_message.id.get());

        match new_message
            .channel_id
            .messages(
                &ctx.http,
                serenity::builder::GetMessages::new()
                    .before(anchor_id)
                    .limit(context_limit),
            )
            .await
        {
            Ok(fetched) => embeds::merge_lead_in_messages(fetched, &excluded_ids, |m| m.id.get()),
            Err(e) => {
                log::warn!("Failed to fetch channel lead-in context: {:?}", e);
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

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

    // Include lead-in authors/mentions as mention tie-break participants too,
    // without pulling their long-term memory facts into the system prompt.
    let mut mention_participants = memory_users.clone();
    for msg in &lead_in_messages {
        mention_participants.push(msg.author.clone());
        mention_participants.extend(msg.mentions.iter().cloned());
    }
    let mention_candidates =
        collect_mention_candidates(ctx, new_message.guild_id, self_id, &mention_participants);

    // Append what the bot remembers about all participants and the mention hint.
    let mut bot_context =
        match build_memory_prefix_for_users(data, &memory_users, self_id, &guild_nicks).await {
            Some(mem) => format!("{}\n\n{}", bot_context, mem),
            None => bot_context,
        };
    bot_context.push_str("\n\n");
    bot_context.push_str(MENTION_PROMPT_HINT);

    let mut messages = Vec::new();
    messages.push(ChatMessage {
        role: "system".to_string(),
        name: Some(sanitize_name(&bot_name)),
        content: ChatMessageRequestContent::Text(bot_context),
    });

    // Enrich trigger message and reply chain with full tweets, Spotify oEmbed
    // fallback, and Discord embeds. Allocate the outbound fetch budget newest-first
    // so the trigger message and immediate parent always take priority.
    let mut external_fetch_budget: usize = 3;
    let trigger_display = display_message_text(ctx, new_message);
    let enriched_trigger =
        embeds::enrich_message(new_message, &trigger_display, &mut external_fetch_budget).await;

    let chain_len = chain_messages.len();
    let mut enriched_chain: Vec<Option<embeds::EnrichedMessage>> = vec![None; chain_len];
    for idx in (0..chain_len).rev() {
        let display = display_message_text(ctx, &chain_messages[idx]);
        enriched_chain[idx] = Some(
            embeds::enrich_message(&chain_messages[idx], &display, &mut external_fetch_budget)
                .await,
        );
    }

    // When there is no reply chain (standalone `@Mark` mention), enrich the most
    // recent lead-in message that has a tweet/Spotify link or media so Mark can
    // see its full text and vision images without requiring the user to click Reply.
    let enriched_lead_in_idx: Option<usize> = if chain_messages.is_empty() {
        lead_in_messages.iter().rposition(|m| {
            !m.attachments.is_empty()
                || !m.embeds.is_empty()
                || !embeds::extract_tweet_ids(&m.content, &[]).is_empty()
                || !embeds::extract_spotify_links(&m.content).is_empty()
        })
    } else {
        None
    };

    // Emit channel lead-in context.
    let mut lead_in_chat_messages: Vec<ChatMessage> = Vec::new();
    for (idx, msg) in lead_in_messages.iter().enumerate() {
        let role = if msg.author.id == self_id {
            "assistant"
        } else {
            "user"
        };

        if Some(idx) == enriched_lead_in_idx {
            let display = display_message_text(ctx, msg);
            let enriched = embeds::enrich_message(msg, &display, &mut external_fetch_budget).await;
            if enriched.text.is_empty()
                && msg.attachments.is_empty()
                && enriched.image_urls.is_empty()
            {
                continue;
            }
            let content_payload = build_message_content(
                &enriched.text,
                &msg.attachments,
                &enriched.image_urls,
                supports_vision,
            )
            .await;
            lead_in_chat_messages.push(ChatMessage {
                role: role.to_string(),
                name: Some(sanitize_name(&msg.author.name)),
                content: content_payload,
            });
        } else {
            let mut text = display_message_text(ctx, msg);
            if let Some(embed_block) = embeds::format_message_embeds_plain(msg) {
                if text.is_empty() {
                    text = embed_block;
                } else {
                    text = format!("{}\n{}", text, embed_block);
                }
            }
            if text.is_empty() {
                continue;
            }
            lead_in_chat_messages.push(ChatMessage {
                role: role.to_string(),
                name: Some(sanitize_name(&msg.author.name)),
                content: ChatMessageRequestContent::Text(text),
            });
        }
    }

    if !lead_in_chat_messages.is_empty() {
        messages.push(ChatMessage {
            role: "system".to_string(),
            name: None,
            content: ChatMessageRequestContent::Text(
                "Recent channel messages immediately before this conversation (for surrounding \
                 context, e.g. commands like !markov that triggered an earlier message):"
                    .to_string(),
            ),
        });
        messages.extend(lead_in_chat_messages);
        if !chain_messages.is_empty() {
            messages.push(ChatMessage {
                role: "system".to_string(),
                name: None,
                content: ChatMessageRequestContent::Text("Direct reply thread:".to_string()),
            });
        }
    }

    for (idx, msg) in chain_messages.iter().enumerate() {
        let enriched = enriched_chain[idx].take().unwrap_or_default();
        if enriched.text.is_empty() && msg.attachments.is_empty() && enriched.image_urls.is_empty()
        {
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
            &enriched.text,
            &msg.attachments,
            &enriched.image_urls,
            include_images,
        )
        .await;

        messages.push(ChatMessage {
            role: role.to_string(),
            name: Some(sanitize_name(&msg.author.name)),
            content: content_payload,
        });
    }

    if enriched_trigger.text.is_empty()
        && new_message.attachments.is_empty()
        && enriched_trigger.image_urls.is_empty()
    {
        return Ok(());
    }

    let prompt_payload = build_message_content(
        &enriched_trigger.text,
        &new_message.attachments,
        &enriched_trigger.image_urls,
        supports_vision,
    )
    .await;

    messages.push(ChatMessage {
        role: "user".to_string(),
        name: Some(sanitize_name(&new_message.author.name)),
        content: prompt_payload,
    });

    if data.setting_bool("ai_debug").await {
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

    let max_tokens = data.setting_u32("ai_max_tokens").await;

    let mut final_response = data
        .openai_client
        .create_chat_with_max_tokens(&chat_model, messages.clone(), Some(max_tokens))
        .await;

    // If the response ran out of tokens before generating output, record its tokens
    // first and attempt 1 retry with an explicit brevity directive.
    let mut prior_attempt_tokens: u32 = 0;
    if let Ok(ref resp) = final_response {
        if let Some(choice) = resp.choices.first() {
            if choice.message.content_text().is_empty()
                && choice.finish_reason.as_deref() == Some("length")
            {
                if let Some(usage) = &resp.usage {
                    prior_attempt_tokens = usage.total_tokens;
                    let _ =
                        db::record_chat_tokens(&data.db_pool, author_id_str, usage.total_tokens)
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
                let _ = db::record_chat_tokens(&data.db_pool, author_id_str, tokens).await;
            }
            if let Some(year) = data.current_wrapped_recording_year().await {
                let total_tokens = prior_attempt_tokens.saturating_add(tokens);
                let _ =
                    wrapped::db::record_ai_chat(&data.db_pool, author_id_str, year, total_tokens)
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
                        let _ = reply_safe(ctx, new_message, "OpenAI did not respond.").await;
                    }
                } else {
                    if choice.finish_reason.as_deref() == Some("length") {
                        log::warn!(
                            "OpenAI response was truncated at token limit (max_tokens: {}) for {}",
                            max_tokens,
                            new_message.author.name
                        );
                    }
                    let resolved_content =
                        embeds::resolve_outgoing_mentions(content, &mention_candidates);
                    if resolved_content.len() <= 2000 {
                        let _ = reply_safe(ctx, new_message, resolved_content).await;
                        log::info!("OpenAI replied to {}", new_message.author.name);
                    } else {
                        log::info!(
                            "OpenAI response too long ({} chars), splitting...",
                            resolved_content.len()
                        );
                        let mut last_sent: Option<serenity::Message> = None;
                        for chunk in split_message(&resolved_content, 2000) {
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
    if data.setting_bool("memory_enabled").await
        && data.setting_bool("memory_extract_on_chat").await
    {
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
    if !data.setting_bool("memory_enabled").await {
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
    let settings = chime::ChimeSettings {
        chance: data.setting_f64("random_chime_chance").await,
        cooldown_secs: data.setting_u64("random_chime_cooldown_seconds").await,
        daily_cap: data.setting_u32("random_chime_daily_cap").await,
    };
    let main_channel = data.get_setting("main_text_channel").await;
    let prefix = data.setting_str("command_prefix").await;
    let base_prompt = match data
        .get_setting("random_chime_prompt")
        .await
        .filter(|v| !v.trim().is_empty())
    {
        Some(p) => p,
        None => data
            .get_setting("ai_initial_prompt")
            .await
            .unwrap_or_else(|| {
                settings::default_str("ai_initial_prompt")
                    .unwrap_or(commands::HARDENED_SYSTEM_PROMPT)
                    .to_string()
            }),
    };
    let chat_model = data.resolve_model("random_chime_model").await;
    let relevance_check = data.setting_bool("random_chime_relevance_check").await;

    let in_main_channel =
        main_channel.as_deref() == Some(new_message.channel_id.to_string().as_str());
    let today = now_amsterdam().date_naive();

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
        .map(|m| {
            let mut content = m.content_safe(&ctx.cache);
            if let Some(embed_block) = embeds::format_message_embeds_plain(m) {
                if content.trim().is_empty() {
                    content = embed_block;
                } else {
                    content = format!("{}\n{}", content.trim(), embed_block);
                }
            }
            recent::RecentMessage {
                author_name: m.author.name.clone(),
                content,
                is_bot: m.author.id == bot_id,
            }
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
    system_prompt = format!("{}\n\n{}", system_prompt, MENTION_PROMPT_HINT);
    let mention_candidates =
        collect_mention_candidates(ctx, new_message.guild_id, bot_id, &chime_users);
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
                    let resolved = embeds::resolve_outgoing_mentions(content, &mention_candidates);
                    // Post as a standalone message (no reply-ping) so it reads as
                    // casually joining in. Chimes are meant to be short; truncate
                    // to Discord's 2000-char limit rather than splitting.
                    if new_message
                        .channel_id
                        .send_message(
                            &ctx.http,
                            CreateMessage::new()
                                .content(truncate_str(&resolved, 2000).into_owned())
                                .allowed_mentions(safe_allowed_mentions()),
                        )
                        .await
                        .is_ok()
                    {
                        if let Some(year) = data.current_wrapped_recording_year().await {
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
