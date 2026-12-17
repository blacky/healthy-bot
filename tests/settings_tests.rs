mod common;
use common::setup_test_db;
use healthy_bot::db;

#[tokio::test]
async fn test_db_settings_read() {
    let (pool, _temp) = setup_test_db().await;

    let db_settings: Vec<db::Setting> = sqlx::query_as::<_, db::Setting>("SELECT * FROM setting")
        .fetch_all(&pool)
        .await
        .unwrap();

    assert!(db_settings.is_empty());
}

#[test]
fn test_settings_defaults_redaction_and_internal_key_protection() {
    use healthy_bot::settings;

    assert!(settings::is_secret_setting("ai_initial_prompt"));
    assert!(settings::is_secret_setting("random_chime_prompt"));
    assert!(!settings::is_secret_setting("ai_chat_model"));

    assert!(settings::default_bool("reminder_pings", false));
    assert_eq!(settings::default_u64("ai_cooldown_seconds", 0), 60);
    assert_eq!(settings::default_u32("ai_context_messages", 0), 5);
    assert_eq!(settings::default_str("ai_chat_model"), Some("gpt-4o"));
    assert_eq!(settings::default_str("main_text_channel"), None);

    assert!(settings::validate_setting("_memory_last_scanned_message_id", "123").is_err());
    assert!(settings::validate_setting("ai_cooldown_seconds", "60").is_ok());
    assert!(settings::validate_setting("ai_context_messages", "0").is_ok());
    assert!(settings::validate_setting("ai_context_messages", "20").is_ok());
    assert!(settings::validate_setting("ai_context_messages", "21").is_err());
    assert!(settings::validate_setting("ai_context_messages", "-1").is_err());
    assert!(settings::validate_setting("ai_context_messages", "abc").is_err());
    assert!(settings::validate_setting("ai_chat_model", "o3").is_ok());
    assert!(settings::validate_setting("ai_chat_model", "o1").is_ok());

    assert!(settings::parse_bool("true", false));
    assert!(settings::parse_bool(" TRUE ", false));
    assert!(!settings::parse_bool("false", true));
    assert!(settings::parse_bool("garbage", true));
    assert!(!settings::parse_bool("garbage", false));
}
