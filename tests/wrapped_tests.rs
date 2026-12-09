use chrono::{NaiveDate, TimeZone};
use chrono_tz::Europe::Amsterdam;
use healthy_bot::{db, settings, wrapped};
use sqlx::sqlite::SqlitePoolOptions;
use tempfile::NamedTempFile;

async fn setup_test_pool() -> (sqlx::SqlitePool, NamedTempFile) {
    let tmp = NamedTempFile::new().expect("create temp db");
    let url = format!("sqlite:{}", tmp.path().to_str().unwrap());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("connect sqlite");
    sqlx::migrate!().run(&pool).await.expect("run migrations");
    (pool, tmp)
}

#[test]
fn test_extract_trackable_words_filters_mentions_urls_and_stopwords() {
    let content =
        "Hey <@123456> check https://example.com <:kekw:999> actually deploy coffee coffee het een!";
    let words = wrapped::extract_trackable_words(content);
    assert_eq!(words.get("deploy"), Some(&1));
    assert_eq!(words.get("coffee"), Some(&2));
    assert!(!words.contains_key("actually")); // English stopword
    assert!(!words.contains_key("het")); // Dutch stopword
    assert!(!words.contains_key("een")); // Dutch stopword
    assert!(!words.contains_key("https"));
    assert!(!words.contains_key("kekw"));
}

#[test]
fn test_compute_streak_update() {
    let d1 = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
    let d2 = NaiveDate::from_ymd_opt(2027, 3, 11).unwrap();
    let d4 = NaiveDate::from_ymd_opt(2027, 3, 13).unwrap();

    // First day
    assert_eq!(wrapped::compute_streak_update(None, d1, 0, 0, 0), (1, 1, 1));
    // Same day does not double-count
    assert_eq!(
        wrapped::compute_streak_update(Some("2027-03-10"), d1, 1, 1, 1),
        (1, 1, 1)
    );
    // Consecutive day increments streak
    assert_eq!(
        wrapped::compute_streak_update(Some("2027-03-10"), d2, 1, 1, 1),
        (2, 2, 2)
    );
    // Gap resets current streak but keeps longest
    assert_eq!(
        wrapped::compute_streak_update(Some("2027-03-11"), d4, 2, 2, 5),
        (3, 1, 5)
    );
}

#[test]
fn test_determine_chronotype() {
    let mut hourly = [0i64; 24];
    hourly[2] = 50;
    hourly[3] = 20;
    assert_eq!(wrapped::determine_chronotype(&hourly), (2, "Night owl"));

    let mut evening = [0i64; 24];
    evening[21] = 80;
    assert_eq!(
        wrapped::determine_chronotype(&evening),
        (21, "Prime-time chatter")
    );
}

#[test]
fn test_availability_and_admin_bypass() {
    let nov_15 = Amsterdam.with_ymd_and_hms(2027, 11, 15, 12, 0, 0).unwrap();
    let dec_09 = Amsterdam.with_ymd_and_hms(2027, 12, 9, 23, 59, 0).unwrap();
    let dec_10 = Amsterdam.with_ymd_and_hms(2027, 12, 10, 0, 0, 0).unwrap();
    let dec_31 = Amsterdam.with_ymd_and_hms(2027, 12, 31, 23, 59, 0).unwrap();
    let jan_01 = Amsterdam.with_ymd_and_hms(2028, 1, 1, 0, 0, 0).unwrap();

    // Non-admin blocked before cutoff (Dec 10)
    assert!(wrapped::check_availability(true, "12-10", nov_15, None, false).is_err());
    assert!(wrapped::check_availability(true, "12-10", dec_09, None, false).is_err());
    // Admin bypasses date gate & disabled gate and can view any year
    assert_eq!(
        wrapped::check_availability(false, "12-10", nov_15, None, true),
        Ok(2027)
    );
    assert_eq!(
        wrapped::check_availability(true, "12-10", jan_01, Some(2027), true),
        Ok(2027)
    );
    // Non-admin allowed from cutoff (Dec 10) through Dec 31
    assert_eq!(
        wrapped::check_availability(true, "12-10", dec_10, None, false),
        Ok(2027)
    );
    assert_eq!(
        wrapped::check_availability(true, "12-10", dec_31, None, false),
        Ok(2027)
    );
    // Once the new year starts (Jan 1, 2028), non-admins are locked again until Dec 10, 2028
    assert!(wrapped::check_availability(true, "12-10", jan_01, None, false).is_err());
    assert!(wrapped::check_availability(true, "12-10", jan_01, Some(2027), false).is_err());
    // Non-admin blocked when disabled
    assert!(wrapped::check_availability(false, "off", dec_10, None, false).is_err());
    // Non-admin allowed year-round when cutoff is "off"
    assert_eq!(
        wrapped::check_availability(true, "off", nov_15, None, false),
        Ok(2027)
    );
}

