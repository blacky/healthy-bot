use healthy_bot::memory::{
    build_extraction_messages, filter_unscanned_message_ids, format_memory_context,
    parse_extracted_facts, parse_fact_indices,
};

#[test]
fn parses_a_plain_json_array() {
    let facts = parse_extracted_facts(
        r#"[{"user_id":"1","fact":"likes hiking"},{"user_id":"2","fact":"hates Mondays"}]"#,
    );
    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0].user_id, "1");
    assert_eq!(facts[0].fact, "likes hiking");
    assert_eq!(facts[1].fact, "hates Mondays");
}

#[test]
fn salvages_json_wrapped_in_fences_and_prose() {
    let content = "Sure! Here are the facts:\n```json\n[{\"user_id\":\"7\",\"fact\":\"has a dog\"}]\n```\nHope that helps.";
    let facts = parse_extracted_facts(content);
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].user_id, "7");
    assert_eq!(facts[0].fact, "has a dog");
}

#[test]
fn drops_empty_ids_or_facts_and_trims() {
    let facts = parse_extracted_facts(
        r#"[{"user_id":" 5 ","fact":"  runs marathons "},{"user_id":"","fact":"x"},{"user_id":"9","fact":"  "}]"#,
    );
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].user_id, "5");
    assert_eq!(facts[0].fact, "runs marathons");
}

#[test]
fn returns_empty_on_garbage_or_empty_array() {
    assert!(parse_extracted_facts("not json at all").is_empty());
    assert!(parse_extracted_facts("[]").is_empty());
    assert!(parse_extracted_facts("").is_empty());
}

#[test]
fn format_context_none_when_no_facts() {
    assert!(format_memory_context(&[]).is_none());
    assert!(format_memory_context(&[("Alice".to_string(), vec![])]).is_none());
}

#[test]
fn format_context_lists_people_and_facts() {
    let people = vec![
        (
            "Alice".to_string(),
            vec!["likes hiking".to_string(), "has a dog".to_string()],
        ),
        ("Bob".to_string(), vec!["hates Mondays".to_string()]),
    ];
    let out = format_memory_context(&people).unwrap();
    assert!(out.contains("- Alice: likes hiking; has a dog"));
    assert!(out.contains("- Bob: hates Mondays"));
}

#[test]
fn extraction_prompt_embeds_participant_ids_and_transcript() {
    let participants = vec![
        ("111".to_string(), "Alice".to_string()),
        ("222".to_string(), "Bob".to_string()),
    ];
    let msgs = build_extraction_messages(&participants, "Alice: hi\nBob: yo");
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, "system");
    let system = msgs[0].content.to_string();
    assert!(system.contains("111 (Alice)"));
    assert!(system.contains("222 (Bob)"));
    assert_eq!(msgs[1].role, "user");
    assert_eq!(msgs[1].content.to_string(), "Alice: hi\nBob: yo");
}

#[test]
fn filter_unscanned_empty_input() {
    let (new_ids, cursor) = filter_unscanned_message_ids(&[], Some(100));
    assert!(new_ids.is_empty());
    assert_eq!(cursor, Some(100));

    let (new_ids, cursor) = filter_unscanned_message_ids(&[], None);
    assert!(new_ids.is_empty());
    assert_eq!(cursor, None);
}

#[test]
fn filter_unscanned_baseline_initial_run() {
    let ids = vec![300, 200, 100];
    let (new_ids, cursor) = filter_unscanned_message_ids(&ids, None);
    assert_eq!(new_ids, vec![300, 200, 100]);
    assert_eq!(cursor, Some(300));
}

#[test]
fn filter_unscanned_chat_has_not_moved() {
    let ids = vec![300, 200, 100];
    // Newest message (300) equals last scanned id (300)
    let (new_ids, cursor) = filter_unscanned_message_ids(&ids, Some(300));
    assert!(new_ids.is_empty());
    assert_eq!(cursor, Some(300));

    // Newest message is older than cursor (e.g. recent messages deleted)
    let (new_ids, cursor) = filter_unscanned_message_ids(&ids, Some(400));
    assert!(new_ids.is_empty());
    assert_eq!(cursor, Some(400));
}

