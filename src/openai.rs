//! OpenAI Chat Completions client, request/response types, structured JSON
//! salvage helpers, and SSRF-safe vision media preparation.

use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

static IMAGE_URL_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)https?://\S+?\.(?:png|jpg|jpeg|webp|gif)(?:\?\S*)?").unwrap()
});

static SAFE_IMAGE_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("Failed to build safe image HTTP client")
});

/// Shared HTTP client with redirects disabled and a 15-second timeout for
/// downloading untrusted/external media (vision URLs, Discord CDN assets, avatars).
pub fn safe_image_client() -> &'static reqwest::Client {
    &SAFE_IMAGE_CLIENT
}

/// Whether an OpenAI model name supports vision (image_url) inputs.
pub fn model_supports_vision(model: &str) -> bool {
    let model_lower = model.to_lowercase();
    model_lower.contains("gpt-4o")
        || model_lower.contains("gpt-5")
        || model_lower.contains("o1")
        || model_lower.contains("o3")
}

/// Deserialize a JSON object returned by an LLM, tolerating optional markdown
/// code fences or surrounding prose by salvaging the substring between the
/// first `{` and last `}`.
pub fn parse_json_object<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty JSON response".to_string());
    }

    let without_fences = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed)
        .trim();
    let without_fences = without_fences
        .strip_suffix("```")
        .unwrap_or(without_fences)
        .trim();

    serde_json::from_str::<T>(without_fences)
        .or_else(
            |_| match (without_fences.find('{'), without_fences.rfind('}')) {
                (Some(start), Some(end)) if end > start => {
                    serde_json::from_str::<T>(&without_fences[start..=end])
                }
                _ => Err(serde_json::Error::io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "No JSON object found",
                ))),
            },
        )
        .map_err(|e| format!("Failed to parse JSON object: {}", e))
}