#[test]
fn test_active_recording_year_cutoff_freeze() {
    let dec_09 = Amsterdam.with_ymd_and_hms(2027, 12, 9, 23, 59, 59).unwrap();
    let dec_10 = Amsterdam.with_ymd_and_hms(2027, 12, 10, 0, 0, 0).unwrap();
    let dec_31 = Amsterdam
        .with_ymd_and_hms(2027, 12, 31, 23, 59, 59)
        .unwrap();
    let jan_01 = Amsterdam.with_ymd_and_hms(2028, 1, 1, 0, 0, 0).unwrap();

    // Records before cutoff
    assert_eq!(wrapped::active_recording_year(dec_09, "12-10"), Some(2027));
    // Frozen on/after cutoff through Dec 31
    assert_eq!(wrapped::active_recording_year(dec_10, "12-10"), None);
    assert_eq!(wrapped::active_recording_year(dec_31, "12-10"), None);
    // Resumes cleanly for 2028 on Jan 1
    assert_eq!(wrapped::active_recording_year(jan_01, "12-10"), Some(2028));
    // When cutoff is "off", always records
    assert_eq!(wrapped::active_recording_year(dec_31, "off"), Some(2027));
}

#[test]
fn test_wrapped_settings_validation() {
    assert!(settings::validate_setting("wrapped_enabled", "true").is_ok());
    assert!(settings::validate_setting("wrapped_enabled", "false").is_ok());
    assert!(settings::validate_setting("wrapped_enabled", "maybe").is_err());

    assert!(settings::validate_setting("wrapped_unlock_date", "12-01").is_ok());
    assert!(settings::validate_setting("wrapped_unlock_date", "off").is_ok());
    assert!(settings::validate_setting("wrapped_unlock_date", "13-45").is_err());
    assert!(settings::validate_setting("wrapped_unlock_date", "december").is_err());

    assert!(settings::validate_setting("wrapped_cooldown_seconds", "30").is_ok());
    assert!(settings::validate_setting("wrapped_cooldown_seconds", "-5").is_err());
}

