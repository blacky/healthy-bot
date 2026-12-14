//! Core tag command business logic shared by prefix (`!t`) and slash (`/tag`) commands.

use super::assets::{get_tag_assets_dir, resolve_tag_media};
use crate::commands::{guild_id_or_default, is_server_admin, resolve_user, Context, Error};
use crate::pagination::{confirm_dialog, finish_interaction, paginate, paginate_async};
use crate::{
    create_embed_with_color, db, no_allowed_mentions, safe_allowed_mentions, split_message, tags,
    truncate_str, user_error, wrapped,
};
use chrono::Utc;
use chrono_tz::Europe::Amsterdam;
use poise::serenity_prelude as serenity;

const RESERVED_TAG_NAMES: &[&str] = &[
    "random", "rand", "add", "create", "edit", "rename", "alias", "delete", "del", "remove", "rm",
    "info", "raw", "owner", "list", "search", "export", "cleanup", "seed",
];

pub fn validate_tag_name(name: &str) -> Result<(), Error> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(user_error("Tag name cannot be empty."));
    }
    if trimmed.chars().count() > 100 {
        return Err(user_error("Tag name is too long (max 100 characters)."));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(user_error(
            "Tag names must be a single word without spaces.",
        ));
    }
    if RESERVED_TAG_NAMES.contains(&trimmed.to_lowercase().as_str()) {
        return Err(user_error(format!(
            "Tag name '{}' is reserved for a tag subcommand.",
            trimmed
        )));
    }
    Ok(())
}

pub async fn autocomplete_tag_name(ctx: Context<'_>, partial: &str) -> Vec<String> {
    let server_id = guild_id_or_default(ctx);
    db::search_tag_names(&ctx.data().db_pool, &server_id, partial, 25).await
}

pub(super) async fn send_tag(
    ctx: Context<'_>,
    tag: &db::Tag,
    args: &[String],
    is_random: bool,
) -> Result<(), Error> {
    let cooldown_secs = ctx.data().setting_u64("tag_cooldown_seconds").await;

    let is_edit = match ctx {
        poise::Context::Prefix(p) => p.trigger == poise::MessageDispatchTrigger::MessageEdit,
        poise::Context::Application(_) => false,
    };

    let channel_id = ctx.channel_id();
    let decision = {
        let mut channels = ctx.data().last_tag_channel.lock().await;
        tags::check_and_update_tag_cooldown(
            &mut channels,
            channel_id,
            cooldown_secs,
            is_edit,
            std::time::Instant::now(),
        )
    };

    match decision {
        tags::TagCooldownDecision::Permitted => {}
        tags::TagCooldownDecision::RejectAndWarn { remaining_secs } => {
            match ctx {
                poise::Context::Prefix(p) => {
                    let _ = p
                        .msg
                        .react(
                            ctx.http(),
                            serenity::all::ReactionType::Unicode("⏳".to_string()),
                        )
                        .await;
                    let _ = ctx
                        .say(format!(
                            "⏳ Tag command is on cooldown. Please wait {remaining_secs}s."
                        ))
                        .await;
                }
                poise::Context::Application(_) => {
                    let _ = ctx
                        .send(
                            poise::CreateReply::default()
                                .content(format!(
                                    "⏳ Tag command is on cooldown in this channel. Please wait {remaining_secs}s."
                                ))
                                .ephemeral(true),
                        )
                        .await;
                }
            }
            return Ok(());
        }
        tags::TagCooldownDecision::RejectSilently => {
            if matches!(ctx, poise::Context::Application(_)) {
                let _ = ctx
                    .send(
                        poise::CreateReply::default()
                            .content("⏳ Tag command is on cooldown in this channel.")
                            .ephemeral(true),
                    )
                    .await;
            }
            return Ok(());
        }
    }

    let pool = &ctx.data().db_pool;
    let _ = db::increment_tag_uses(pool, &tag.id, Utc::now().timestamp_millis()).await;
    if let Some(year) = ctx.data().current_wrapped_recording_year().await {
        let _ = wrapped::db::record_tag_use(pool, &ctx.author().id.to_string(), year).await;
    }

    let tag_ctx = tags::TagContext {
        author_mention: format!("<@{}>", ctx.author().id),
        author_name: ctx.author().name.clone(),
        args,
    };
    let evaluated = tags::evaluate_tag(&tag.content, &tag_ctx, tag.asset_filename.as_deref());

    let attachment = if let Some(filename) = &evaluated.asset_filename {
        if let Some(asset_path) = db::safe_asset_path(&get_tag_assets_dir(), filename) {
            if asset_path.exists() {
                match serenity::all::CreateAttachment::path(&asset_path).await {
                    Ok(att) => Some(att),
                    Err(e) => {
                        log::error!("Failed to attach file {:?}: {}", asset_path, e);
                        None
                    }
                }
            } else {
                None
            }
        } else {
            log::warn!("Skipping unsafe tag asset filename: {:?}", filename);
            None
        }
    } else {
        None
    };

    let text = if is_random {
        if evaluated.text.is_empty() {
            format!("Showing tag: {}", tag.name)
        } else {
            format!("Showing tag: {}\n\n{}", tag.name, evaluated.text)
        }
    } else {
        evaluated.text
    };

    if text.is_empty() && attachment.is_none() {
        return Err(user_error(format!(
            "Tag '{}' has no displayable content or its media file is missing.",
            tag.name
        )));
    }

    if text.len() <= 2000 {
        let mut reply = poise::CreateReply::default().allowed_mentions(safe_allowed_mentions());
        if !text.is_empty() {
            reply = reply.content(&text);
        }
        if let Some(att) = attachment {
            reply = reply.attachment(att);
        }
        ctx.send(reply).await?;
    } else {
        let chunks = split_message(&text, 2000);
        let mut first = true;
        for chunk in chunks {
            let mut reply = poise::CreateReply::default()
                .content(chunk)
                .allowed_mentions(safe_allowed_mentions());
            if first {
                if let Some(att) = attachment.clone() {
                    reply = reply.attachment(att);
                }
                first = false;
            }
            ctx.send(reply).await?;
        }
    }

    Ok(())
}

