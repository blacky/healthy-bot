use super::{format_compact, format_number, WrappedBlurb, WrappedStats, MONTH_NAMES_FULL};
use crate::openai::{ChatMessage, ChatMessageRequestContent, OpenAIClient};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct RoastResponse {
    vibe_title: String,
    roast: String,
}

/// Deterministic fallback blurb if OpenAI is unavailable, restricted, or
/// returns unparseable output so `/wrapped` always renders a polished card.
pub fn fallback_blurb(stats: &WrappedStats, markov_quote: Option<String>) -> WrappedBlurb {
    let (peak_hour, chronotype) = stats.peak_hour_and_chronotype();
    let (busiest_idx, _) = stats.busiest_month();
    let busiest_month = MONTH_NAMES_FULL[busiest_idx];

    let vibe_title = if stats.longest_streak >= 30 {
        "Terminally online regular".to_string()
    } else if stats.total_ai_tokens() >= 25_000 {
        "Mark's favorite customer".to_string()
    } else if stats.tags_used + stats.tags_created >= 40 {
        "Resident tag archivist".to_string()
    } else {
        chronotype.to_string()
    };

    let roast_text = format!(
        "{} messages peaking around {:02}:00 in {}. Either you really love this server or you forgot how to close Discord.",
        format_number(stats.messages_sent),
        peak_hour,
        busiest_month
    );

    WrappedBlurb {
        vibe_title,
        roast_text,
        markov_quote,
    }
}

/// Ask OpenAI (in Mark's dry, cheeky voice) for a short archetype title and
/// 1-2 sentence year-end verdict based on the user's stats and stored memories.
/// Returns `(blurb, tokens_used)`.
pub async fn generate_roast_blurb(
    openai: &OpenAIClient,
    model: &str,
    display_name: &str,
    stats: &WrappedStats,
    facts: &[String],
    markov_quote: Option<String>,
) -> (WrappedBlurb, u32) {
    let (peak_hour, chronotype) = stats.peak_hour_and_chronotype();
    let (busiest_idx, busiest_count) = stats.busiest_month();
    let busiest_month = MONTH_NAMES_FULL[busiest_idx];

    let top_words = if stats.top_words.is_empty() {
        "none".to_string()
    } else {
        stats
            .top_words
            .iter()
            .map(|(w, c)| format!("{} ({})", w, c))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let facts_block = if facts.is_empty() {
        String::new()
    } else {
        let sample = facts
            .iter()
            .take(8)
            .map(|f| format!("- {}", f))
            .collect::<Vec<_>>()
            .join("\n");
        format!("\nThings Mark remembers about them:\n{}", sample)
    };

    let user_prompt = format!(
        "Write a year-end Wrapped blurb for Discord user \"{}\" for {}.\n\
         Stats:\n\
         - Messages: {} (server rank #{} of {})\n\
         - Words: {} (avg {:.1}/msg)\n\
         - Active days: {}, longest streak: {} days\n\
         - Busiest month: {} ({} messages)\n\
         - Peak hour: {:02}:00 ({})\n\
         - Top words: {}\n\
         - Mark AI chats: {}, tokens: {}, tldr calls: {}, tags used/created: {}/{}, reminders: {}, chimes: {}\n\
         {}\n\n\
         Respond with ONLY valid JSON matching:\n\
         {{\"vibe_title\": \"2 to 4 word dry archetype in sentence case, no emoji, max 32 chars\", \"roast\": \"1 to 2 punchy, friendly-banter sentences in Mark's sharp-witted tone, no emoji, no exclamation marks, max 190 chars\"}}",
        display_name,
        stats.year,
        format_number(stats.messages_sent),
        stats.message_rank,
        stats.total_ranked_users,
        format_number(stats.words_sent),
        stats.avg_words_per_message(),
        stats.active_days,
        stats.longest_streak,
        busiest_month,
        format_number(busiest_count),
        peak_hour,
        chronotype,
        top_words,
        stats.ai_chats,
        format_compact(stats.total_ai_tokens()),
        stats.tldr_calls,
        stats.tags_used,
        stats.tags_created,
        stats.reminders_created,
        stats.chimes_received,
        facts_block,
    );

    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            name: None,
            content: ChatMessageRequestContent::Text(
                "You are Mark, a sharp-witted, dry, banter-heavy Discord friend writing a \
                 year-end Wrapped card verdict. Keep it clever, grounded in the real stats, \
                 never mean-spirited, zero emojis, zero exclamation marks. Output raw JSON only."
                    .to_string(),
            ),
        },
        ChatMessage {
            role: "user".to_string(),
            name: None,
            content: ChatMessageRequestContent::Text(user_prompt),
        },
    ];

    match openai
        .create_chat_with_max_tokens(model, messages, Some(220))
        .await
    {
        Ok(resp) => {
            let tokens = resp.usage.as_ref().map(|u| u.total_tokens).unwrap_or(0);
            let raw = resp
                .choices
                .first()
                .map(|c| c.message.content_text())
                .unwrap_or("");
            if let Some(parsed) = parse_roast_json(raw) {
                let vibe_title = sanitize_blurb_text(&parsed.vibe_title, 36);
                let roast_text = sanitize_blurb_text(&parsed.roast, 210);
                if !vibe_title.is_empty() && !roast_text.is_empty() {
                    return (
                        WrappedBlurb {
                            vibe_title,
                            roast_text,
                            markov_quote,
                        },
                        tokens,
                    );
                }
            }
            (fallback_blurb(stats, markov_quote), tokens)
        }
        Err(e) => {
            log::warn!("Wrapped roast OpenAI call failed, using fallback: {:?}", e);
            (fallback_blurb(stats, markov_quote), 0)
        }
    }
}

fn parse_roast_json(raw: &str) -> Option<RoastResponse> {
    let trimmed = raw.trim();
    // Strip optional ```json ... ``` fences.
    let without_fences = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed)
        .trim();
    let without_fences = without_fences
        .strip_suffix("```")
        .unwrap_or(without_fences)
        .trim();

    if let Ok(parsed) = serde_json::from_str::<RoastResponse>(without_fences) {
        return Some(parsed);
    }

    // Fallback: slice between first '{' and last '}'.
    let start = without_fences.find('{')?;
    let end = without_fences.rfind('}')?;
    if end > start {
        serde_json::from_str::<RoastResponse>(&without_fences[start..=end]).ok()
    } else {
        None
    }
}

fn sanitize_blurb_text(input: &str, max_chars: usize) -> String {
    let collapsed = input
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches('"')
        .to_string();
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= max_chars {
        collapsed
    } else {
        let mut s: String = chars[..max_chars.saturating_sub(1)].iter().collect();
        s = s.trim_end().to_string();
        s.push('…');
        s
    }
}
