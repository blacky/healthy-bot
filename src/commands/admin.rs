use super::{is_server_admin, is_user_admin, Context, Error};
use crate::{
    create_embed, db, now_amsterdam, safe_allowed_mentions, settings, truncate_str, user_error,
    wrapped, BOT_OWNER_ID,
};
use chrono::Datelike;
use poise::serenity_prelude as serenity;

/// User and database management commands
#[poise::command(
    slash_command,
    prefix_command,
    guild_only,
    rename = "user",
    aliases("users"),
    subcommands("authorize", "sync", "latest_message", "inthards")
)]
pub async fn user_cmd(ctx: Context<'_>) -> Result<(), Error> {
    ctx.say("Available subcommands: `authorize`, `sync`, `latest_message`, `inthards`.")
        .await?;
    Ok(())
}

/// Toggle a user's authorized status (admin only)
#[poise::command(slash_command, prefix_command)]
pub async fn authorize(
    ctx: Context<'_>,
    #[description = "The user to toggle authorization for"] user: serenity::User,
) -> Result<(), Error> {
    if !is_user_admin(ctx).await {
        return Err(user_error("Unauthorized"));
    }

    let pool = &ctx.data().db_pool;
    let target_id = user.id.to_string();
    db::create_user_if_not_exists(pool, &target_id).await?;
    db::toggle_user_authorized(pool, &target_id).await?;

    let target = db::get_user(pool, &target_id)
        .await
        .ok_or("Failed to load user after update")?;
    ctx.say(format!(
        "<@{}> is {} authorized.",
        target_id,
        if target.authorized {
            "now"
        } else {
            "no longer"
        }
    ))
    .await?;
    Ok(())
}

/// Sync guild members with the database (admin only)
#[poise::command(slash_command, prefix_command)]
pub async fn sync(ctx: Context<'_>) -> Result<(), Error> {
    if !is_user_admin(ctx).await {
        return Err(user_error("Unauthorized"));
    }

    let pool = &ctx.data().db_pool;
    let guild_id = ctx
        .guild_id()
        .ok_or_else(|| user_error("Must be run in a guild"))?;
    let mut synced_count = 0;

    let allowed_bot_id = ctx.data().get_setting("allowed_bot_id").await;

    let mut after = None;
    loop {
        let members = guild_id.members(ctx.http(), Some(1000), after).await?;
        if members.is_empty() {
            break;
        }
        let batch_len = members.len();
        after = members.last().map(|m| m.user.id);

        for member in members {
            let is_allowed_bot = allowed_bot_id.as_deref() == Some(&member.user.id.to_string());

            if !member.user.bot || is_allowed_bot {
                let _ = db::create_user_if_not_exists(pool, &member.user.id.to_string()).await;
                synced_count += 1;
            } else {
                let _ = db::delete_user(pool, &member.user.id.to_string()).await;
            }
        }

        if batch_len < 1000 {
            break;
        }
    }

    ctx.say(format!("Synced {} members with database.", synced_count))
        .await?;
    Ok(())
}

/// Show a user's most recent message in the main channel (admin only)
#[poise::command(slash_command, prefix_command)]
pub async fn latest_message(
    ctx: Context<'_>,
    #[description = "The user to look up"] user: serenity::User,
) -> Result<(), Error> {
    if !is_user_admin(ctx).await {
        return Err(user_error("Unauthorized"));
    }

    let target_id = user.id.get();

    let channel_id_str = ctx
        .data()
        .get_setting("main_text_channel")
        .await
        .ok_or_else(|| user_error("main_text_channel setting not found"))?;
    let channel_id: u64 = channel_id_str.parse()?;

    let messages = serenity::ChannelId::new(channel_id)
        .messages(ctx.http(), serenity::builder::GetMessages::new().limit(100))
        .await?;

    if let Some(msg) = messages.iter().find(|m| m.author.id.get() == target_id) {
        let reply_text = format!(
            "<@{}>'s latest message was: {} at <t:{}>",
            target_id,
            msg.content_safe(ctx.cache()),
            msg.timestamp.unix_timestamp()
        );
        ctx.send(
            poise::CreateReply::default()
                .content(truncate_str(&reply_text, 2000).into_owned())
                .allowed_mentions(safe_allowed_mentions()),
        )
        .await?;
    } else {
        ctx.say(format!(
            "No message found for member <@{}> in the last 100 messages.",
            target_id
        ))
        .await?;
    }
    Ok(())
}