pub(super) async fn handle_tag_create_core(
    ctx: Context<'_>,
    server_id: &str,
    tag_name: &str,
    raw_content: &str,
    attachment: Option<&serenity::all::Attachment>,
) -> Result<(), Error> {
    validate_tag_name(tag_name)?;
    let pool = &ctx.data().db_pool;

    if db::get_tag(pool, server_id, tag_name).await.is_some() {
        return Err(user_error(format!(
            "A tag named '{}' already exists.",
            tag_name
        )));
    }

    let tag_id = Utc::now().timestamp_nanos_opt().unwrap_or(0).to_string();
    let (content, asset_filename) = resolve_tag_media(raw_content, attachment, &tag_id, None).await;

    if content.is_empty() && asset_filename.is_none() {
        return Err(user_error("Tag must have content or an attachment."));
    }

    let new_tag = db::Tag {
        id: tag_id,
        server_id: server_id.to_string(),
        name: tag_name.to_string(),
        name_normalized: tag_name.trim().to_lowercase(),
        content,
        asset_filename,
        author_id: ctx.author().id.to_string(),
        author_name: ctx.author().name.clone(),
        created_at: Utc::now().timestamp_millis(),
        last_used_at: None,
        uses: 0,
    };

    db::create_tag(pool, &new_tag).await?;
    if let Some(year) = ctx.data().current_wrapped_recording_year().await {
        let _ = wrapped::db::record_tag_create(pool, &new_tag.author_id, year).await;
    }
    ctx.say(format!("Tag '{}' created!", tag_name)).await?;
    Ok(())
}

