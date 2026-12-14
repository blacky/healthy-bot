//! Pure tag template evaluation (`{user}`, `{nick}`, `{arg:N}`, `{range}`,
//! `{set}`/`{get}`, `{if}`) and per-channel tag cooldown state machine.

use poise::serenity_prelude as serenity;
use rand::Rng;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct TagContext<'a> {
    pub author_mention: String,
    pub author_name: String,
    pub args: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluatedTag {
    pub text: String,
    pub asset_filename: Option<String>,
}

/// Maximum expanded byte length of a tag template during evaluation (prevents
/// exponential `{set}`/`{get}` memory-exhaustion DoS).
pub const MAX_TAG_EVAL_LEN: usize = 16 * 1024;
/// Maximum byte length stored for a single `{set:k|v}` variable.
const MAX_TAG_VAR_LEN: usize = 4 * 1024;
/// Maximum number of distinct `{set:...}` variables per tag evaluation.
const MAX_TAG_VARS: usize = 32;

const ESCAPED_LBRACE: char = '\u{FDD0}';
const ESCAPED_RBRACE: char = '\u{FDD1}';

fn escape_braces(s: &str) -> String {
    s.replace('{', &ESCAPED_LBRACE.to_string())
        .replace('}', &ESCAPED_RBRACE.to_string())
}

fn unescape_braces(s: String) -> String {
    s.replace(ESCAPED_LBRACE, "{").replace(ESCAPED_RBRACE, "}")
}

fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Evaluates a tag's template content safely, resolving variables, ranges, and conditionals.
pub fn evaluate_tag(
    raw_content: &str,
    ctx: &TagContext<'_>,
    asset_filename: Option<&str>,
) -> EvaluatedTag {
    let mut text = truncate_bytes(raw_content, MAX_TAG_EVAL_LEN).to_string();
    let mut vars: HashMap<String, String> = HashMap::new();

    // Iterate up to 50 passes to prevent infinite loops from any malformed input
    for _ in 0..50 {
        let Some(end) = text.find('}') else {
            break;
        };
        let Some(start) = text[..end].rfind('{') else {
            text.remove(end);
            continue;
        };

        let inner = &text[start + 1..end];
        let replacement = evaluate_inner_block(inner, ctx, &mut vars);

        let replaced_len = end + 1 - start;
        let new_len = text.len() - replaced_len + replacement.len();
        if new_len > MAX_TAG_EVAL_LEN {
            let allowed = MAX_TAG_EVAL_LEN.saturating_sub(text.len() - replaced_len);
            let clipped = truncate_bytes(&replacement, allowed);
            text.replace_range(start..=end, clipped);
            break;
        }

        text.replace_range(start..=end, &replacement);
    }

    let final_text = unescape_braces(text);
    EvaluatedTag {
        text: final_text.trim().to_string(),
        asset_filename: asset_filename.map(|s| s.to_string()),
    }
}

fn evaluate_inner_block(
    inner: &str,
    ctx: &TagContext<'_>,
    vars: &mut HashMap<String, String>,
) -> String {
    if inner == "user" {
        ctx.author_mention.clone()
    } else if inner == "nick" {
        escape_braces(&ctx.author_name)
    } else if inner == "args" {
        escape_braces(&ctx.args.join(" "))
    } else if inner == "randonline" {
        ctx.author_mention.clone()
    } else if let Some(rest) = inner.strip_prefix("arg:") {
        if let Ok(idx) = rest.parse::<usize>() {
            ctx.args
                .get(idx)
                .map(|s| escape_braces(s))
                .unwrap_or_default()
        } else {
            String::new()
        }
    } else if let Some(rest) = inner.strip_prefix("range:") {
        let mut parts = rest.split('|');
        if let (Some(min_s), Some(max_s)) = (parts.next(), parts.next()) {
            if let (Ok(min), Ok(max)) = (min_s.parse::<i64>(), max_s.parse::<i64>()) {
                if min <= max {
                    let mut rng = rand::thread_rng();
                    let val = rng.gen_range(min..=max);
                    return val.to_string();
                }
            }
        }
        String::new()
    } else if let Some(rest) = inner.strip_prefix("set:") {
        if let Some((k, v)) = rest.split_once('|') {
            if vars.len() < MAX_TAG_VARS || vars.contains_key(k) {
                let capped = truncate_bytes(v, MAX_TAG_VAR_LEN).to_string();
                vars.insert(k.to_string(), capped);
            }
        }
        String::new()
    } else if let Some(rest) = inner.strip_prefix("get:") {
        vars.get(rest).cloned().unwrap_or_default()
    } else if let Some(rest) = inner.strip_prefix("if:") {
        evaluate_if_block(rest)
    } else if inner.starts_with("attach:") {
        // {attach:...} tag wrapper is cleaned; assets are handled via asset_filename
        String::new()
    } else {
        // Unknown or unsupported macro block: strip it safely
        String::new()
    }
}