#[test]
fn filter_unscanned_chat_has_new_messages() {
    let ids = vec![500, 400, 300, 200, 100];
    let (new_ids, cursor) = filter_unscanned_message_ids(&ids, Some(300));
    assert_eq!(new_ids, vec![500, 400]);
    assert_eq!(cursor, Some(500));
}

#[test]
fn parse_fact_indices_single_and_multiple() {
    assert_eq!(parse_fact_indices("1", 5).unwrap(), vec![1]);
    assert_eq!(parse_fact_indices("1, 2, 3", 5).unwrap(), vec![1, 2, 3]);
    assert_eq!(parse_fact_indices("1 2 3", 5).unwrap(), vec![1, 2, 3]);
    assert_eq!(parse_fact_indices("1,2,3", 5).unwrap(), vec![1, 2, 3]);
    assert_eq!(parse_fact_indices("2-4", 5).unwrap(), vec![2, 3, 4]);
    // Deduplication and ordering
    assert_eq!(parse_fact_indices("3, 1, 3", 5).unwrap(), vec![1, 3]);
}

#[test]
fn parse_fact_indices_errors() {
    assert!(parse_fact_indices("", 5).is_err());
    assert!(parse_fact_indices("0", 5).is_err());
    assert!(parse_fact_indices("6", 5).is_err());
    assert!(parse_fact_indices("abc", 5).is_err());
    assert!(parse_fact_indices("4-2", 5).is_err());
}

#[test]
fn parse_fact_indices_rejects_huge_range_without_allocating() {
    let err = healthy_bot::memory::parse_fact_indices("1-10000000000", 5).unwrap_err();
    assert!(err.contains("out of range"));
}

#[test]
fn normalize_and_near_duplicate_detection() {
    use healthy_bot::memory::{is_near_duplicate, normalize_fact};

    assert_eq!(
        normalize_fact("  Lives in   Utrecht!! "),
        "lives in utrecht"
    );

    let existing = vec![
        "Lives in Utrecht".to_string(),
        "Plays Elden Ring".to_string(),
        "Has a dog".to_string(),
    ];

    // Exact normalized matches (case, whitespace, trailing punctuation)
    assert!(is_near_duplicate("lives in utrecht.", &existing));
    assert!(is_near_duplicate("  PLAYS  Elden Ring! ", &existing));

    // High-overlap near-duplicate (3/4 = 0.75)
    assert!(is_near_duplicate("Plays Elden Ring daily", &existing));

    // Distinct facts must NOT be falsely flagged
    assert!(!is_near_duplicate("Has a cat", &existing));
    assert!(!is_near_duplicate("Lives in Rotterdam", &existing));
    assert!(!is_near_duplicate("Hates Elden Ring", &existing));
}

#[test]
fn resolve_mentions_maps_known_and_unknown_users() {
    use healthy_bot::memory::resolve_mentions;
    use std::collections::HashMap;

    let mut map = HashMap::new();
    map.insert("111".to_string(), "@Kai [U1]".to_string());
    map.insert("222".to_string(), "@Charlie (not in roster)".to_string());

    let resolved = resolve_mentions("hey <@111> and <@!222> and <@999>!", &map);
    assert_eq!(
        resolved,
        "hey @Kai [U1] and @Charlie (not in roster) and @someone (not in roster)!"
    );
}

#[test]
fn build_tagged_transcript_preserves_replies_and_collapses_omissions() {
    use healthy_bot::memory::{build_tagged_transcript, TranscriptLine};

    let lines = vec![
        TranscriptLine::Omitted, // leading omission should be stripped
        TranscriptLine::Message {
            speaker_tag: "U1".to_string(),
            display_name: "Kai".to_string(),
            username: "k4i_dev".to_string(),
            reply_to: None,
            content: "Moved to Utrecht".to_string(),
        },
        TranscriptLine::Omitted,
        TranscriptLine::Omitted, // consecutive omissions should collapse to one
        TranscriptLine::Message {
            speaker_tag: "U2".to_string(),
            display_name: "bob".to_string(),
            username: "bob".to_string(),
            reply_to: Some("[U1] Kai".to_string()),
            content: "nice!".to_string(),
        },
        TranscriptLine::Omitted, // trailing omission should be stripped
    ];

    let out = build_tagged_transcript(&lines).unwrap();
    assert_eq!(
        out,
        "[U1] Kai (@k4i_dev): Moved to Utrecht\n\
         [context omitted]\n\
         [U2] bob [replying to [U1] Kai]: nice!"
    );

    assert!(build_tagged_transcript(&[TranscriptLine::Omitted]).is_none());
}