pub(super) async fn handle_tag_edit_core(
    ctx: Context<'_>,
    server_id: &str,
    tag_name: &str,
    new_raw_content: Option<&str>,
    attachment: Option<&serenity::all::Attachment>,
) -> Result<(), Error> {
    validate_tag_name(tag_name)?;
    let pool = &ctx.data().db_pool;

    let Some(tag) = db::get_tag(pool, server_id, tag_name).await else {
        return Err(user_error(format!("Tag '{}' not found.", tag_name)));
    };

    let is_admin = is_server_admin(ctx).await;
    let is_author = tag.author_id == ctx.author().id.to_string();
    if !is_admin && !is_author {
        return Err(user_error(
            "You do not have permission to edit this tag (only the author or a server admin can edit it).",
        ));
    }

    let edit_stem = format!("{}_{}", tag.id, Utc::now().timestamp_millis());
    let raw_content = new_raw_content.unwrap_or(&tag.content);
    let (new_content, new_asset_filename) = resolve_tag_media(
        raw_content,
        attachment,
        &edit_stem,
        tag.asset_filename.clone(),
    )
    .await;

    if new_content.is_empty() && new_asset_filename.is_none() {
        return Err(user_error("Tag must have content or an attachment."));
    }

    db::update_tag(pool, &tag.id, &new_content, new_asset_filename.as_deref()).await?;

    // Clean up the previous asset if it was replaced and no other tag references it.
    if let Some(old_asset) = &tag.asset_filename {
        if new_asset_filename.as_deref() != Some(old_asset.as_str()) {
            db::delete_tag_asset_if_unused(pool, old_asset, &tag.id, &get_tag_assets_dir()).await;
        }
    }

    ctx.say(format!("Tag '{}' updated!", tag.name)).await?;
    Ok(())
}

pub(super) async fn handle_tag_rename_core(
    ctx: Context<'_>,
    server_id: &str,
    old_name: &str,
    new_name: &str,
) -> Result<(), Error> {
    validate_tag_name(new_name)?;
    let pool = &ctx.data().db_pool;

    let Some(tag) = db::get_tag(pool, server_id, old_name).await else {
        return Err(user_error(format!("Tag '{}' not found.", old_name)));
    };

    let is_admin = is_server_admin(ctx).await;
    let is_author = tag.author_id == ctx.author().id.to_string();
    if !is_admin && !is_author {
        return Err(user_error(
            "You do not have permission to rename this tag (only the author or a server admin can rename it).",
        ));
    }

    if old_name.trim().to_lowercase() != new_name.trim().to_lowercase()
        && db::get_tag(pool, server_id, new_name).await.is_some()
    {
        return Err(user_error(format!(
            "A tag named '{}' already exists.",
            new_name
        )));
    }

    db::rename_tag(pool, &tag.id, new_name).await?;
    ctx.say(format!("Tag '{}' renamed to '{}'.", tag.name, new_name))
        .await?;
    Ok(())
}

pub(super) async fn handle_tag_alias_core(
    ctx: Context<'_>,
    server_id: &str,
    existing_name: &str,
    alias_name: &str,
) -> Result<(), Error> {
    validate_tag_name(alias_name)?;
    let pool = &ctx.data().db_pool;

    let Some(existing_tag) = db::get_tag(pool, server_id, existing_name).await else {
        return Err(user_error(format!("Tag '{}' not found.", existing_name)));
    };

    if db::get_tag(pool, server_id, alias_name).await.is_some() {
        return Err(user_error(format!(
            "A tag named '{}' already exists.",
            alias_name
        )));
    }

    let tag_id = Utc::now().timestamp_nanos_opt().unwrap_or(0).to_string();
    let alias_tag = db::Tag {
        id: tag_id,
        server_id: server_id.to_string(),
        name: alias_name.to_string(),
        name_normalized: alias_name.trim().to_lowercase(),
        content: existing_tag.content.clone(),
        asset_filename: existing_tag.asset_filename.clone(),
        author_id: ctx.author().id.to_string(),
        author_name: ctx.author().name.clone(),
        created_at: Utc::now().timestamp_millis(),
        last_used_at: None,
        uses: 0,
    };

    db::create_tag(pool, &alias_tag).await?;
    if let Some(year) = ctx.data().current_wrapped_recording_year().await {
        let _ = wrapped::db::record_tag_create(pool, &alias_tag.author_id, year).await;
    }
    ctx.say(format!(
        "Created alias '{}' for tag '{}'.",
        alias_name, existing_tag.name
    ))
    .await?;
    Ok(())
}