fn evaluate_if_block(body: &str) -> String {
    // Body format: LHS|=|RHS|then:THEN[|else:ELSE]
    let parts: Vec<&str> = body.split('|').collect();
    if parts.len() < 3 {
        return String::new();
    }

    let lhs = parts[0];
    let op = parts[1];
    let rhs = parts[2];

    let mut then_val = "";
    let mut else_val = "";

    for part in &parts[3..] {
        if let Some(val) = part.strip_prefix("then:") {
            then_val = val;
        } else if let Some(val) = part.strip_prefix("else:") {
            else_val = val;
        }
    }

    let is_true = match op {
        "=" => lhs == rhs,
        "!=" => lhs != rhs,
        _ => lhs == rhs,
    };

    if is_true {
        then_val.to_string()
    } else {
        else_val.to_string()
    }
}

/// State tracking for channel tag cooldowns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelCooldownState {
    pub last_success: std::time::Instant,
    pub warned: bool,
}

/// The decision outcome for a tag command invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagCooldownDecision {
    Permitted,
    RejectAndWarn { remaining_secs: u64 },
    RejectSilently,
}

/// Check if a tag command invocation is permitted by the channel cooldown.
///
/// Returns:
/// - `TagCooldownDecision::Permitted` if allowed (and updates the channel timestamp if not an edit).
/// - `TagCooldownDecision::RejectAndWarn` the first time an invocation is blocked during this cooldown window.
/// - `TagCooldownDecision::RejectSilently` if an invocation is blocked and the warning was already sent in this cooldown window.
pub fn check_and_update_tag_cooldown(
    channels: &mut HashMap<serenity::ChannelId, ChannelCooldownState>,
    channel_id: serenity::ChannelId,
    cooldown_secs: u64,
    is_edit: bool,
    now: std::time::Instant,
) -> TagCooldownDecision {
    if cooldown_secs == 0 || is_edit {
        return TagCooldownDecision::Permitted;
    }

    // Prune entries older than 3600 seconds to prevent unbounded memory growth
    channels.retain(|_, state| now.saturating_duration_since(state.last_success).as_secs() < 3600);

    if let Some(state) = channels.get_mut(&channel_id) {
        let elapsed = now.saturating_duration_since(state.last_success).as_secs();
        if elapsed < cooldown_secs {
            let remaining_secs = cooldown_secs.saturating_sub(elapsed).max(1);
            if !state.warned {
                state.warned = true;
                return TagCooldownDecision::RejectAndWarn { remaining_secs };
            } else {
                return TagCooldownDecision::RejectSilently;
            }
        }
    }

    channels.insert(
        channel_id,
        ChannelCooldownState {
            last_success: now,
            warned: false,
        },
    );
    TagCooldownDecision::Permitted
}

/// Discord's maximum character count for a single message.
pub const MAX_DISCORD_MESSAGE_CHARS: usize = 2000;
/// Wrapper length of ```` ```\n ```` + ```` \n``` ```` around each raw code-block chunk.
const RAW_CODEBLOCK_OVERHEAD_CHARS: usize = 8;
/// Maximum number of raw content characters per fenced code-block message.
pub const MAX_RAW_CODEBLOCK_CHUNK_CHARS: usize =
    MAX_DISCORD_MESSAGE_CHARS - RAW_CODEBLOCK_OVERHEAD_CHARS;