#[tokio::test]
async fn test_wrapped_db_roundtrip_and_ranking() {
    let (pool, _tmp) = setup_test_pool().await;

    let d1 = Amsterdam.with_ymd_and_hms(2027, 4, 10, 21, 15, 0).unwrap();
    let d2 = Amsterdam.with_ymd_and_hms(2027, 4, 11, 21, 30, 0).unwrap();

    let w1 = wrapped::extract_trackable_words("deploy coffee server");
    wrapped::db::record_message_activity(&pool, "u1", "ch1", d1, 3, 20, 1, false, &w1)
        .await
        .unwrap();
    wrapped::db::record_message_activity(&pool, "u1", "ch1", d2, 4, 25, 0, true, &w1)
        .await
        .unwrap();

    // User u2 sends 3 messages so u1 ranks #2
    for _ in 0..3 {
        wrapped::db::record_message_activity(&pool, "u2", "ch1", d1, 2, 10, 0, false, &w1)
            .await
            .unwrap();
    }

    wrapped::db::record_ai_chat(&pool, "u1", 2027, 500)
        .await
        .unwrap();
    wrapped::db::record_memory_tokens_yearly(&pool, "u1", 2027, 120)
        .await
        .unwrap();
    wrapped::db::record_markov_call(&pool, "u1", "u2", 2027)
        .await
        .unwrap();
    wrapped::db::record_tldr_call(&pool, "u1", 2027, 300)
        .await
        .unwrap();
    wrapped::db::record_tag_use(&pool, "u1", 2027)
        .await
        .unwrap();
    wrapped::db::record_tag_create(&pool, "u1", 2027)
        .await
        .unwrap();
    wrapped::db::record_reminder_create(&pool, "u1", 2027, 2)
        .await
        .unwrap();
    wrapped::db::record_chime_received(&pool, "u1", 2027)
        .await
        .unwrap();

    // Add a fact in 2027 before cutoff (millis), one after cutoff (Dec 12), and one in 2026
    let ts_2027 = d1.timestamp_millis();
    let ts_2027_post_cutoff = Amsterdam
        .with_ymd_and_hms(2027, 12, 12, 12, 0, 0)
        .unwrap()
        .timestamp_millis();
    let ts_2026 = Amsterdam
        .with_ymd_and_hms(2026, 6, 1, 12, 0, 0)
        .unwrap()
        .timestamp_millis();
    db::add_fact(&pool, "u1", "Drinks too much coffee", ts_2027)
        .await
        .unwrap();
    db::add_fact(&pool, "u1", "Post-cutoff fact", ts_2027_post_cutoff)
        .await
        .unwrap();
    db::add_fact(&pool, "u1", "Old 2026 fact", ts_2026)
        .await
        .unwrap();

    let stats = wrapped::db::fetch_wrapped_stats(&pool, "u1", 2027, "12-10")
        .await
        .unwrap()
        .expect("u1 stats exist");

    assert_eq!(stats.messages_sent, 2);
    assert_eq!(stats.words_sent, 7);
    assert_eq!(stats.active_days, 2);
    assert_eq!(stats.longest_streak, 2);
    assert_eq!(stats.message_rank, 2);
    assert_eq!(stats.total_ranked_users, 2);
    assert_eq!(stats.ai_chats, 1);
    assert_eq!(stats.ai_chat_tokens, 800);
    assert_eq!(stats.ai_memory_tokens, 120);
    assert_eq!(stats.tags_used, 1);
    assert_eq!(stats.tags_created, 1);
    assert_eq!(stats.reminders_created, 2);
    assert_eq!(stats.chimes_received, 1);
    assert_eq!(stats.facts_learned, 1);
    assert_eq!(stats.monthly_messages[3], 2); // April
    assert_eq!(stats.hourly_messages[21], 2);
    assert_eq!(stats.favorite_channel_id.as_deref(), Some("ch1"));

    // Cache round-trip
    let blurb = wrapped::WrappedBlurb {
        vibe_title: "Coffee-powered deployer".to_string(),
        roast_text: "Two messages and already asking Mark for a tldr.".to_string(),
        markov_quote: Some("Deploy coffee server now.".to_string()),
    };
    wrapped::db::save_cached_blurb(&pool, "u1", 2027, &blurb, ts_2027)
        .await
        .unwrap();
    let cached = wrapped::db::get_cached_blurb(&pool, "u1", 2027)
        .await
        .expect("cached blurb");
    assert_eq!(cached.vibe_title, blurb.vibe_title);
    assert_eq!(cached.roast_text, blurb.roast_text);
    assert_eq!(cached.markov_quote, blurb.markov_quote);
}

fn make_solid_png(r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut pixmap = resvg::tiny_skia::Pixmap::new(64, 64).expect("pixmap");
    pixmap.fill(resvg::tiny_skia::Color::from_rgba8(r, g, b, 255));
    pixmap.encode_png().expect("encode solid png")
}

#[test]
fn test_palette_extraction_and_fallback_chain() {
    let blue_png = make_solid_png(30, 144, 255);
    let green_png = make_solid_png(80, 220, 70);
    let gold_png = make_solid_png(245, 197, 24);
    let gray_png = make_solid_png(128, 128, 128);

    assert_eq!(
        wrapped::palette::resolve_palette(Some(&blue_png), None, "u1", 2027).name,
        "Electric Sky"
    );
    assert_eq!(
        wrapped::palette::resolve_palette(Some(&green_png), None, "u1", 2027).name,
        "Acid Lime"
    );
    assert_eq!(
        wrapped::palette::resolve_palette(Some(&gold_png), None, "u1", 2027).name,
        "Solar Gold"
    );

    // Grayscale avatar falls back to Discord role color (coral/pink #FB7185)
    assert_eq!(
        wrapped::palette::resolve_palette(Some(&gray_png), Some(0xFB7185), "u1", 2027).name,
        "Signal Coral"
    );

    // No avatar & no role color falls back deterministically by (user_id, year)
    let p1 = wrapped::palette::resolve_palette(None, None, "user_alpha", 2027);
    let p2 = wrapped::palette::resolve_palette(None, None, "user_alpha", 2027);
    assert_eq!(p1, p2);
}