/// Sanitize a display name for OpenAI's chat `name` field.
///
/// OpenAI requires `name` to match `^[a-zA-Z0-9_-]+$` (max 64 chars). Discord
/// usernames routinely contain spaces, dots, and Unicode, which causes the API
/// to reject the whole request with a 400. Disallowed characters are replaced
/// with `_`; if nothing valid remains, we fall back to `"user"`.
pub fn sanitize_name(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();

    if sanitized.is_empty() {
        "user".to_string()
    } else {
        sanitized
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChatMessageRequestContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl std::fmt::Display for ChatMessageRequestContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(s) => f.write_str(s),
            Self::Parts(parts) => {
                let mut first = true;
                let mut image_count = 0usize;
                for part in parts {
                    match part {
                        ContentPart::Text { text } => {
                            if !first {
                                f.write_str(" ")?;
                            }
                            f.write_str(text)?;
                            first = false;
                        }
                        ContentPart::ImageUrl { .. } => {
                            image_count += 1;
                        }
                    }
                }
                if first {
                    if image_count > 0 {
                        write!(f, "[{} image(s)]", image_count)?;
                    } else {
                        f.write_str("[Image/Media]")?;
                    }
                } else if image_count > 0 {
                    write!(f, " [+{} image(s)]", image_count)?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ContentPart {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image_url")]
    ImageUrl { image_url: ImageUrlTarget },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageUrlTarget {
    pub url: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub name: Option<String>,
    pub content: ChatMessageRequestContent,
}

#[derive(Debug, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ChatUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

#[derive(Debug, Deserialize)]
pub struct ChatResponse {
    pub choices: Vec<ChatChoice>,
    pub usage: Option<ChatUsage>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ChatChoice {
    pub message: ChatMessageContent,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ChatMessageContent {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub refusal: Option<String>,
}

impl ChatMessageContent {
    /// Returns the text content if present and non-empty, otherwise `""`.
    pub fn content_text(&self) -> &str {
        self.content.as_deref().unwrap_or("")
    }
}

#[derive(Clone)]
pub struct OpenAIClient {
    pub client: Client,
    pub api_key: String,
}

impl std::fmt::Debug for OpenAIClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAIClient")
            .field("client", &self.client)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl OpenAIClient {
    pub fn new(api_key: String) -> Self {
        Self {
            client: Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                // Falling back to Client::default() would silently drop the
                // timeout, risking a hung request stalling the bot. A build
                // failure here means TLS init is broken, so fail loudly instead.
                .expect("Failed to build OpenAI HTTP client"),
            api_key,
        }
    }

    pub async fn create_chat(
        &self,
        model: &str,
        messages: Vec<ChatMessage>,
    ) -> Result<ChatResponse, crate::Error> {
        self.create_chat_with_max_tokens(model, messages, None)
            .await
    }

    pub async fn create_chat_with_max_tokens(
        &self,
        model: &str,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> Result<ChatResponse, crate::Error> {
        self.create_chat_structured(model, messages, max_tokens, None)
            .await
    }

    pub async fn create_chat_structured(
        &self,
        model: &str,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
        response_format: Option<serde_json::Value>,
    ) -> Result<ChatResponse, crate::Error> {
        let response = self
            .client
            .post("https://api.openai.com/v1/chat/completions")
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&ChatRequest {
                model: model.to_string(),
                messages,
                max_completion_tokens: max_tokens,
                response_format,
            })
            .send()
            .await?;

        parse_response(response).await
    }
}

/// Turn a raw response into the expected payload, surfacing API errors clearly.
///
/// On a non-2xx status, OpenAI returns an error-shaped JSON body that would
/// otherwise fail to deserialize into the success type and produce a misleading
/// serde error. We check the status first and include the real status + body.
async fn parse_response<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, crate::Error> {
    let status = response.status();
    let body = response.text().await?;

    if !status.is_success() {
        return Err(format!("OpenAI API returned {}: {}", status, body.trim()).into());
    }

    serde_json::from_str(&body)
        .map_err(|e| format!("Failed to parse OpenAI response ({}): {}", e, body.trim()).into())
}

/// Maximum size (10 MiB) accepted for vision image attachments and URLs.
pub const MAX_VISION_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Returns `true` only if `ip` is a globally routable public IP address.
/// Rejects loopback, private LAN/Docker ranges, link-local / cloud metadata,
/// CGNAT, multicast, broadcast, unspecified, and IPv4-mapped non-public addresses.
pub fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let is_this_net = octets[0] == 0;
            let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
            let is_reserved = octets[0] >= 240;
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || is_cgnat
                || is_this_net
                || is_benchmark
                || is_reserved)
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(std::net::IpAddr::V4(v4));
            }
            let segs = v6.segments();
            let seg0 = segs[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            let is_doc = seg0 == 0x2001 && segs[1] == 0x0db8;
            let is_nat64 = seg0 == 0x0064
                && segs[1] == 0xff9b
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0;
            let is_discard = seg0 == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0;
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_ula
                || is_link_local
                || is_doc
                || is_nat64
                || is_discard)
        }
    }
}

/// Validate that `url_str` is an `http`/`https` URL whose DNS resolution yields
/// only globally routable public IP addresses (SSRF protection).
pub async fn is_safe_public_url(url_str: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url_str) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let port = parsed.port_or_known_default().unwrap_or(80);

    let is_safe = match tokio::net::lookup_host((host, port)).await {
        Ok(addrs) => {
            let list: Vec<_> = addrs.collect();
            !list.is_empty() && list.iter().all(|a| is_public_ip(a.ip()))
        }
        Err(_) => false,
    };
    is_safe
}

/// Read an HTTP response body up to `max_bytes`, aborting early if the body
/// exceeds the limit (prevents OOM crashes from oversized remote files).
pub async fn read_bounded_bytes(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if let Some(len) = response.content_length() {
        if len as usize > max_bytes {
            return None;
        }
    }
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    Some(buf)
}

fn clean_mime_type(raw: Option<&str>) -> &str {
    raw.and_then(|ct| ct.split(';').next())
        .map(str::trim)
        .filter(|ct| ct.starts_with("image/"))
        .unwrap_or("image/jpeg")
}

/// Fetch an external image URL with SSRF protection, no redirects, and a 10 MiB
/// cap, returning a base64 `ContentPart::ImageUrl` on success.
async fn fetch_safe_image_part(url: &str) -> Option<ContentPart> {
    if !is_safe_public_url(url).await {
        log::warn!("Blocked unsafe or non-public image URL: {}", url);
        return None;
    }

    match SAFE_IMAGE_CLIENT.get(url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|val| val.to_str().ok())
                .map(|s| s.to_string());

            let is_image = content_type
                .as_deref()
                .map(|ct| ct.starts_with("image/"))
                .unwrap_or(false);

            if is_image {
                if let Some(bytes) = read_bounded_bytes(resp, MAX_VISION_IMAGE_BYTES).await {
                    use base64::{engine::general_purpose, Engine as _};
                    let base64_data = general_purpose::STANDARD.encode(&bytes);
                    let mime_type = clean_mime_type(content_type.as_deref());
                    let data_url = format!("data:{};base64,{}", mime_type, base64_data);
                    return Some(ContentPart::ImageUrl {
                        image_url: ImageUrlTarget {
                            url: data_url,
                            detail: Some("low".to_string()),
                        },
                    });
                } else {
                    log::warn!("Image URL exceeded size limit or failed to read: {}", url);
                }
            }
        }
        Ok(_) => {}
        Err(e) => {
            log::error!("Failed to fetch image URL {}: {:?}", url, e);
        }
    }
    None
}