pub(super) async fn handle_tag_delete(
    ctx: Context<'_>,
    server_id: &str,
    tag_name: &str,
) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    let Some(tag) = db::get_tag(pool, server_id, tag_name).await else {
        return Err(user_error(format!("Tag '{}' not found.", tag_name)));
    };

    let is_admin = is_server_admin(ctx).await;
    let is_author = tag.author_id == ctx.author().id.to_string();

    if !is_admin && !is_author {
        return Err(user_error(
            "You do not have permission to delete this tag (only the author or a server admin can delete it).",
        ));
    }

    // If deleting someone else's tag, require admin confirmation via buttons.
    if !is_author {
        let desc = format!(
            "Are you sure you want to forcefully delete tag **{}**?\n\n**Owner:** <@{}> ({})\n**Uses:** {}",
            tag.name, tag.author_id, tag.author_name, tag.uses
        );
        if let Some(interaction) = confirm_dialog(
            ctx,
            "⚠️ Warning: Force Delete Tag",
            desc,
            "Force Delete",
            &format!("Deletion of tag '{}' cancelled.", tag.name),
            &format!("Deletion of tag '{}' timed out.", tag.name),
        )
        .await?
        {
            if let Some(filename) = &tag.asset_filename {
                db::delete_tag_asset_if_unused(pool, filename, &tag.id, &get_tag_assets_dir())
                    .await;
            }
            db::delete_tag(pool, &tag.id).await?;
            finish_interaction(
                ctx,
                &interaction,
                format!("Tag '{}' was forcefully deleted.", tag.name),
            )
            .await;
        }
        return Ok(());
    }

    if let Some(filename) = &tag.asset_filename {
        db::delete_tag_asset_if_unused(pool, filename, &tag.id, &get_tag_assets_dir()).await;
    }

    db::delete_tag(pool, &tag.id).await?;
    ctx.say(format!("Tag '{}' deleted.", tag.name)).await?;
    Ok(())
}

pub(super) async fn handle_tag_info(
    ctx: Context<'_>,
    server_id: &str,
    tag_name: &str,
) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    let Some(tag) = db::get_tag(pool, server_id, tag_name).await else {
        return Err(user_error(format!("Tag '{}' not found.", tag_name)));
    };

    let created_dt = chrono::DateTime::from_timestamp_millis(tag.created_at)
        .map(|dt| {
            dt.with_timezone(&Amsterdam)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "Unknown".to_string());

    let last_used_dt = tag
        .last_used_at
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|dt| {
            dt.with_timezone(&Amsterdam)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "Never".to_string());

    let embed =
        create_embed_with_color(&truncate_str(&format!("Tag: {}", tag.name), 256), 0x00FF88)
            .field(
                "Author",
                format!("<@{}> ({})", tag.author_id, tag.author_name),
                true,
            )
            .field("Uses", tag.uses.to_string(), true)
            .field(
                "Has Local Media",
                if tag.asset_filename.is_some() {
                    "Yes"
                } else {
                    "No"
                },
                true,
            )
            .field("Created", created_dt, true)
            .field("Last Used", last_used_dt, true);

    ctx.send(poise::CreateReply::default().embed(embed)).await?;
    Ok(())
}

pub(super) async fn handle_tag_raw(
    ctx: Context<'_>,
    server_id: &str,
    tag_name: &str,
) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    let Some(tag) = db::get_tag(pool, server_id, tag_name).await else {
        return Err(user_error(format!("Tag '{}' not found.", tag_name)));
    };

    match tags::format_raw_tag(&tag.name, &tag.content) {
        tags::RawTagOutput::Empty => {
            let msg = if tag.asset_filename.is_some() {
                format!("Tag '{}' has no text content (media only).", tag.name)
            } else {
                format!("Tag '{}' has no text content.", tag.name)
            };
            ctx.send(
                poise::CreateReply::default()
                    .content(msg)
                    .allowed_mentions(no_allowed_mentions()),
            )
            .await?;
        }
        tags::RawTagOutput::CodeBlocks(blocks) => {
            for block in blocks {
                ctx.send(
                    poise::CreateReply::default()
                        .content(block)
                        .allowed_mentions(no_allowed_mentions()),
                )
                .await?;
            }
        }
        tags::RawTagOutput::Attachment { filename, bytes } => {
            let attachment = serenity::all::CreateAttachment::bytes(bytes, filename);
            ctx.send(
                poise::CreateReply::default()
                    .attachment(attachment)
                    .allowed_mentions(no_allowed_mentions()),
            )
            .await?;
        }
    }

    Ok(())
}