#[test]
fn test_render_wrapped_preview_png() {
    let input = wrapped::mock_preview_input(
        "123456789".to_string(),
        "Kai <Admin> 🚀".to_string(),
        "kai_dev".to_string(),
        None,
        Some(0xF5C518), // Solar Gold
        2027,
    );
    let png = wrapped::render::render_wrapped_png(&input).expect("render PNG");

    // Verify PNG magic signature & IHDR dimensions (900x1600)
    assert!(png.len() > 10_000, "PNG should be non-trivial size");
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    assert_eq!(width, wrapped::render::CARD_WIDTH);
    assert_eq!(height, wrapped::render::CARD_HEIGHT);

    if let Ok(out_dir) = std::env::var("WRAPPED_PREVIEW_DIR") {
        let dir = std::path::Path::new(&out_dir);
        std::fs::write(dir.join("dynamic_user1_gold.png"), &png).expect("write gold preview");

        // User 2: Blue avatar + Night owl chronotype
        let mut u2 = wrapped::mock_preview_input(
            "999000222".to_string(),
            "Mina".to_string(),
            "mina_night".to_string(),
            Some(make_solid_png(45, 165, 250)),
            None,
            2027,
        );
        u2.stats.messages_sent = 9_412;
        u2.stats.words_sent = 74_300;
        u2.stats.active_days = 219;
        u2.stats.longest_streak = 27;
        u2.stats.message_rank = 5;
        u2.stats.hourly_messages = [0; 24];
        u2.stats.hourly_messages[2] = 1_400;
        u2.stats.monthly_messages = [
            420, 510, 600, 1_380, 820, 740, 610, 590, 880, 910, 1_020, 932,
        ];
        u2.blurb.vibe_title = "3 AM chaos theorist".to_string();
        let png2 = wrapped::render::render_wrapped_png(&u2).expect("render u2");
        std::fs::write(dir.join("dynamic_user2_sky.png"), &png2).expect("write sky preview");

        // User 3: Coral role color + Early bird chronotype
        let mut u3 = wrapped::mock_preview_input(
            "555444333".to_string(),
            "Sven".to_string(),
            "sven_nl".to_string(),
            None,
            Some(0xFB7185),
            2027,
        );
        u3.stats.messages_sent = 21_305;
        u3.stats.words_sent = 165_200;
        u3.stats.active_days = 341;
        u3.stats.longest_streak = 88;
        u3.stats.message_rank = 1;
        u3.stats.hourly_messages = [0; 24];
        u3.stats.hourly_messages[8] = 2_100;
        u3.stats.monthly_messages = [
            1_800, 1_650, 1_900, 1_720, 2_410, 1_890, 1_450, 1_510, 1_780, 1_690, 1_750, 1_755,
        ];
        u3.blurb.vibe_title = "First-coffee server mayor".to_string();
        let png3 = wrapped::render::render_wrapped_png(&u3).expect("render u3");
        std::fs::write(dir.join("dynamic_user3_coral.png"), &png3).expect("write coral preview");
    }
}

#[test]
fn test_mock_preview_varies_chronotype_across_users() {
    use std::collections::HashSet;

    let mut chronotypes = HashSet::new();
    for i in 0..32 {
        let input = wrapped::mock_preview_input(
            format!("user_{}", i),
            format!("User {}", i),
            format!("user_{}", i),
            None,
            None,
            2027,
        );
        let (_, chrono) = input.stats.peak_hour_and_chronotype();
        chronotypes.insert(chrono);
    }

    assert_eq!(
        chronotypes.len(),
        4,
        "Expected mock_preview_input to exercise all 4 chronotype motifs, got: {:?}",
        chronotypes
    );
}
