use super::{is_user_admin, Context, Error};
use crate::openai::read_bounded_bytes;
use crate::{db, safe_allowed_mentions, settings, user_error, wrapped};
use chrono::Utc;
use chrono_tz::Europe::Amsterdam;
use poise::serenity_prelude as serenity;

/// Maximum avatar image size we will download (4 MiB).
const MAX_AVATAR_BYTES: usize = 4 * 1024 * 1024;

/// Generate your year-end Mark / HealthyBot Wrapped card
#[poise::command(slash_command, prefix_command)]
pub async fn wrapped(
    ctx: Context<'_>,
    #[description = "Target user (admins only; defaults to yourself)"] user: Option<serenity::User>,
    #[description = "Year to generate Wrapped for (defaults to current/completed year)"]
    year: Option<i32>,
    #[description = "Render a mock 2027 preview card with placeholder stats (admins only)"]
    preview: Option<bool>,
    #[description = "Force-regenerate Mark's cached AI roast (admins only)"] regenerate: Option<
        bool,
    >,
) -> Result<(), Error> {
    let is_admin = is_user_admin(ctx).await;
    let preview_mode = preview.unwrap_or(false);
    let force_regenerate = regenerate.unwrap_or(false);

    // Non-admins can only post their own Wrapped, and cannot use admin-only flags.
    if let Some(ref target) = user {
        if target.id != ctx.author().id && !is_admin {
            return Err(user_error(
                "You can only generate your own Wrapped. Only admins can generate Wrapped cards for other users.",
            ));
        }
    }
    if preview_mode && !is_admin {
        return Err(user_error("Only admins can generate a mock preview card."));
    }
    if force_regenerate && !is_admin {
        return Err(user_error(
            "Only admins can force-regenerate a cached Wrapped verdict.",
        ));
    }

    // Availability & date gate (admins always bypass).
    let now_ams = Utc::now().with_timezone(&Amsterdam);
    let enabled = ctx
        .data()
        .get_setting_bool(
            "wrapped_enabled",
            settings::default_bool("wrapped_enabled", true),
        )
        .await;
    let unlock_date = ctx
        .data()
        .get_setting_or(
            "wrapped_unlock_date",
            settings::default_str("wrapped_unlock_date").unwrap_or("12-01"),
        )
        .await;

    let target_year = if preview_mode {
        year.unwrap_or(2027)
    } else {
        wrapped::check_availability(enabled, &unlock_date, now_ams, year, is_admin)
            .map_err(user_error)?
    };

    // Cooldown check (admins bypass when testing/previewing).
    if !is_admin {
        let cooldown_secs = ctx
            .data()
            .get_setting_u64(
                "wrapped_cooldown_seconds",
                settings::default_u64("wrapped_cooldown_seconds", 30),
            )
            .await;

        let remaining = {
            let mut last_inv = ctx.data().last_wrapped.lock().await;
            if let Some(prev) = *last_inv {
                let elapsed = prev.elapsed().as_secs();
                if elapsed < cooldown_secs {
                    Some(cooldown_secs.saturating_sub(elapsed).max(1))
                } else {
                    *last_inv = Some(std::time::Instant::now());
                    None
                }
            } else {
                *last_inv = Some(std::time::Instant::now());
                None
            }
        };

        if let Some(rem) = remaining {
            if matches!(ctx, poise::Context::Application(_)) {
                let _ = ctx
                    .send(
                        poise::CreateReply::default()
                            .content(format!("Wrapped is on cooldown. Please wait {}s.", rem))
                            .ephemeral(true),
                    )
                    .await;
            }
            return Ok(());
        }
    }

    ctx.defer().await?;

    let target_user = user.as_ref().unwrap_or_else(|| ctx.author());
    let target_id_str = target_user.id.to_string();

    // Resolve server nickname → global display name → username, plus highest role color
    // and server-specific avatar URL (if set).
    let (display_name, role_color_rgb, guild_avatar_url) =
        resolve_member_profile(ctx, target_user).await;
    let username = target_user.name.clone();

    // Download Discord avatar PNG (preferring server-specific avatar, fallback to monogram).
    let avatar_bytes = fetch_avatar_png(
        &ctx.data().openai_client.client,
        target_user,
        guild_avatar_url.as_deref(),
    )
    .await;

    let card_input = if preview_mode {
        wrapped::mock_preview_input(
            target_id_str.clone(),
            display_name,
            username.clone(),
            avatar_bytes,
            role_color_rgb,
            target_year,
        )
    } else {
        let stats = wrapped::db::fetch_wrapped_stats(
            &ctx.data().db_pool,
            &target_id_str,
            target_year,
            &unlock_date,
        )
        .await?
        .filter(|s| s.has_any_activity())
        .ok_or_else(|| {
            user_error(format!(
                "Not enough activity recorded for {} in {} yet.",
                display_name, target_year
            ))
        })?;

        let favorite_channel_name = match &stats.favorite_channel_id {
            Some(cid_str) => resolve_channel_name(ctx, cid_str).await,
            None => None,
        };

        // Check cached blurb unless regenerating.
        let cached = if force_regenerate {
            None
        } else {
            wrapped::db::get_cached_blurb(&ctx.data().db_pool, &target_id_str, target_year).await
        };

        let blurb = match cached {
            Some(b) => b,
            None => {
                let markov_quote = ctx.data().markov_repo.generate(&target_id_str).await;
                let restricted = db::is_user_restricted(&ctx.data().db_pool, &target_id_str).await;

                let (blurb, tokens) = if restricted {
                    (wrapped::roast::fallback_blurb(&stats, markov_quote), 0)
                } else {
                    let chat_model = ctx
                        .data()
                        .get_setting_or(
                            "ai_chat_model",
                            settings::default_str("ai_chat_model").unwrap_or("gpt-4o"),
                        )
                        .await;
                    let facts = if db::is_opted_out(&ctx.data().db_pool, &target_id_str).await {
                        Vec::new()
                    } else {
                        db::get_facts(&ctx.data().db_pool, &target_id_str)
                            .await
                            .into_iter()
                            .map(|f| f.fact)
                            .collect()
                    };
                    wrapped::roast::generate_roast_blurb(
                        &ctx.data().openai_client,
                        &chat_model,
                        &display_name,
                        &stats,
                        &facts,
                        markov_quote,
                    )
                    .await
                };

                if tokens > 0 {
                    let _ =
                        db::record_chat_tokens(&ctx.data().db_pool, &target_id_str, tokens).await;
                }
                let _ = wrapped::db::save_cached_blurb(
                    &ctx.data().db_pool,
                    &target_id_str,
                    target_year,
                    &blurb,
                    Utc::now().timestamp_millis(),
                )
                .await;
                blurb
            }
        };

        wrapped::WrappedCardInput {
            display_name,
            username: username.clone(),
            avatar_bytes,
            role_color_rgb,
            favorite_channel_name,
            stats,
            blurb,
            is_preview: false,
        }
    };

    let png_bytes =
        tokio::task::spawn_blocking(move || wrapped::render::render_wrapped_png(&card_input))
            .await
            .map_err(|e| format!("Wrapped render task panicked: {}", e))?
            .map_err(|e| format!("Wrapped render failed: {}", e))?;

    let safe_name: String = username
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect();
    let filename = if preview_mode {
        format!("mark_wrapped_preview_{}.png", target_year)
    } else if safe_name.is_empty() {
        format!("mark_wrapped_{}.png", target_year)
    } else {
        format!("mark_wrapped_{}_{}.png", safe_name, target_year)
    };

    let attachment = serenity::CreateAttachment::bytes(png_bytes, filename);
    ctx.send(
        poise::CreateReply::default()
            .attachment(attachment)
            .allowed_mentions(safe_allowed_mentions()),
    )
    .await?;

    Ok(())
}