pub(super) async fn handle_tag_list(
    ctx: Context<'_>,
    server_id: &str,
    target_user: Option<(String, String)>,
    page: u32,
) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    let page_size: u32 = 15;
    let mut page = page.max(1);

    let (target_id, target_name) = match target_user {
        Some((uid, uname)) => (uid, uname),
        None => (ctx.author().id.to_string(), ctx.author().name.clone()),
    };

    let total = db::count_tags_by_author(pool, server_id, &target_id)
        .await
        .unwrap_or(0);

    if total == 0 {
        let msg = if target_id == ctx.author().id.to_string() {
            "You haven't created any tags on this server yet.".to_string()
        } else {
            format!("No tags found for {}.", target_name)
        };
        ctx.say(msg).await?;
        return Ok(());
    }

    let total_pages = (total as usize).div_ceil(page_size as usize).max(1) as u32;
    if page > total_pages {
        page = total_pages;
    }

    let server_id_owned = server_id.to_string();
    let target_id_owned = target_id.clone();
    let target_name_owned = target_name.clone();

    paginate_async(ctx, total_pages as usize, page as usize, false, move |p| {
        let pool_clone = ctx.data().db_pool.clone();
        let sid = server_id_owned.clone();
        let tid = target_id_owned.clone();
        let tname = target_name_owned.clone();
        async move {
            let offset = (p as u32 - 1) * page_size;
            let tags = db::list_tags_by_author(&pool_clone, &sid, &tid, offset, page_size)
                .await
                .unwrap_or_default();

            let title = if total_pages > 1 {
                format!("Tags by {} (Page {}/{})", tname, p, total_pages)
            } else {
                format!("Tags by {}", tname)
            };

            let mut desc = format!("**Total Tags:** {}\n\n", total);
            for (i, t) in tags.iter().enumerate() {
                desc.push_str(&format!(
                    "{}. **{}** — {} uses\n",
                    offset + i as u32 + 1,
                    t.name,
                    t.uses
                ));
            }

            create_embed_with_color(&truncate_str(&title, 256), 0x00FF88)
                .description(truncate_str(&desc, 4096).into_owned())
        }
    })
    .await?;

    Ok(())
}

pub(super) async fn handle_tag_list_prefix(
    ctx: Context<'_>,
    server_id: &str,
    args: &[String],
) -> Result<(), Error> {
    let mut page: u32 = 1;
    let mut target_user: Option<(String, String)> = None;

    for arg in args {
        if let Ok(p) = arg.parse::<u32>() {
            page = p;
        } else if target_user.is_none() {
            target_user = Some(resolve_user(ctx, arg).await?);
        }
    }

    handle_tag_list(ctx, server_id, target_user, page).await
}

pub(super) async fn handle_tag_search(
    ctx: Context<'_>,
    server_id: &str,
    query: &str,
    target_user: Option<(String, String)>,
) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    let author_id = target_user.as_ref().map(|(id, _)| id.as_str());
    let page_size = 15;
    let results = db::search_tags(pool, server_id, query, author_id, 150).await?;

    if results.is_empty() {
        let msg = match &target_user {
            Some((_, uname)) => format!("No tags matching '{}' found by {}.", query, uname),
            None => format!("No tags found matching '{}'.", query),
        };
        ctx.say(msg).await?;
        return Ok(());
    }

    let total_pages = results.len().div_ceil(page_size);

    paginate(ctx, total_pages, 1, false, |p| {
        let title = match &target_user {
            Some((_, uname)) if total_pages > 1 => {
                format!(
                    "Tag Search: '{}' (by {}) (Page {}/{})",
                    query, uname, p, total_pages
                )
            }
            Some((_, uname)) => format!("Tag Search: '{}' (by {})", query, uname),
            None if total_pages > 1 => {
                format!("Tag Search: '{}' (Page {}/{})", query, p, total_pages)
            }
            None => format!("Tag Search: '{}'", query),
        };

        let start_idx = (p - 1) * page_size;
        let end_idx = (start_idx + page_size).min(results.len());

        let mut desc = format!(
            "Found {} matching tag{}:\n\n",
            results.len(),
            if results.len() == 1 { "" } else { "s" }
        );
        for (i, t) in results[start_idx..end_idx].iter().enumerate() {
            desc.push_str(&format!(
                "{}. **{}** — {} uses (by {})\n",
                start_idx + i + 1,
                t.name,
                t.uses,
                t.author_name
            ));
        }

        create_embed_with_color(&truncate_str(&title, 256), 0x00FF88)
            .description(truncate_str(&desc, 4096).into_owned())
    })
    .await?;

    Ok(())
}