/// Build chat message request content with vision support, downloading attachments,
/// inline image URLs, and extra embed/tweet image URLs when vision is enabled.
pub async fn build_message_content(
    text: &str,
    attachments: &[poise::serenity_prelude::Attachment],
    extra_image_urls: &[String],
    supports_vision: bool,
) -> ChatMessageRequestContent {
    if !supports_vision {
        return ChatMessageRequestContent::Text(text.to_string());
    }

    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(ContentPart::Text {
            text: text.to_string(),
        });
    }

    let mut image_count = 0;

    // 1. Process attachments
    for attachment in attachments {
        if image_count >= 2 {
            break;
        }

        if attachment.size as usize > MAX_VISION_IMAGE_BYTES {
            log::warn!(
                "Skipping oversized attachment {} ({} bytes)",
                attachment.filename,
                attachment.size
            );
            continue;
        }

        let is_image = attachment
            .content_type
            .as_deref()
            .map(|ct| ct.starts_with("image/"))
            .unwrap_or_else(|| {
                let name = attachment.filename.to_lowercase();
                name.ends_with(".png")
                    || name.ends_with(".jpg")
                    || name.ends_with(".jpeg")
                    || name.ends_with(".webp")
                    || name.ends_with(".gif")
            });

        if is_image {
            match attachment.download().await {
                Ok(bytes) if bytes.len() <= MAX_VISION_IMAGE_BYTES => {
                    use base64::{engine::general_purpose, Engine as _};
                    let base64_data = general_purpose::STANDARD.encode(&bytes);
                    let mime_type = clean_mime_type(attachment.content_type.as_deref());
                    let data_url = format!("data:{};base64,{}", mime_type, base64_data);
                    parts.push(ContentPart::ImageUrl {
                        image_url: ImageUrlTarget {
                            url: data_url,
                            detail: Some("low".to_string()),
                        },
                    });
                    image_count += 1;
                }
                Ok(bytes) => {
                    log::warn!(
                        "Skipping oversized downloaded attachment {} ({} bytes)",
                        attachment.filename,
                        bytes.len()
                    );
                }
                Err(e) => {
                    log::error!(
                        "Failed to download attachment {}: {:?}",
                        attachment.filename,
                        e
                    );
                }
            }
        }
    }

    // 2. Process image URLs from text (with SSRF protection, no redirects, and size cap)
    let mut seen_urls = std::collections::HashSet::new();
    if image_count < 2 {
        for mat in IMAGE_URL_REGEX.find_iter(text) {
            if image_count >= 2 {
                break;
            }
            let url = mat.as_str();
            if !seen_urls.insert(url.to_string()) {
                continue;
            }
            if let Some(part) = fetch_safe_image_part(url).await {
                parts.push(part);
                image_count += 1;
            }
        }
    }

    // 3. Process extra image URLs (from Discord embeds and fetched tweet photos)
    if image_count < 2 {
        for url in extra_image_urls {
            if image_count >= 2 {
                break;
            }
            if !seen_urls.insert(url.clone()) {
                continue;
            }
            if let Some(part) = fetch_safe_image_part(url).await {
                parts.push(part);
                image_count += 1;
            }
        }
    }

    if parts.is_empty() {
        ChatMessageRequestContent::Text(text.to_string())
    } else if parts.len() == 1 {
        match parts.remove(0) {
            ContentPart::Text { text } => ChatMessageRequestContent::Text(text),
            other => ChatMessageRequestContent::Parts(vec![other]),
        }
    } else {
        ChatMessageRequestContent::Parts(parts)
    }
}