/// Formatted output for `!t raw` / `/tag raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawTagOutput {
    /// The tag has no text content (e.g. media-only tag).
    Empty,
    /// One or more Discord messages, each wrapped in a fenced code block (```` ``` ````)
    /// and guaranteed to be at most [`MAX_DISCORD_MESSAGE_CHARS`] characters.
    CodeBlocks(Vec<String>),
    /// Exact raw bytes attached as a `.txt` file (used when content contains ```` ``` ````).
    Attachment { filename: String, bytes: Vec<u8> },
}

fn sanitize_raw_filename(tag_name: &str) -> String {
    let cleaned: String = tag_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    let stem = if cleaned.is_empty() {
        "tag"
    } else {
        cleaned.as_str()
    };
    format!("{stem}.txt")
}

/// Split `content` into consecutive slices each containing at most `max_chars`
/// Unicode scalar values, preferring newline boundaries in the second half of a
/// chunk when available. Concatenating all returned slices reproduces `content`
/// byte-for-byte.
fn split_raw_chunks(content: &str, max_chars: usize) -> Vec<&str> {
    if content.is_empty() || max_chars == 0 {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < content.len() {
        let remaining = &content[start..];
        let end_rel = match remaining.char_indices().nth(max_chars) {
            Some((byte_idx, _)) => byte_idx,
            None => remaining.len(),
        };
        let end = start + end_rel;
        if end == content.len() {
            chunks.push(&content[start..end]);
            break;
        }
        let slice = &content[start..end];
        let split_at = match slice.rfind('\n') {
            Some(nl_rel) if nl_rel >= slice.len() / 2 => start + nl_rel + 1,
            _ => end,
        };
        chunks.push(&content[start..split_at]);
        start = split_at;
    }
    chunks
}

/// Format a tag's full raw content for Discord without truncating or mutating it.
///
/// - Empty content yields [`RawTagOutput::Empty`].
/// - Content containing triple backticks (```` ``` ````) yields [`RawTagOutput::Attachment`]
///   so Discord's fenced code block syntax is never broken and the exact raw bytes are preserved.
/// - All other content is split losslessly into fenced code-block messages of at most 2000 chars.
pub fn format_raw_tag(tag_name: &str, content: &str) -> RawTagOutput {
    if content.is_empty() {
        return RawTagOutput::Empty;
    }
    if content.contains("```") {
        return RawTagOutput::Attachment {
            filename: sanitize_raw_filename(tag_name),
            bytes: content.as_bytes().to_vec(),
        };
    }
    let blocks = split_raw_chunks(content, MAX_RAW_CODEBLOCK_CHUNK_CHARS)
        .into_iter()
        .map(|chunk| format!("```\n{chunk}\n```"))
        .collect();
    RawTagOutput::CodeBlocks(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plain_text() {
        let ctx = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &[],
        };
        let eval = evaluate_tag("Hello world!", &ctx, None);
        assert_eq!(eval.text, "Hello world!");
        assert_eq!(eval.asset_filename, None);
    }

    #[test]
    fn test_user_and_nick() {
        let ctx = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &[],
        };
        let eval = evaluate_tag("Hello {user}, your name is {nick}!", &ctx, None);
        assert_eq!(eval.text, "Hello <@123>, your name is Alice!");
    }

    #[test]
    fn test_args_and_arg_index() {
        let args = vec!["apple".into(), "banana".into()];
        let ctx = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &args,
        };
        let eval = evaluate_tag(
            "First: {arg:0}, Second: {arg:1}, Third: '{arg:2}', All: {args}",
            &ctx,
            None,
        );
        assert_eq!(
            eval.text,
            "First: apple, Second: banana, Third: '', All: apple banana"
        );
    }

    #[test]
    fn test_range() {
        let ctx = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &[],
        };
        let eval = evaluate_tag("Value: {range:5|10}", &ctx, None);
        assert!(eval.text.starts_with("Value: "));
        let num: i64 = eval.text.strip_prefix("Value: ").unwrap().parse().unwrap();
        assert!((5..=10).contains(&num));
    }

    #[test]
    fn test_meds_conditional() {
        let template = "{if:{arg:0}|=||then:blm take your meds|else:{arg:0} take your meds}";
        let ctx_empty = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &[],
        };
        let eval_empty = evaluate_tag(template, &ctx_empty, None);
        assert_eq!(eval_empty.text, "blm take your meds");

        let args_bob = vec!["Bob".into()];
        let ctx_bob = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &args_bob,
        };
        let eval_bob = evaluate_tag(template, &ctx_bob, None);
        assert_eq!(eval_bob.text, "Bob take your meds");
    }

    #[test]
    fn test_set_get_and_eightball() {
        let template =
            "{set:a|2}{if:{get:a}|=|0|then:No}{if:{get:a}|=|1|then:Maybe}{if:{get:a}|=|2|then:Yes}";
        let ctx = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &[],
        };
        let eval = evaluate_tag(template, &ctx, None);
        assert_eq!(eval.text, "Yes");
    }

    #[test]
    fn test_attach_stripped_when_asset_filename_present() {
        let template = "{attach:https://example.com/pic.png}";
        let ctx = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &[],
        };
        let eval = evaluate_tag(template, &ctx, Some("12345.png"));
        assert_eq!(eval.text, "");
        assert_eq!(eval.asset_filename, Some("12345.png".to_string()));
    }

    #[test]
    fn test_tag_cooldown_behavior() {
        let mut channels = HashMap::new();
        let ch1 = serenity::ChannelId::new(100);
        let ch2 = serenity::ChannelId::new(200);
        let t0 = std::time::Instant::now();

        // When cooldown_secs is 0, always permitted and doesn't record
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 0, false, t0),
            TagCooldownDecision::Permitted
        );
        assert!(channels.is_empty());

        // First call with 5s cooldown succeeds
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 5, false, t0),
            TagCooldownDecision::Permitted
        );
        assert!(channels.contains_key(&ch1));

        // First attempt during cooldown at t0 + 2s triggers RejectAndWarn (remaining: 3s)
        let t2 = t0 + std::time::Duration::from_secs(2);
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 5, false, t2),
            TagCooldownDecision::RejectAndWarn { remaining_secs: 3 }
        );

        // Immediate subsequent attempt during the same cooldown at t0 + 3s triggers RejectSilently
        let t3 = t0 + std::time::Duration::from_secs(3);
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 5, false, t3),
            TagCooldownDecision::RejectSilently
        );

        // Third attempt during same cooldown at t0 + 4s still triggers RejectSilently
        let t4 = t0 + std::time::Duration::from_secs(4);
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 5, false, t4),
            TagCooldownDecision::RejectSilently
        );

        // Call at t0 + 3s on a different channel succeeds
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch2, 5, false, t3),
            TagCooldownDecision::Permitted
        );

        // Message edit at t0 + 3s on ch1 succeeds without blocking
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 5, true, t3),
            TagCooldownDecision::Permitted
        );

        // Call at t0 + 6s on ch1 succeeds (5s elapsed)
        let t6 = t0 + std::time::Duration::from_secs(6);
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 5, false, t6),
            TagCooldownDecision::Permitted
        );

        // Subsequent call in new cooldown window at t6 + 1s warns again
        let t7 = t6 + std::time::Duration::from_secs(1);
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 5, false, t7),
            TagCooldownDecision::RejectAndWarn { remaining_secs: 4 }
        );

        // Another immediate try in this new window is silent again
        let t8 = t6 + std::time::Duration::from_secs(2);
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch1, 5, false, t8),
            TagCooldownDecision::RejectSilently
        );

        // Stale entries (>3600s) are pruned
        let t4000 = t0 + std::time::Duration::from_secs(4000);
        let ch3 = serenity::ChannelId::new(300);
        assert_eq!(
            check_and_update_tag_cooldown(&mut channels, ch3, 5, false, t4000),
            TagCooldownDecision::Permitted
        );
        assert!(!channels.contains_key(&ch1)); // ch1 was at t6, >3600s ago relative to t4000
        assert!(channels.contains_key(&ch3));
    }

    #[test]
    fn test_billion_laughs_expansion_is_bounded() {
        let seed = "A".repeat(256);
        let bomb = format!("{{set:x|{}}}", seed)
            + &"{set:x|{get:x}{get:x}{get:x}{get:x}}".repeat(12)
            + "{get:x}";
        let ctx = TagContext {
            author_mention: "<@123>".into(),
            author_name: "Alice".into(),
            args: &[],
        };
        let eval = evaluate_tag(&bomb, &ctx, None);
        assert!(eval.text.len() <= MAX_TAG_EVAL_LEN);
    }

    #[test]
    fn test_user_args_and_nick_cannot_inject_template_directives() {
        let args = vec!["{set:x|pwned}{get:x}{range:1|9}".to_string()];
        let ctx = TagContext {
            author_mention: "<@123>".into(),
            author_name: "{range:1|9}".into(),
            args: &args,
        };
        let eval = evaluate_tag("Hi {nick}, you passed {arg:0} ({args})", &ctx, None);
        assert_eq!(
            eval.text,
            "Hi {range:1|9}, you passed {set:x|pwned}{get:x}{range:1|9} ({set:x|pwned}{get:x}{range:1|9})"
        );
    }

    #[test]
    fn test_format_raw_tag_empty() {
        assert_eq!(format_raw_tag("gypsies", ""), RawTagOutput::Empty);
    }

    #[test]
    fn test_format_raw_tag_short_single_codeblock() {
        let content = "{set:a|{range:1|6}}hello *world*";
        let out = format_raw_tag("2022", content);
        assert_eq!(
            out,
            RawTagOutput::CodeBlocks(vec![format!("```\n{content}\n```")])
        );
    }

    #[test]
    fn test_format_raw_tag_triple_backticks_uses_attachment() {
        let content = "before\n```rust\nfn main() {}\n```\nafter";
        let out = format_raw_tag("my tag?🚀", content);
        assert_eq!(
            out,
            RawTagOutput::Attachment {
                filename: "mytag.txt".to_string(),
                bytes: content.as_bytes().to_vec(),
            }
        );

        let emoji_only = format_raw_tag("🥸", content);
        assert_eq!(
            emoji_only,
            RawTagOutput::Attachment {
                filename: "tag.txt".to_string(),
                bytes: content.as_bytes().to_vec(),
            }
        );
    }

    #[test]
    fn test_format_raw_tag_long_content_splits_losslessly_within_limit() {
        let line = "abcdefghij".repeat(10); // 100 chars
        let content = (0..45)
            .map(|i| format!("{i:02}:{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let RawTagOutput::CodeBlocks(blocks) = format_raw_tag("big", &content) else {
            panic!("expected CodeBlocks");
        };
        assert!(blocks.len() >= 3);
        let mut reconstructed = String::new();
        for block in &blocks {
            assert!(
                block.chars().count() <= MAX_DISCORD_MESSAGE_CHARS,
                "block exceeded 2000 chars: {}",
                block.chars().count()
            );
            let inner = block
                .strip_prefix("```\n")
                .and_then(|s| s.strip_suffix("\n```"))
                .expect("block must be wrapped in fenced code block");
            reconstructed.push_str(inner);
        }
        assert_eq!(reconstructed, content);
    }

    #[test]
    fn test_format_raw_tag_multibyte_unicode_chunking() {
        let content = "🎉".repeat(MAX_RAW_CODEBLOCK_CHUNK_CHARS + 5);
        let RawTagOutput::CodeBlocks(blocks) = format_raw_tag("party", &content) else {
            panic!("expected CodeBlocks");
        };
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].chars().count(), MAX_DISCORD_MESSAGE_CHARS);
        let reconstructed: String = blocks
            .iter()
            .map(|b| {
                b.strip_prefix("```\n")
                    .unwrap()
                    .strip_suffix("\n```")
                    .unwrap()
            })
            .collect();
        assert_eq!(reconstructed, content);
    }
}