pub(super) async fn handle_tag_search_prefix(
    ctx: Context<'_>,
    server_id: &str,
    args: &[String],
) -> Result<(), Error> {
    if args.is_empty() {
        return Err(user_error("Usage: `!t search <query> [-user <user>]`"));
    }

    let mut query_parts = Vec::new();
    let mut target_user: Option<(String, String)> = None;
    let mut i = 0;

    while i < args.len() {
        if args[i] == "-user" {
            let Some(query) = args.get(i + 1) else {
                return Err(user_error("Missing user after `-user`."));
            };
            target_user = Some(resolve_user(ctx, query).await?);
            i += 2;
        } else {
            query_parts.push(args[i].clone());
            i += 1;
        }
    }

    let query = query_parts.join(" ");
    if query.is_empty() {
        return Err(user_error("Search query cannot be empty."));
    }

    handle_tag_search(ctx, server_id, &query, target_user).await
}

pub(super) async fn handle_tag_export(
    ctx: Context<'_>,
    server_id: &str,
    target_user: Option<(String, String)>,
) -> Result<(), Error> {
    if !is_server_admin(ctx).await {
        return Err(user_error("Only server administrators can export tags."));
    }

    let pool = &ctx.data().db_pool;
    let author_id = target_user.as_ref().map(|(id, _)| id.as_str());
    let tags = db::export_all_tags(pool, server_id, author_id).await?;

    if tags.is_empty() {
        ctx.say("No tags found to export.").await?;
        return Ok(());
    }

    let json_bytes = serde_json::to_vec_pretty(&tags)?;
    let filename = match &target_user {
        Some((uid, _)) => format!("tags-export-{}-{}.json", server_id, uid),
        None => format!("tags-export-{}.json", server_id),
    };

    let attachment = serenity::all::CreateAttachment::bytes(json_bytes, filename);
    let reply = poise::CreateReply::default()
        .content(format!("Exported {} tags.", tags.len()))
        .attachment(attachment);

    ctx.send(reply).await?;
    Ok(())
}

/// Parse an optional `-user <query>` or positional `<query>` argument for prefix
/// tag admin commands. Returns `Err` if a user query was provided but could not
/// be resolved, preventing accidental server-wide actions on a typo.
async fn parse_prefix_user_arg(
    ctx: Context<'_>,
    args: &[String],
) -> Result<Option<(String, String)>, Error> {
    let Some(first) = args.first() else {
        return Ok(None);
    };
    if first == "-user" {
        let Some(query) = args.get(1) else {
            return Err(user_error("Missing user after `-user`."));
        };
        Ok(Some(resolve_user(ctx, query).await?))
    } else {
        Ok(Some(resolve_user(ctx, first).await?))
    }
}

pub(super) async fn handle_tag_export_prefix(
    ctx: Context<'_>,
    server_id: &str,
    args: &[String],
) -> Result<(), Error> {
    if !is_server_admin(ctx).await {
        return Err(user_error("Only server administrators can export tags."));
    }

    let target_user = parse_prefix_user_arg(ctx, args).await?;
    handle_tag_export(ctx, server_id, target_user).await
}

async fn execute_remove_all_tags(
    pool: &sqlx::sqlite::SqlitePool,
    server_id: &str,
    target_user: Option<&(String, String)>,
) -> Result<String, Error> {
    let author_id = target_user.map(|(id, _)| id.as_str());
    let (deleted_count, asset_files) = db::delete_all_tags(pool, server_id, author_id).await?;

    for f in asset_files.into_iter().flatten() {
        db::delete_tag_asset_if_unused(pool, &f, "", &get_tag_assets_dir()).await;
    }

    Ok(match target_user {
        Some((_, name)) => format!("Deleted {} tags authored by {}.", deleted_count, name),
        None => format!("Deleted all {} tags on this server.", deleted_count),
    })
}