async fn resolve_member_profile(
    ctx: Context<'_>,
    user: &serenity::User,
) -> (String, Option<u32>, Option<String>) {
    let mut display_name = None;
    let mut role_color_rgb = None;
    let mut guild_avatar_url = None;

    if let Some(guild_id) = ctx.guild_id() {
        if let Ok(member) = guild_id.member(ctx.http(), user.id).await {
            if let Some(ref nick) = member.nick {
                if !nick.trim().is_empty() {
                    display_name = Some(nick.clone());
                }
            }
            if let Some(colour) = member.colour(ctx.cache()) {
                if colour.0 != 0 {
                    role_color_rgb = Some(colour.0);
                }
            }
            guild_avatar_url = member.avatar_url();
        }
    }

    let final_name = display_name
        .or_else(|| {
            user.global_name
                .as_ref()
                .filter(|g| !g.trim().is_empty())
                .cloned()
        })
        .unwrap_or_else(|| user.name.clone());

    (final_name, role_color_rgb, guild_avatar_url)
}

async fn resolve_channel_name(ctx: Context<'_>, channel_id_str: &str) -> Option<String> {
    let cid_u64: u64 = channel_id_str.parse().ok()?;
    let channel_id = serenity::ChannelId::new(cid_u64);
    if let Some(guild) = ctx.guild() {
        if let Some(ch) = guild.channels.get(&channel_id) {
            return Some(ch.name.clone());
        }
    }
    channel_id
        .to_channel(ctx.http())
        .await
        .ok()
        .and_then(|c| c.guild().map(|gc| gc.name))
}

async fn fetch_avatar_png(
    client: &reqwest::Client,
    user: &serenity::User,
    guild_avatar_url: Option<&str>,
) -> Option<Vec<u8>> {
    // Request a static PNG from Discord's CDN (usvg decodes PNG natively, not WebP).
    // Prefer the user's server-specific avatar when set, then global avatar, then default.
    let raw_url = guild_avatar_url
        .map(str::to_string)
        .or_else(|| user.avatar_url())
        .unwrap_or_else(|| user.default_avatar_url());
    let png_url = force_discord_png_url(&raw_url);

    let parsed = reqwest::Url::parse(&png_url).ok()?;
    let host = parsed.host_str()?;
    if host != "cdn.discordapp.com" && host != "media.discordapp.net" {
        return None;
    }

    let resp = client.get(parsed).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    read_bounded_bytes(resp, MAX_AVATAR_BYTES).await
}

fn force_discord_png_url(url: &str) -> String {
    let base = url.split('?').next().unwrap_or(url);
    let converted = if let Some(stem) = base.strip_suffix(".webp") {
        format!("{}.png", stem)
    } else if let Some(stem) = base.strip_suffix(".gif") {
        format!("{}.png", stem)
    } else {
        base.to_string()
    };
    format!("{}?size=256", converted)
}
