//! Local tag media storage, extension sanitization, and Discord CDN asset downloading.

use crate::db;
use poise::serenity_prelude as serenity;
use std::sync::LazyLock;

/// Maximum size (25 MiB) accepted for tag media attachments and CDN downloads.
pub const MAX_TAG_ASSET_BYTES: usize = 25 * 1024 * 1024;

static ATTACH_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"\{attach:(https?://(?:cdn\.discordapp\.com|media\.discordapp\.net)/attachments/[^}]+)\}",
    )
    .unwrap()
});

static URL_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"https?://(?:cdn\.discordapp\.com|media\.discordapp\.net)/attachments/[^\s<>]+",
    )
    .unwrap()
});

/// Extract a safe, lowercase ASCII-alphanumeric file extension (1..=5 chars)
/// from a filename or URL, falling back to `"png"` if invalid or missing.
pub fn sanitize_extension(name_or_url: &str) -> String {
    let without_query = name_or_url.split('?').next().unwrap_or(name_or_url);
    let basename = without_query.rsplit(['/', '\\']).next().unwrap_or("");
    if let Some((_, ext)) = basename.rsplit_once('.') {
        if !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
            return ext.to_ascii_lowercase();
        }
    }
    "png".to_string()
}

/// Resolve the directory used to store downloaded tag media files.
pub fn get_tag_assets_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("TAG_ASSETS_DIR") {
        std::path::PathBuf::from(dir)
    } else if std::path::Path::new("/healthybot/data").exists() {
        std::path::PathBuf::from("/healthybot/data/tag_assets")
    } else {
        std::path::PathBuf::from("data/tag_assets")
    }
}

pub async fn save_attachment(
    attachment: &serenity::all::Attachment,
    filename: &str,
) -> Option<String> {
    if attachment.size as usize > MAX_TAG_ASSET_BYTES {
        log::warn!(
            "Skipping oversized tag attachment {} ({} bytes)",
            attachment.filename,
            attachment.size
        );
        return None;
    }
    let assets_dir = get_tag_assets_dir();
    let target_path = db::safe_asset_path(&assets_dir, filename)?;
    if let Ok(bytes) = attachment.download().await {
        if bytes.len() > MAX_TAG_ASSET_BYTES {
            log::warn!(
                "Skipping oversized downloaded tag attachment {} ({} bytes)",
                attachment.filename,
                bytes.len()
            );
            return None;
        }
        tokio::fs::create_dir_all(&assets_dir).await.ok()?;
        if tokio::fs::write(&target_path, &bytes).await.is_ok() {
            return Some(filename.to_string());
        }
    }
    None
}

async fn download_discord_cdn_url(url: &str, file_stem: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    if host != "cdn.discordapp.com" && host != "media.discordapp.net" {
        return None;
    }

    let resp = crate::openai::safe_image_client()
        .get(parsed)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
        )
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        return None;
    }

    let bytes = crate::openai::read_bounded_bytes(resp, MAX_TAG_ASSET_BYTES).await?;

    let ext = sanitize_extension(url);
    let filename = format!("{}.{}", file_stem, ext);
    let assets_dir = get_tag_assets_dir();
    let target_path = db::safe_asset_path(&assets_dir, &filename)?;

    tokio::fs::create_dir_all(&assets_dir).await.ok()?;
    tokio::fs::write(&target_path, &bytes).await.ok()?;

    Some(filename)
}

async fn extract_and_download_discord_cdn_asset(
    content: &str,
    file_stem: &str,
) -> (String, Option<String>) {
    // 1. Check for {attach:https://cdn.discordapp.com/attachments/...}
    if let Some(caps) = ATTACH_REGEX.captures(content) {
        if let Some(m) = caps.get(1) {
            if let Some(filename) = download_discord_cdn_url(m.as_str(), file_stem).await {
                let cleaned = ATTACH_REGEX.replace(content, "").trim().to_string();
                return (cleaned, Some(filename));
            }
        }
    }

    // 2. Check for bare Discord CDN attachment URL in content
    if let Some(m) = URL_REGEX.find(content) {
        if let Some(filename) = download_discord_cdn_url(m.as_str(), file_stem).await {
            let cleaned = URL_REGEX.replace(content, "").trim().to_string();
            return (cleaned, Some(filename));
        }
    }

    (content.to_string(), None)
}

/// Resolve a tag's content and optional local asset filename from an uploaded
/// attachment or embedded Discord CDN link, falling back to `existing_asset`.
pub async fn resolve_tag_media(
    raw_content: &str,
    attachment: Option<&serenity::all::Attachment>,
    file_stem: &str,
    existing_asset: Option<String>,
) -> (String, Option<String>) {
    if let Some(att) = attachment {
        let ext = sanitize_extension(&att.filename);
        let filename = format!("{}.{}", file_stem, ext);
        if let Some(saved) = save_attachment(att, &filename).await {
            return (raw_content.to_string(), Some(saved));
        }
    }

    let (cleaned_content, cdn_asset) =
        extract_and_download_discord_cdn_asset(raw_content, file_stem).await;
    let final_asset = cdn_asset.or(existing_asset);
    (cleaned_content, final_asset)
}