pub(super) async fn handle_tag_remove_all(
    ctx: Context<'_>,
    server_id: &str,
    target_user: Option<(String, String)>,
) -> Result<(), Error> {
    if !is_server_admin(ctx).await {
        return Err(user_error(
            "Only server administrators can remove all tags.",
        ));
    }

    let done_msg =
        execute_remove_all_tags(&ctx.data().db_pool, server_id, target_user.as_ref()).await?;
    ctx.say(done_msg).await?;
    Ok(())
}

pub(super) async fn handle_tag_remove_all_prefix(
    ctx: Context<'_>,
    server_id: &str,
    args: &[String],
) -> Result<(), Error> {
    if !is_server_admin(ctx).await {
        return Err(user_error(
            "Only server administrators can remove all tags.",
        ));
    }

    let target_user = parse_prefix_user_arg(ctx, args).await?;
    let scope_desc = match &target_user {
        Some((uid, name)) => format!("all tags authored by <@{}> ({})", uid, name),
        None => "**ALL tags on this server**".to_string(),
    };

    if let Some(interaction) = confirm_dialog(
        ctx,
        "⚠️ Confirm Bulk Tag Deletion",
        format!(
            "Are you sure you want to permanently delete {}? This action cannot be undone.",
            scope_desc
        ),
        "Confirm Delete All",
        "Bulk tag deletion cancelled.",
        "Bulk tag deletion timed out.",
    )
    .await?
    {
        let done_msg =
            execute_remove_all_tags(&ctx.data().db_pool, server_id, target_user.as_ref()).await?;
        finish_interaction(ctx, &interaction, done_msg).await;
    }

    Ok(())
}

pub(super) async fn handle_tag_cleanup(ctx: Context<'_>) -> Result<(), Error> {
    if !is_server_admin(ctx).await {
        return Err(user_error(
            "Only server administrators can clean up tag assets.",
        ));
    }

    let pool = &ctx.data().db_pool;
    let active_assets = db::get_all_asset_filenames(pool).await?;

    let assets_dir = get_tag_assets_dir();
    if !assets_dir.exists() {
        ctx.say("Asset directory does not exist. No files to clean up.")
            .await?;
        return Ok(());
    }

    let mut dir_entries = tokio::fs::read_dir(&assets_dir).await?;
    let mut removed_count = 0;
    let mut reclaimed_bytes: u64 = 0;

    while let Ok(Some(entry)) = dir_entries.next_entry().await {
        let file_name = entry.file_name().to_string_lossy().to_string();
        if !active_assets.contains(&file_name) {
            if let Ok(metadata) = entry.metadata().await {
                reclaimed_bytes += metadata.len();
            }
            if tokio::fs::remove_file(entry.path()).await.is_ok() {
                removed_count += 1;
            }
        }
    }

    let reclaimed_mb = reclaimed_bytes as f64 / 1_048_576.0;
    ctx.say(format!(
        "Asset cleanup complete. Removed {} orphaned file(s), reclaiming {:.2} MB.",
        removed_count, reclaimed_mb
    ))
    .await?;
    Ok(())
}

pub(super) async fn handle_tag_seed(ctx: Context<'_>) -> Result<(), Error> {
    if !is_server_admin(ctx).await {
        return Err(user_error("Only server administrators can run seed."));
    }
    let pool = &ctx.data().db_pool;
    match db::seed_tags_from_file_if_present(pool).await {
        Ok(Some(path)) => {
            ctx.say(format!(
                "Successfully seeded tags from `{}` and removed the seed file.",
                path.display()
            ))
            .await?;
            Ok(())
        }
        Ok(None) => {
            ctx.say("No seed file found. Place `tags_seed.sql` in `/healthybot/data/tags_seed.sql` or `data/tags_seed.sql`.").await?;
            Ok(())
        }
        Err(e) => Err(user_error(format!("Failed to seed tags: {e}"))),
    }
}