#[test]
fn extraction_v2_embeds_tags_existing_facts_and_locks() {
    use healthy_bot::memory::{build_extraction_messages_v2, ExistingFact, ParticipantInfo};

    let participants = vec![ParticipantInfo {
        tag: "U1".to_string(),
        discord_id: "123456789012345678".to_string(),
        username: "k4i_dev".to_string(),
        display_name: "Kai".to_string(),
        existing_facts: vec![
            ExistingFact {
                id: 10,
                fact: "Lives in Rotterdam".to_string(),
                is_manual: false,
            },
            ExistingFact {
                id: 11,
                fact: "Birthday is June 1".to_string(),
                is_manual: true,
            },
        ],
    }];

    let msgs = build_extraction_messages_v2(&participants, "[U1] Kai (@k4i_dev): moved to Utrecht");
    let sys = msgs[0].content.to_string();
    assert!(sys.contains("[U1] Kai (@k4i_dev)"));
    assert!(sys.contains("[id:10] Lives in Rotterdam"));
    assert!(sys.contains("[id:11] [locked] Birthday is June 1"));
    assert!(!sys.contains("123456789012345678"));
}

#[test]
fn parse_memory_ops_handles_add_update_delete_and_errors() {
    use healthy_bot::memory::{parse_memory_ops, MemoryOp};

    let json = r#"{
        "operations": [
            {"op": "add", "user": "U1", "fact": "Has a cat"},
            {"op": "update", "user": "U1", "fact_id": 10, "fact": "Lives in Utrecht"},
            {"op": "delete", "user": "U2", "fact_id": 4}
        ]
    }"#;
    let ops = parse_memory_ops(json).unwrap();
    assert_eq!(
        ops,
        vec![
            MemoryOp::Add {
                user_tag: "U1".to_string(),
                fact: "Has a cat".to_string(),
            },
            MemoryOp::Update {
                user_tag: "U1".to_string(),
                fact_id: 10,
                fact: "Lives in Utrecht".to_string(),
            },
            MemoryOp::Delete {
                user_tag: "U2".to_string(),
                fact_id: 4,
            },
        ]
    );

    // Truncated JSON returns Err so caller preserves cursor
    assert!(parse_memory_ops(r#"{"operations": [{"op": "add""#).is_err());
    assert!(parse_memory_ops("").is_err());
}

#[test]
fn parse_consolidation_ops_works() {
    use healthy_bot::memory::{parse_consolidation_ops, ConsolidationOp};

    let json = r#"{"operations":[{"op":"update","fact_id":1,"fact":"Plays Valorant"},{"op":"delete","fact_id":2}]}"#;
    let ops = parse_consolidation_ops(json).unwrap();
    assert_eq!(
        ops,
        vec![
            ConsolidationOp::Update {
                fact_id: 1,
                fact: "Plays Valorant".to_string(),
            },
            ConsolidationOp::Delete { fact_id: 2 },
        ]
    );
}

#[test]
fn format_memory_entries_wraps_in_xml_and_shows_display_name() {
    use healthy_bot::memory::{format_memory_entries, MemoryEntry};

    let entries = vec![MemoryEntry {
        sanitized_name: "k4i_dev".to_string(),
        display_name: Some("Kai".to_string()),
        facts: vec!["Lives in Utrecht".to_string()],
    }];
    let out = format_memory_entries(&entries).unwrap();
    assert!(out.starts_with("<user_memories>"));
    assert!(out.ends_with("</user_memories>"));
    assert!(out.contains("- k4i_dev (aka Kai): Lives in Utrecht"));
}
