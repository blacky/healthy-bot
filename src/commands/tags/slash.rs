//! `/tag` slash command and its subcommand wrappers.

use super::handlers::*;
use crate::commands::{guild_id_or_default, Context, Error};
use crate::{db, truncate_str, user_error};
use poise::serenity_prelude as serenity;

/// Tag management commands
#[poise::command(
    slash_command,
    guild_only,
    rename = "tag",
    subcommands(
        "tag_get_slash",
        "tag_random_slash",
        "tag_create_slash",
        "tag_edit_slash",
        "tag_rename_slash",
        "tag_alias_slash",
        "tag_delete_slash",
        "tag_info_slash",
        "tag_raw_slash",
        "tag_owner_slash",
        "tag_list_slash",
        "tag_search_slash",
        "tag_export_slash",
        "tag_remove_all_slash",
        "tag_cleanup_slash",
        "tag_seed_slash"
    )
)]
pub async fn tag_slash(_: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Retrieve and send a tag
#[poise::command(slash_command, rename = "get")]
pub async fn tag_get_slash(
    ctx: Context<'_>,
    #[autocomplete = "autocomplete_tag_name"]
    #[description = "Tag name"]
    name: String,
    #[description = "Arguments to pass to the tag"] args: Option<String>,
) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    let server_id = guild_id_or_default(ctx);

    let Some(tag) = db::get_tag(pool, &server_id, &name).await else {
        return Err(user_error(format!(
            "Tag '{}' not found.",
            truncate_str(&name, 50)
        )));
    };

    let args_vec: Vec<String> = args
        .map(|s| s.split_whitespace().map(|w| w.to_string()).collect())
        .unwrap_or_default();

    send_tag(ctx, &tag, &args_vec, false).await
}

/// Retrieve and send a random tag
#[poise::command(slash_command, rename = "random")]
pub async fn tag_random_slash(
    ctx: Context<'_>,
    #[description = "Arguments to pass to the tag"] args: Option<String>,
) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    let server_id = guild_id_or_default(ctx);

    if let Some(tag) = db::get_random_tag(pool, &server_id).await {
        let args_vec: Vec<String> = args
            .map(|s| s.split_whitespace().map(|w| w.to_string()).collect())
            .unwrap_or_default();
        send_tag(ctx, &tag, &args_vec, true).await
    } else {
        Err(user_error("No tags found on this server."))
    }
}

/// Create a new tag
#[poise::command(slash_command, rename = "create")]
pub async fn tag_create_slash(
    ctx: Context<'_>,
    #[description = "Tag name"] name: String,
    #[description = "Tag text content"] content: Option<String>,
    #[description = "Optional file attachment"] attachment: Option<serenity::all::Attachment>,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    let raw_content = content.unwrap_or_default();
    handle_tag_create_core(ctx, &server_id, &name, &raw_content, attachment.as_ref()).await
}

/// Edit an existing tag
#[poise::command(slash_command, rename = "edit")]
pub async fn tag_edit_slash(
    ctx: Context<'_>,
    #[autocomplete = "autocomplete_tag_name"]
    #[description = "Tag name to edit"]
    name: String,
    #[description = "New text content"] content: Option<String>,
    #[description = "New file attachment"] attachment: Option<serenity::all::Attachment>,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    handle_tag_edit_core(
        ctx,
        &server_id,
        &name,
        content.as_deref(),
        attachment.as_ref(),
    )
    .await
}

/// Rename an existing tag
#[poise::command(slash_command, rename = "rename")]
pub async fn tag_rename_slash(
    ctx: Context<'_>,
    #[autocomplete = "autocomplete_tag_name"]
    #[description = "Existing tag name"]
    old_name: String,
    #[description = "New tag name"] new_name: String,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    handle_tag_rename_core(ctx, &server_id, &old_name, &new_name).await
}

/// Create an alias pointing to an existing tag
#[poise::command(slash_command, rename = "alias")]
pub async fn tag_alias_slash(
    ctx: Context<'_>,
    #[autocomplete = "autocomplete_tag_name"]
    #[description = "Existing tag name"]
    target: String,
    #[description = "New alias name"] alias_name: String,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    handle_tag_alias_core(ctx, &server_id, &target, &alias_name).await
}