/// Show the most inactive users
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn inthards(
    ctx: Context<'_>,
    #[description = "How many users to show (default 5)"] count: Option<i64>,
) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    // Discord embeds allow at most 25 fields.
    let top_x = count.unwrap_or(5).clamp(1, 25);

    let users = db::get_inactive_users(pool, top_x).await?;

    let mut embed =
        create_embed("Inthards Top List").description(format!("Top {} inactive inters", top_x));

    for (idx, user) in users.iter().enumerate() {
        let ts = user.last_message_utc().map(|m| m.timestamp()).unwrap_or(0);
        embed = embed.field(
            format!("{}.", idx + 1),
            format!("<@{}>: <t:{}:R>", user.discord_id, ts),
            false,
        );
    }
    ctx.send(poise::CreateReply::default().embed(embed)).await?;
    Ok(())
}

fn format_tokens(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k", n / 1_000)
    } else {
        n.to_string()
    }
}

/// View API token usage leaderboard.
#[poise::command(
    slash_command,
    prefix_command,
    rename = "usage_leaderboard",
    guild_only
)]
pub async fn usage_leaderboard(ctx: Context<'_>) -> Result<(), Error> {
    if !is_server_admin(ctx).await {
        return Err(user_error(
            "Only server administrators can view the usage leaderboard.",
        ));
    }

    let usage_list = db::get_usage_leaderboard(&ctx.data().db_pool, 10).await?;

    if usage_list.is_empty() {
        let embed = create_embed("API Usage Leaderboard").description("No API usage recorded yet.");
        ctx.send(poise::CreateReply::default().embed(embed)).await?;
        return Ok(());
    }

    let mut lines = Vec::new();
    for (i, row) in usage_list.iter().enumerate() {
        let total = row.chat_tokens + row.memory_tokens;
        let formatted_total = format_tokens(total);
        let formatted_chat = format_tokens(row.chat_tokens);
        let formatted_mem = format_tokens(row.memory_tokens);

        let restricted_flag = if row.is_restricted {
            " 🚫 [Restricted]"
        } else {
            ""
        };

        lines.push(format!(
            "{}. <@{}> - Total: {} (Chat: {} | Mem: {}){}",
            i + 1,
            row.user_id,
            formatted_total,
            formatted_chat,
            formatted_mem,
            restricted_flag
        ));
    }

    let embed = create_embed("API Usage Leaderboard").description(lines.join("\n"));
    ctx.send(poise::CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Restrict or unrestrict a user from accessing AI features.
#[poise::command(slash_command, prefix_command, rename = "restrict", guild_only)]
pub async fn restrict(
    ctx: Context<'_>,
    #[description = "The target user to restrict or unrestrict"] target: serenity::User,
    #[description = "Set to true to restrict, false to unrestrict"] restricted: bool,
) -> Result<(), Error> {
    if !is_server_admin(ctx).await {
        return Err(user_error(
            "Only server administrators can restrict users from using AI.",
        ));
    }

    let user_id = target.id.to_string();
    db::set_user_restricted(&ctx.data().db_pool, &user_id, restricted).await?;

    let action_str = if restricted {
        "restricted from"
    } else {
        "unrestricted for"
    };
    ctx.send(
        poise::CreateReply::default()
            .content(format!(
                "User <@{}> has been {} AI access.",
                user_id, action_str
            ))
            .ephemeral(true),
    )
    .await?;

    Ok(())
}

/// Register slash commands (Owner only)
#[poise::command(prefix_command, guild_only, hide_in_help)]
pub async fn register(ctx: Context<'_>) -> Result<(), Error> {
    let is_owner = ctx
        .guild()
        .map(|g| g.owner_id == ctx.author().id)
        .unwrap_or(false);
    let is_authorized_user = ctx.author().id.get() == BOT_OWNER_ID;

    if !is_owner && !is_authorized_user {
        return Err(user_error(
            "Only the server owner or authorized administrators can register commands.",
        ));
    }

    poise::builtins::register_application_commands_buttons(ctx).await?;
    Ok(())
}

/// Show database, migration, Wrapped tracking, and bot health diagnostics (admin only)
#[poise::command(slash_command, prefix_command)]
pub async fn health(ctx: Context<'_>) -> Result<(), Error> {
    if !is_user_admin(ctx).await {
        return Err(user_error("Unauthorized"));
    }

    let now_ams = now_amsterdam();
    let unlock_date = ctx
        .data()
        .get_setting_or(
            "wrapped_unlock_date",
            settings::default_str("wrapped_unlock_date").unwrap_or("12-01"),
        )
        .await;
    let wrapped_enabled = ctx
        .data()
        .get_setting_bool(
            "wrapped_enabled",
            settings::default_bool("wrapped_enabled", true),
        )
        .await;
    let active_year = wrapped::active_recording_year(now_ams, &unlock_date);
    let report_year = active_year.unwrap_or_else(|| now_ams.year());

    let report = db::collect_health_report(&ctx.data().db_pool, report_year).await?;

    let uptime = format_uptime(ctx.data().started_at.elapsed());
    let status_label = if report.is_healthy() {
        "OK"
    } else {
        "DEGRADED"
    };

    let latest_mig = report
        .latest_migration
        .as_ref()
        .map(|(v, d)| format!("`{}` ({})", v, d))
        .unwrap_or_else(|| "none".to_string());

    let db_field = format!(
        "Status: **{}**\nUptime: `{}`\nDB ping: `{}ms` · Journal: `{}`\nMigrations: **{}** applied, **{}** failed\nLatest: {}",
        status_label,
        uptime,
        report.db_ping_ms,
        report.journal_mode,
        report.migrations_applied,
        report.migrations_failed,
        latest_mig,
    );

    let tables_status = if report.missing_wrapped_tables.is_empty() {
        format!(
            "{}/{} tables OK",
            db::WRAPPED_TABLES.len(),
            db::WRAPPED_TABLES.len()
        )
    } else {
        format!("Missing: `{}`", report.missing_wrapped_tables.join(", "))
    };
    let last_active = report
        .wrapped_last_active_date
        .as_deref()
        .unwrap_or("none yet");

    let recording_status = match active_year {
        Some(y) => format!("active (**{}**)", y),
        None => format!("frozen (post-cutoff for **{}**)", report_year),
    };

    let wrapped_field = format!(
        "Schema: **{}**\nRecording: {}\nTracked users ({}): **{}** · Last active: `{}`\nMessages: **{}** · Words: **{}**\nAI chats: **{}** · Tags used: **{}** · Reminders: **{}**\nCached verdicts: **{}** · Enabled: `{}` · Unlock: `{}`",
        tables_status,
        recording_status,
        report.active_wrapped_year,
        wrapped::format_number(report.wrapped_users),
        last_active,
        wrapped::format_number(report.wrapped_messages),
        wrapped::format_number(report.wrapped_words),
        wrapped::format_number(report.wrapped_ai_chats),
        wrapped::format_number(report.wrapped_tags_used),
        wrapped::format_number(report.wrapped_reminders_created),
        wrapped::format_number(report.wrapped_cached_blurbs),
        wrapped_enabled,
        unlock_date,
    );

    let core_field = format!(
        "Users: **{}** · Active reminders: **{}** · Tags: **{}**\nMarkov pairs: **{}**\nMemories: **{}** auto / **{}** manual",
        wrapped::format_number(report.total_users),
        wrapped::format_number(report.active_reminders),
        wrapped::format_number(report.total_tags),
        wrapped::format_number(report.markov_pairs),
        wrapped::format_number(report.auto_facts),
        wrapped::format_number(report.manual_facts),
    );

    let main_ch = ctx
        .data()
        .get_setting("main_text_channel")
        .await
        .map(|id| format!("<#{}>", id))
        .unwrap_or_else(|| "not set".to_string());
    let rem_cat = ctx
        .data()
        .get_setting("reminder_category")
        .await
        .map(|id| format!("`{}`", id))
        .unwrap_or_else(|| "not set".to_string());
    let ai_model = ctx
        .data()
        .get_setting_or(
            "ai_chat_model",
            settings::default_str("ai_chat_model").unwrap_or("gpt-4o"),
        )
        .await;
    let memory_enabled = ctx
        .data()
        .get_setting_bool(
            "memory_enabled",
            settings::default_bool("memory_enabled", true),
        )
        .await;

    let config_field = format!(
        "Main channel: {} · Reminder category: {}\nAI model: `{}` · Memory enabled: `{}`",
        main_ch, rem_cat, ai_model, memory_enabled,
    );

    let embed = create_embed("HealthyBot Health Check")
        .field("System & Database", truncate_str(&db_field, 1024), false)
        .field(
            "Wrapped Tracking",
            truncate_str(&wrapped_field, 1024),
            false,
        )
        .field("Core Data", truncate_str(&core_field, 1024), false)
        .field("Configuration", truncate_str(&config_field, 1024), false);

    ctx.send(
        poise::CreateReply::default()
            .embed(embed)
            .ephemeral(true)
            .allowed_mentions(safe_allowed_mentions()),
    )
    .await?;

    Ok(())
}

fn format_uptime(d: std::time::Duration) -> String {
    let total_secs = d.as_secs();
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let mins = (total_secs % 3_600) / 60;
    let secs = total_secs % 60;
    if days > 0 {
        format!("{}d {}h {}m", days, hours, mins)
    } else if hours > 0 {
        format!("{}h {}m {}s", hours, mins, secs)
    } else if mins > 0 {
        format!("{}m {}s", mins, secs)
    } else {
        format!("{}s", secs)
    }
}
