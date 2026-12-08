//! Interactive Discord component helpers: embed pagination and confirmation dialogs.

use crate::{create_embed_with_color, no_allowed_mentions, Data, Error};
use poise::futures_util::StreamExt;
use poise::serenity_prelude as serenity;
use std::future::Future;

type Context<'a> = poise::Context<'a, Data, Error>;

/// Generate standard prev/next/cancel button row for interactive pagination.
pub fn pagination_buttons(
    page: usize,
    total_pages: usize,
) -> Vec<serenity::builder::CreateActionRow> {
    if total_pages <= 1 {
        return vec![];
    }
    vec![serenity::builder::CreateActionRow::Buttons(vec![
        serenity::builder::CreateButton::new("prev_page")
            .label("◀")
            .style(serenity::all::ButtonStyle::Secondary)
            .disabled(page <= 1),
        serenity::builder::CreateButton::new("next_page")
            .label("▶")
            .style(serenity::all::ButtonStyle::Secondary)
            .disabled(page >= total_pages),
        serenity::builder::CreateButton::new("cancel")
            .label("❌")
            .style(serenity::all::ButtonStyle::Danger),
    ])]
}

/// Run an interactive pagination session with buttons for a multi-page embed (synchronous renderer).
pub async fn paginate<F>(
    ctx: Context<'_>,
    total_pages: usize,
    page: usize,
    ephemeral: bool,
    render_page: F,
) -> Result<(), Error>
where
    F: Fn(usize) -> serenity::builder::CreateEmbed,
{
    paginate_async(ctx, total_pages, page, ephemeral, move |p| {
        let embed = render_page(p);
        async move { embed }
    })
    .await
}

/// Run an interactive pagination session with buttons for a multi-page embed (asynchronous renderer).
pub async fn paginate_async<F, Fut>(
    ctx: Context<'_>,
    total_pages: usize,
    mut page: usize,
    ephemeral: bool,
    render_page: F,
) -> Result<(), Error>
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = serenity::builder::CreateEmbed>,
{
    page = page.clamp(1, total_pages.max(1));
    let embed = render_page(page).await;
    let components = pagination_buttons(page, total_pages);

    let reply = ctx
        .send(
            poise::CreateReply::default()
                .embed(embed)
                .components(components)
                .ephemeral(ephemeral),
        )
        .await?;

    if total_pages > 1 {
        let mut collector = reply
            .message()
            .await?
            .await_component_interactions(ctx)
            .author_id(ctx.author().id)
            .timeout(std::time::Duration::from_secs(60))
            .stream();

        let mut cancelled = false;
        while let Some(interaction) = collector.next().await {
            if interaction.data.custom_id == "cancel" {
                cancelled = true;
                let current_embed = render_page(page).await;
                let _ = interaction
                    .create_response(
                        ctx,
                        serenity::builder::CreateInteractionResponse::UpdateMessage(
                            serenity::builder::CreateInteractionResponseMessage::new()
                                .embed(current_embed)
                                .components(vec![]),
                        ),
                    )
                    .await;
                break;
            }

            match interaction.data.custom_id.as_str() {
                "prev_page" => page = page.saturating_sub(1).max(1),
                "next_page" => page = std::cmp::min(page + 1, total_pages),
                _ => continue,
            }

            let new_embed = render_page(page).await;
            let new_components = pagination_buttons(page, total_pages);
            let _ = interaction
                .create_response(
                    ctx,
                    serenity::builder::CreateInteractionResponse::UpdateMessage(
                        serenity::builder::CreateInteractionResponseMessage::new()
                            .embed(new_embed)
                            .components(new_components),
                    ),
                )
                .await;
        }

        if !cancelled {
            let final_embed = render_page(page).await;
            let _ = reply
                .edit(
                    ctx,
                    poise::CreateReply::default()
                        .embed(final_embed)
                        .components(vec![]),
                )
                .await;
        }
    }

    Ok(())
}

/// Present a red warning confirmation dialog with Danger/Secondary buttons and
/// wait up to 60 seconds for the invoking user to respond.
///
/// Automatically updates the message on cancellation or timeout and returns
/// `Ok(None)`. When the user clicks confirm, returns `Ok(Some(interaction))`
/// so the caller can perform the action and update the message via
/// [`finish_interaction`].
pub async fn confirm_dialog(
    ctx: Context<'_>,
    title: &str,
    description: impl Into<String>,
    confirm_label: &str,
    cancel_message: &str,
    timeout_message: &str,
) -> Result<Option<serenity::ComponentInteraction>, Error> {
    let embed = create_embed_with_color(title, 0xFF4444).description(description.into());

    let components = vec![serenity::CreateActionRow::Buttons(vec![
        serenity::CreateButton::new("confirm_action")
            .label(confirm_label)
            .style(serenity::ButtonStyle::Danger),
        serenity::CreateButton::new("cancel_action")
            .label("Cancel")
            .style(serenity::ButtonStyle::Secondary),
    ])];

    let reply = ctx
        .send(
            poise::CreateReply::default()
                .embed(embed)
                .components(components),
        )
        .await?;

    let mut collector = reply
        .message()
        .await?
        .await_component_interactions(ctx)
        .author_id(ctx.author().id)
        .timeout(std::time::Duration::from_secs(60))
        .stream();

    if let Some(interaction) = collector.next().await {
        if interaction.data.custom_id == "confirm_action" {
            return Ok(Some(interaction));
        }
        finish_interaction(ctx, &interaction, cancel_message).await;
    } else {
        let _ = reply
            .edit(
                ctx,
                poise::CreateReply::default()
                    .content(timeout_message)
                    .components(vec![]),
            )
            .await;
    }

    Ok(None)
}

/// Replace a confirmation dialog's embed and buttons with a plain completion message.
pub async fn finish_interaction(
    ctx: Context<'_>,
    interaction: &serenity::ComponentInteraction,
    content: impl Into<String>,
) {
    let _ = interaction
        .create_response(
            ctx,
            serenity::CreateInteractionResponse::UpdateMessage(
                serenity::CreateInteractionResponseMessage::new()
                    .content(content.into())
                    .embeds(vec![])
                    .components(vec![])
                    .allowed_mentions(no_allowed_mentions()),
            ),
        )
        .await;
}