/// Delete an existing tag
#[poise::command(slash_command, rename = "delete")]
pub async fn tag_delete_slash(
    ctx: Context<'_>,
    #[autocomplete = "autocomplete_tag_name"]
    #[description = "Tag name to delete"]
    name: String,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    handle_tag_delete(ctx, &server_id, &name).await
}

/// Show statistics and info for a tag
#[poise::command(slash_command, rename = "info")]
pub async fn tag_info_slash(
    ctx: Context<'_>,
    #[autocomplete = "autocomplete_tag_name"]
    #[description = "Tag name to inspect"]
    name: String,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    handle_tag_info(ctx, &server_id, &name).await
}

/// View a tag's raw content and metadata
#[poise::command(slash_command, rename = "raw")]
pub async fn tag_raw_slash(
    ctx: Context<'_>,
    #[autocomplete = "autocomplete_tag_name"]
    #[description = "Tag name to inspect"]
    name: String,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    handle_tag_info(ctx, &server_id, &name).await
}

/// View a tag's owner and metadata
#[poise::command(slash_command, rename = "owner")]
pub async fn tag_owner_slash(
    ctx: Context<'_>,
    #[autocomplete = "autocomplete_tag_name"]
    #[description = "Tag name to inspect"]
    name: String,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    handle_tag_info(ctx, &server_id, &name).await
}

/// List tags ordered by popularity
#[poise::command(slash_command, rename = "list")]
pub async fn tag_list_slash(
    ctx: Context<'_>,
    #[description = "Filter by author"] user: Option<serenity::User>,
    #[description = "Page number (defaults to 1)"] page: Option<u32>,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    let target_user = user.map(|u| (u.id.to_string(), u.name));
    handle_tag_list(ctx, &server_id, target_user, page.unwrap_or(1)).await
}

/// Search for tags by name
#[poise::command(slash_command, rename = "search")]
pub async fn tag_search_slash(
    ctx: Context<'_>,
    #[description = "Search term"] query: String,
    #[description = "Filter by author"] user: Option<serenity::User>,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    let target_user = user.map(|u| (u.id.to_string(), u.name));
    handle_tag_search(ctx, &server_id, &query, target_user).await
}

/// Export all tags to a JSON file (Admin only)
#[poise::command(
    slash_command,
    rename = "export",
    default_member_permissions = "ADMINISTRATOR"
)]
pub async fn tag_export_slash(
    ctx: Context<'_>,
    #[description = "Filter by author"] user: Option<serenity::User>,
) -> Result<(), Error> {
    let server_id = guild_id_or_default(ctx);
    let target_user = user.map(|u| (u.id.to_string(), u.name));
    handle_tag_export(ctx, &server_id, target_user).await
}

/// Delete all tags on the server, optionally filtered by user (Admin only)
#[poise::command(
    slash_command,
    rename = "remove_all",
    default_member_permissions = "ADMINISTRATOR"
)]
pub async fn tag_remove_all_slash(
    ctx: Context<'_>,
    #[description = "Filter by author"] user: Option<serenity::User>,
    #[description = "Confirm deletion (must be True)"] confirm: bool,
) -> Result<(), Error> {
    if !confirm {
        return Err(user_error("Please set confirm to True to delete all tags."));
    }
    let server_id = guild_id_or_default(ctx);
    let target_user = user.map(|u| (u.id.to_string(), u.name));
    handle_tag_remove_all(ctx, &server_id, target_user).await
}

/// Clean up unreferenced media files from disk (Admin only)
#[poise::command(
    slash_command,
    rename = "cleanup",
    default_member_permissions = "ADMINISTRATOR"
)]
pub async fn tag_cleanup_slash(ctx: Context<'_>) -> Result<(), Error> {
    handle_tag_cleanup(ctx).await
}

/// Seed tags from SQL file on the bot host/volume (Admin only)
#[poise::command(
    slash_command,
    rename = "seed",
    default_member_permissions = "ADMINISTRATOR"
)]
pub async fn tag_seed_slash(ctx: Context<'_>) -> Result<(), Error> {
    handle_tag_seed(ctx).await
}
