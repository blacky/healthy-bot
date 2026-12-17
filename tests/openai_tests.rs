use healthy_bot::openai::sanitize_name;

#[test]
fn keeps_valid_names_unchanged() {
    assert_eq!(sanitize_name("cool_user-123"), "cool_user-123");
}

#[test]
fn replaces_spaces_and_dots() {
    assert_eq!(sanitize_name("John Doe.42"), "John_Doe_42");
}

#[test]
fn replaces_unicode() {
    // Each non-ASCII char becomes a single `_`.
    assert_eq!(sanitize_name("café"), "caf_");
    assert_eq!(sanitize_name("🎉party🎉"), "_party_");
}

#[test]
fn falls_back_when_nothing_valid_remains() {
    assert_eq!(sanitize_name(""), "user");
}

#[test]
fn truncates_to_64_chars() {
    let long = "a".repeat(100);
    assert_eq!(sanitize_name(&long).chars().count(), 64);
}

#[test]
fn test_chat_request_max_tokens_serialization() {
    use healthy_bot::openai::ChatRequest;

    let req = ChatRequest {
        model: "gpt-4o".to_string(),
        messages: vec![],
        max_completion_tokens: Some(300),
        response_format: Some(serde_json::json!({"type": "json_object"})),
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains("\"max_completion_tokens\":300"));
    assert!(json.contains("\"response_format\""));

    let req_no_tokens = ChatRequest {
        model: "gpt-4o".to_string(),
        messages: vec![],
        max_completion_tokens: None,
        response_format: None,
    };
    let json_no_tokens = serde_json::to_string(&req_no_tokens).unwrap();
    assert!(!json_no_tokens.contains("max_completion_tokens"));
    assert!(!json_no_tokens.contains("response_format"));
}

#[test]
fn test_chat_response_usage_deserialization() {
    use healthy_bot::openai::ChatResponse;

    let raw = r#"{
        "choices": [{"message": {"content": "Hello"}, "finish_reason": "stop"}],
        "usage": {
            "prompt_tokens": 10,
            "completion_tokens": 20,
            "total_tokens": 30
        }
    }"#;

    let resp: ChatResponse = serde_json::from_str(raw).unwrap();
    assert_eq!(resp.choices.len(), 1);
    assert_eq!(resp.choices[0].message.content_text(), "Hello");
    assert_eq!(resp.choices[0].finish_reason.as_deref(), Some("stop"));
    let usage = resp.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 20);
    assert_eq!(usage.total_tokens, 30);
}

#[test]
fn test_chat_response_truncation_and_refusal_deserialization() {
    use healthy_bot::openai::ChatResponse;

    // Test length finish_reason with null content (e.g. max tokens hit during reasoning)
    let raw_length = r#"{
        "choices": [{"message": {"content": null}, "finish_reason": "length"}]
    }"#;
    let resp_length: ChatResponse = serde_json::from_str(raw_length).unwrap();
    assert_eq!(resp_length.choices[0].message.content_text(), "");
    assert_eq!(
        resp_length.choices[0].finish_reason.as_deref(),
        Some("length")
    );

    // Test safety refusal
    let raw_refusal = r#"{
        "choices": [{"message": {"content": null, "refusal": "Cannot process"}, "finish_reason": "stop"}]
    }"#;
    let resp_refusal: ChatResponse = serde_json::from_str(raw_refusal).unwrap();
    assert_eq!(resp_refusal.choices[0].message.content_text(), "");
    assert_eq!(
        resp_refusal.choices[0].message.refusal.as_deref(),
        Some("Cannot process")
    );
}

#[test]
fn openai_client_debug_redacts_api_key() {
    let secret = "sk-super-secret-key-12345";
    let client = healthy_bot::openai::OpenAIClient::new(secret.to_string());
    let dbg = format!("{:?}", client);
    assert!(!dbg.contains(secret));
    assert!(dbg.contains("[REDACTED]"));
}

#[test]
fn is_public_ip_blocks_internal_and_allows_public() {
    use healthy_bot::openai::is_public_ip;
    use std::net::IpAddr;

    // Blocked non-public addresses
    for addr in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "::1",
        "::",
        "fc00::1",
        "fe80::1",
        "2001:db8::1",
        "64:ff9b::127.0.0.1",
        "100::1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
    ] {
        let ip: IpAddr = addr.parse().unwrap();
        assert!(!is_public_ip(ip), "expected {} to be blocked", addr);
    }

    // Allowed public addresses
    for addr in [
        "1.1.1.1",
        "8.8.8.8",
        "93.184.216.34",
        "2606:4700:4700::1111",
    ] {
        let ip: IpAddr = addr.parse().unwrap();
        assert!(is_public_ip(ip), "expected {} to be allowed", addr);
    }
}

#[test]
fn parse_json_object_handles_plain_fenced_and_prose() {
    use healthy_bot::openai::parse_json_object;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Sample {
        key: String,
    }

    let plain: Sample = parse_json_object(r#"{"key":"ok"}"#).unwrap();
    assert_eq!(plain.key, "ok");

    let fenced: Sample = parse_json_object("```json\n{\"key\":\"fenced\"}\n```").unwrap();
    assert_eq!(fenced.key, "fenced");

    let prose: Sample = parse_json_object("Sure, here it is: {\"key\":\"salvaged\"}!").unwrap();
    assert_eq!(prose.key, "salvaged");

    assert!(parse_json_object::<Sample>("").is_err());
    assert!(parse_json_object::<Sample>("{\"key\": ").is_err());
}

#[test]
fn model_supports_vision_matches_expected_families() {
    use healthy_bot::openai::model_supports_vision;

    assert!(model_supports_vision("gpt-4o"));
    assert!(model_supports_vision("gpt-4o-mini"));
    assert!(model_supports_vision("gpt-5.1"));
    assert!(model_supports_vision("o1"));
    assert!(model_supports_vision("o3-mini"));
    assert!(!model_supports_vision("gpt-3.5-turbo"));
}

#[test]
fn chat_message_content_display_shows_attached_image_counts() {
    use healthy_bot::openai::{ChatMessageRequestContent, ContentPart, ImageUrlTarget};

    let mixed = ChatMessageRequestContent::Parts(vec![
        ContentPart::Text {
            text: "Look at this tweet".to_string(),
        },
        ContentPart::ImageUrl {
            image_url: ImageUrlTarget {
                url: "data:image/jpeg;base64,AAA".to_string(),
                detail: Some("low".to_string()),
            },
        },
    ]);
    assert_eq!(mixed.to_string(), "Look at this tweet [+1 image(s)]");

    let image_only = ChatMessageRequestContent::Parts(vec![ContentPart::ImageUrl {
        image_url: ImageUrlTarget {
            url: "data:image/jpeg;base64,AAA".to_string(),
            detail: Some("low".to_string()),
        },
    }]);
    assert_eq!(image_only.to_string(), "[1 image(s)]");
}
