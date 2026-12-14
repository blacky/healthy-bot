//! Tag commands: `!t` / `!tag` prefix dispatcher and `/tag` slash command tree.

mod assets;
mod handlers;
mod slash;

pub use assets::{get_tag_assets_dir, sanitize_extension, MAX_TAG_ASSET_BYTES};
pub use handlers::{autocomplete_tag_name, validate_tag_name};
pub use slash::*;

use super::{guild_id_or_default, Context, Error};
use crate::{db, truncate_str, user_error};
use handlers::*;

/// Tag command: invoke, create, delete, or inspect tags
#[poise::command(
    prefix_command,
    guild_only,
    track_edits,
    track_deletion,
    rename = "t",
    aliases("tag")
)]
pub async fn t_cmd(ctx: Context<'_>, #[rest] input: Option<String>) -> Result<(), Error> {
    let pool = &ctx.data().db_pool;
    let server_id = guild_id_or_default(ctx);

    let input_str = input.unwrap_or_default();
    let trimmed = input_str.trim();
    if trimmed.is_empty() {
        ctx.say("Usage: `!t <tagname> [args]` | `!t random` | `!t add <name> <content>` | `!t edit <name> <content>` | `!t rename <old> <new>` | `!t alias <tag> <alias>` | `!t delete <name>` | `!t info <name>` (or `!t owner <name>`) | `!t raw <name>` | `!t list [user] [page]` | `!t search <query>` | `!t export` | `!t remove all` | `!t cleanup` | `!t seed`").await?;
        return Ok(());
    }

    let mut parts = trimmed.split_whitespace();
    let first = parts.next().unwrap_or("");
    let rest_vec: Vec<String> = parts.map(|s| s.to_string()).collect();

    match first.to_lowercase().as_str() {
        "random" | "rand" => {
            if let Some(tag) = db::get_random_tag(pool, &server_id).await {
                send_tag(ctx, &tag, &rest_vec, true).await
            } else {
                Err(user_error("No tags found on this server."))
            }
        }
        "add" | "create" => {
            let Some(tag_name) = rest_vec.first() else {
                return Err(user_error(
                    "Usage: `!t add <name> [content]` (or attach a file)",
                ));
            };
            let raw_content = if rest_vec.len() > 1 {
                rest_vec[1..].join(" ")
            } else {
                String::new()
            };
            let attachment = match ctx {
                poise::Context::Prefix(p_ctx) => p_ctx.msg.attachments.first(),
                poise::Context::Application(_) => None,
            };
            handle_tag_create_core(ctx, &server_id, tag_name, &raw_content, attachment).await
        }
        "edit" => {
            let Some(tag_name) = rest_vec.first() else {
                return Err(user_error(
                    "Usage: `!t edit <name> [new_content]` (or attach a file)",
                ));
            };
            let raw_content = if rest_vec.len() > 1 {
                Some(rest_vec[1..].join(" "))
            } else {
                None
            };
            let attachment = match ctx {
                poise::Context::Prefix(p_ctx) => p_ctx.msg.attachments.first(),
                poise::Context::Application(_) => None,
            };
            handle_tag_edit_core(
                ctx,
                &server_id,
                tag_name,
                raw_content.as_deref(),
                attachment,
            )
            .await
        }
        "rename" => {
            if rest_vec.len() < 2 {
                return Err(user_error("Usage: `!t rename <old_name> <new_name>`"));
            }
            handle_tag_rename_core(ctx, &server_id, &rest_vec[0], &rest_vec[1]).await
        }
        "alias" => {
            if rest_vec.len() < 2 {
                return Err(user_error("Usage: `!t alias <existing_name> <alias_name>`"));
            }
            handle_tag_alias_core(ctx, &server_id, &rest_vec[0], &rest_vec[1]).await
        }
        "cleanup" => handle_tag_cleanup(ctx).await,
        "seed" => handle_tag_seed(ctx).await,
        "delete" | "del" | "remove" | "rm" => {
            if rest_vec.first().map(|s| s.as_str()) == Some("all") {
                handle_tag_remove_all_prefix(ctx, &server_id, &rest_vec[1..]).await
            } else {
                let clean_args: Vec<String> = rest_vec
                    .into_iter()
                    .filter(|s| s != "tag" && s != "-force")
                    .collect();
                let Some(tag_name) = clean_args.first() else {
                    return Err(user_error("Please specify a tag name to delete."));
                };
                handle_tag_delete(ctx, &server_id, tag_name).await
            }
        }
        "info" | "owner" => {
            let Some(tag_name) = rest_vec.first() else {
                return Err(user_error("Please specify a tag name."));
            };
            handle_tag_info(ctx, &server_id, tag_name).await
        }
        "raw" => {
            let Some(tag_name) = rest_vec.first() else {
                return Err(user_error("Please specify a tag name."));
            };
            handle_tag_raw(ctx, &server_id, tag_name).await
        }
        "list" => handle_tag_list_prefix(ctx, &server_id, &rest_vec).await,
        "search" => handle_tag_search_prefix(ctx, &server_id, &rest_vec).await,
        "export" => handle_tag_export_prefix(ctx, &server_id, &rest_vec).await,
        _ => {
            if let Some(tag) = db::get_tag(pool, &server_id, first).await {
                send_tag(ctx, &tag, &rest_vec, false).await
            } else if let Some(tag) = db::get_tag(pool, &server_id, trimmed).await {
                send_tag(ctx, &tag, &[], false).await
            } else {
                Err(user_error(format!(
                    "Tag '{}' not found.",
                    truncate_str(first, 50)
                )))
            }
        }
    }
}
