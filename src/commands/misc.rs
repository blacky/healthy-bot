use super::{reply_cooldown_ephemeral, Context, Error};
use crate::openai::{ChatMessage, ChatMessageRequestContent};
use crate::{
    check_cooldown, db, embeds, recent, safe_allowed_mentions, split_message, user_error, wrapped,
};
use poise::serenity_prelude as serenity;

/// Generate a markov chain message for a user
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn markov(ctx: Context<'_>, user: Option<serenity::User>) -> Result<(), Error> {
    let cooldown_secs = ctx.data().setting_u64("markov_cooldown_seconds").await;
    if let Some(rem) = check_cooldown(&ctx.data().last_markov, cooldown_secs).await {
        reply_cooldown_ephemeral(ctx, "Markov", rem).await;
        return Ok(());
    }

    let target_id = user
        .map(|u| u.id.to_string())
        .unwrap_or_else(|| ctx.author().id.to_string());
    if let Some(year) = ctx.data().current_wrapped_recording_year().await {
        let _ = wrapped::db::record_markov_call(
            &ctx.data().db_pool,
            &ctx.author().id.to_string(),
            &target_id,
            year,
        )
        .await;
    }
    if let Some(generated) = ctx.data().markov_repo.generate(&target_id).await {
        log::info!("Markov generated for {}: {}", target_id, generated);
        ctx.send(
            poise::CreateReply::default()
                .content(generated)
                .allowed_mentions(safe_allowed_mentions()),
        )
        .await?;
    } else {
        log::warn!("Markov generation failed or no data for {}", target_id);
        ctx.say("Crack cocaine").await?;
    }
    Ok(())
}

/// Summarize the recent conversation in the current channel
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn tldr(
    ctx: Context<'_>,
    #[description = "How many recent messages to summarize (default 50, max 100)"] count: Option<
        i64,
    >,
) -> Result<(), Error> {
    let author_id_str = ctx.author().id.to_string();
    if db::is_user_restricted(&ctx.data().db_pool, &author_id_str).await {
        return Err(user_error("❌ You have been restricted from using the AI."));
    }

    let cooldown_secs = ctx.data().setting_u64("tldr_cooldown_seconds").await;
    if let Some(rem) = check_cooldown(&ctx.data().last_tldr, cooldown_secs).await {
        reply_cooldown_ephemeral(ctx, "TL;DR", rem).await;
        return Ok(());
    }

    // Defer slash commands so Discord doesn't time out during message fetch + OpenAI call.
    ctx.defer().await?;

    // 100 is Discord's single-fetch cap, so we never paginate.
    let limit = count.unwrap_or(50).clamp(1, 100) as u8;

    let messages = ctx
        .channel_id()
        .messages(
            ctx.http(),
            serenity::builder::GetMessages::new().limit(limit),
        )
        .await?;

    let entries: Vec<recent::RecentMessage> = messages
        .iter()
        .map(|m| {
            // content_safe renders mentions as names instead of raw <@id> tokens.
            let mut content = m.content_safe(ctx.cache());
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
                is_bot: m.author.bot,
            }
        })
        .collect();

    let transcript = recent::build_transcript(&entries)
        .ok_or_else(|| user_error("There's nothing recent to summarize here."))?;

    let chat_model = ctx.data().setting_str("ai_chat_model").await;

    let request = vec![
        ChatMessage {
            role: "system".to_string(),
            name: None,
            content: ChatMessageRequestContent::Text(
                "You are a summarizer for a Discord channel. You are given a chronological \
                 transcript of messages formatted as `Name: message`. Produce a concise \
                 summary of the discussion as a few short bullet points, focusing on the key \
                 topics, decisions, and open questions. Do not invent information that is not \
                 present in the transcript."
                    .to_string(),
            ),
        },
        ChatMessage {
            role: "user".to_string(),
            name: None,
            content: ChatMessageRequestContent::Text(transcript),
        },
    ];

    let _typing = ctx.channel_id().start_typing(&ctx.serenity_context().http);

    let response = ctx
        .data()
        .openai_client
        .create_chat(&chat_model, request)
        .await?;

    let tokens = response.usage.as_ref().map(|u| u.total_tokens).unwrap_or(0);
    if tokens > 0 {
        let _ = db::record_chat_tokens(&ctx.data().db_pool, &author_id_str, tokens).await;
    }
    if let Some(year) = ctx.data().current_wrapped_recording_year().await {
        let _ =
            wrapped::db::record_tldr_call(&ctx.data().db_pool, &author_id_str, year, tokens).await;
    }

    let summary = response
        .choices
        .first()
        .map(|c| c.message.content_text().to_string())
        .unwrap_or_default();

    if summary.trim().is_empty() {
        return Err(user_error("The summarizer returned an empty response."));
    }

    // Discord caps a single message at 2000 chars; send the summary in pieces.
    for chunk in split_message(&summary, 2000) {
        ctx.send(
            poise::CreateReply::default()
                .content(chunk)
                .allowed_mentions(safe_allowed_mentions()),
        )
        .await?;
    }

    Ok(())
}

/// Show help for all commands
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn help(
    ctx: Context<'_>,
    #[description = "Specific command to show help for"]
    #[autocomplete = "poise::builtins::autocomplete_command"]
    command: Option<String>,
) -> Result<(), Error> {
    poise::builtins::help(
        ctx,
        command.as_deref(),
        poise::builtins::HelpConfiguration {
            extra_text_at_bottom: "Type !help <command> for more info on a specific command.",
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}
