use healthy_bot::embeds::{
    extract_spotify_links, extract_tweet_ids, format_embeds, format_fetched_tweet,
    has_spotify_embed, merge_lead_in_messages, parse_fxtwitter_response, parse_spotify_oembed,
    parse_vxtwitter_response, resolve_outgoing_mentions, EmbedSummary, MentionCandidate,
};
use std::collections::HashSet;

// --- Twitter / X URL extraction ---

#[test]
fn extract_tweet_ids_supports_all_common_domains_and_deduplicates() {
    let text = "\
        https://x.com/alice/status/1111111111111111111?s=20 \
        https://twitter.com/bob/status/2222222222222222222 \
        https://fxtwitter.com/alice/status/1111111111111111111 \
        https://vxtwitter.com/i/web/status/3333333333333333333 \
        https://fixupx.com/carol/status/4444444444444444444 \
        https://mobile.x.com/dave/status/5555555555555555555 \
        https://xcancel.com/eve/status/6666666666666666666 \
        https://x.com/notastatus/profile";

    let ids = extract_tweet_ids(
        text,
        &["https://fixvx.com/frank/status/7777777777777777777"],
    );
    assert_eq!(
        ids,
        vec![
            "1111111111111111111",
            "2222222222222222222",
            "3333333333333333333",
            "4444444444444444444",
            "5555555555555555555",
            "6666666666666666666",
            "7777777777777777777",
        ]
    );
}

// --- FxTwitter & VxTwitter parsing ---

#[test]
fn parse_fxtwitter_long_tweet_with_quote_and_photos() {
    let raw = r#"{
        "code": 200,
        "tweet": {
            "text": "This is a much longer tweet than Discord's embed would normally show without truncating it mid-sentence.",
            "author": { "name": "Alice Dev", "screen_name": "alicedev" },
            "quote": {
                "text": "Original hot take here",
                "author": { "name": "Bob", "screen_name": "bob_codes" }
            },
            "media": {
                "photos": [
                    { "url": "https://pbs.twimg.com/media/one.jpg" },
                    { "url": "https://pbs.twimg.com/media/two.png" },
                    { "url": "https://pbs.twimg.com/media/three.jpg" }
                ]
            }
        }
    }"#;

    let tweet = parse_fxtwitter_response(raw).expect("should parse fxtwitter payload");
    assert_eq!(tweet.author_name, "Alice Dev");
    assert_eq!(tweet.author_handle, "alicedev");
    assert!(tweet.text.contains("truncating it mid-sentence"));
    assert_eq!(tweet.photo_urls.len(), 2); // capped at 2
    let quote = tweet.quote.as_ref().expect("should include quote");
    assert_eq!(quote.author_handle, "bob_codes");
    assert_eq!(quote.text, "Original hot take here");

    let formatted = format_fetched_tweet(&tweet);
    assert!(formatted.contains("Tweet by Alice Dev (@alicedev):"));
    assert!(formatted.contains("Quoting Bob (@bob_codes): Original hot take here"));
}

#[test]
fn parse_fxtwitter_article_tweet() {
    let raw = r#"{
        "code": 200,
        "tweet": {
            "text": "",
            "author": { "name": "Writer", "screen_name": "writer" },
            "article": {
                "title": "Why Rust Wins",
                "preview_text": "Short preview",
                "content": {
                    "blocks": [
                        { "text": "Paragraph one." },
                        { "text": "Paragraph two." }
                    ]
                }
            }
        }
    }"#;

    let tweet = parse_fxtwitter_response(raw).expect("should parse article tweet");
    assert_eq!(tweet.article_title.as_deref(), Some("Why Rust Wins"));
    assert_eq!(
        tweet.article_text.as_deref(),
        Some("Paragraph one.\nParagraph two.")
    );
    let formatted = format_fetched_tweet(&tweet);
    assert!(formatted.contains("Article: Why Rust Wins"));
    assert!(formatted.contains("Paragraph one.\nParagraph two."));
}

#[test]
fn parse_vxtwitter_fallback_response() {
    let raw = r#"{
        "text": "Fallback tweet body",
        "user_name": "Charlie",
        "user_screen_name": "charlie_x",
        "media_extended": [
            { "type": "video", "url": "https://video.twimg.com/clip.mp4", "thumbnail_url": "https://pbs.twimg.com/thumb.jpg" },
            { "type": "image", "url": "https://pbs.twimg.com/media/pic.jpg", "altText": "A funny cat" }
        ],
        "qrt": {
            "text": "Quoted via vx",
            "user_name": "Dana",
            "user_screen_name": "dana"
        }
    }"#;

    let tweet = parse_vxtwitter_response(raw).expect("should parse vxtwitter payload");
    assert_eq!(tweet.author_name, "Charlie");
    assert_eq!(tweet.author_handle, "charlie_x");
    assert_eq!(tweet.text, "Fallback tweet body");
    assert_eq!(
        tweet.photo_urls,
        vec![
            "https://pbs.twimg.com/media/pic.jpg",
            "https://pbs.twimg.com/thumb.jpg",
        ]
    );
    assert_eq!(tweet.image_alts, vec!["A funny cat"]);
    assert_eq!(tweet.quote.unwrap().text, "Quoted via vx");
}

#[test]
fn parse_fxtwitter_quoted_photo_alt_text_and_video_thumbnail() {
    let raw = r#"{
        "code": 200,
        "tweet": {
            "text": "Look at this screenshot",
            "author": { "name": "Alice", "screen_name": "alice" },
            "quote": {
                "text": "Original chart",
                "author": { "name": "Bob", "screen_name": "bob" },
                "media": {
                    "photos": [
                        { "url": "https://pbs.twimg.com/media/quoted.png", "altText": "Bar chart showing growth" }
                    ]
                }
            }
        }
    }"#;

    let tweet = parse_fxtwitter_response(raw).expect("should parse quoted-photo tweet");
    assert_eq!(
        tweet.photo_urls,
        vec!["https://pbs.twimg.com/media/quoted.png"]
    );
    assert_eq!(tweet.image_alts, vec!["Bar chart showing growth"]);
    let formatted = format_fetched_tweet(&tweet);
    assert!(formatted.contains("Image description: Bar chart showing growth"));

    let raw_video = r#"{
        "code": 200,
        "tweet": {
            "text": "Watch this clip",
            "author": { "name": "Vid", "screen_name": "vid" },
            "media": {
                "videos": [
                    { "thumbnail_url": "https://pbs.twimg.com/ext_tw_video_thumb/123.jpg" }
                ]
            }
        }
    }"#;

    let vid_tweet = parse_fxtwitter_response(raw_video).expect("should parse video tweet");
    assert_eq!(
        vid_tweet.photo_urls,
        vec!["https://pbs.twimg.com/ext_tw_video_thumb/123.jpg"]
    );
}

// --- Discord embed formatting & deduplication ---

#[test]
fn format_embeds_renders_spotify_and_rich_embeds_and_skips_fetched_tweets() {
    let spotify = EmbedSummary {
        provider: Some("Spotify".to_string()),
        title: Some("Bohemian Rhapsody".to_string()),
        description: Some("Song · Queen · 1975".to_string()),
        url: Some("https://open.spotify.com/track/4u7EnebtmKWzUH433cf5Qv".to_string()),
        ..Default::default()
    };
    let dup_tweet = EmbedSummary {
        provider: Some("X".to_string()),
        author: Some("Alice (@alice)".to_string()),
        description: Some("Truncated tweet...".to_string()),
        url: Some("https://x.com/alice/status/9999999999".to_string()),
        ..Default::default()
    };
    let rich = EmbedSummary {
        title: Some("Patch Notes".to_string()),
        description: Some("Balance changes".to_string()),
        fields: vec![("Nerfs".to_string(), "Everything".to_string())],
        footer: Some("v2.0".to_string()),
        ..Default::default()
    };

    assert!(has_spotify_embed(std::slice::from_ref(&spotify)));
    assert!(!has_spotify_embed(std::slice::from_ref(&rich)));

    let mut skip = HashSet::new();
    skip.insert("9999999999".to_string());

    let out = format_embeds(&[spotify, dup_tweet, rich], &skip).unwrap();
    assert!(out.contains("[Embed (Spotify): Bohemian Rhapsody — Song · Queen · 1975]"));
    assert!(!out.contains("Truncated tweet"));
    assert!(out.contains("Patch Notes"));
    assert!(out.contains("Nerfs: Everything"));
    assert!(out.contains("(v2.0)"));
}

#[test]
fn format_embeds_skips_empty_image_only_embeds() {
    let img_only = EmbedSummary {
        image_url: Some("https://example.com/pic.png".to_string()),
        ..Default::default()
    };
    assert!(format_embeds(&[img_only], &HashSet::new()).is_none());
}

// --- Spotify URL extraction & oEmbed ---

#[test]
fn extract_spotify_links_handles_intl_and_types() {
    let text = "listen to https://open.spotify.com/intl-nl/track/4u7EnebtmKWzUH433cf5Qv?si=abc and https://open.spotify.com/album/1DFixLWuPkv3KT3TnV35m3";
    let links = extract_spotify_links(text);
    assert_eq!(
        links,
        vec![
            ("track".to_string(), "4u7EnebtmKWzUH433cf5Qv".to_string()),
            ("album".to_string(), "1DFixLWuPkv3KT3TnV35m3".to_string()),
        ]
    );
}

#[test]
fn parse_spotify_oembed_formats_title() {
    let raw = r#"{"title":"Bohemian Rhapsody","provider_name":"Spotify"}"#;
    assert_eq!(
        parse_spotify_oembed(raw, "track").as_deref(),
        Some("[Embed (Spotify track): Bohemian Rhapsody]")
    );
    assert!(parse_spotify_oembed(r#"{"title":""}"#, "track").is_none());
}

// --- Lead-in context merging ---

#[test]
fn merge_lead_in_messages_orders_chronologically_and_deduplicates() {
    // Discord returns newest-first: [msg 104, msg 103, msg 102, msg 101]
    let fetched = vec![(104u64, "d"), (103, "c"), (102, "b"), (101, "a")];
    let excluded: HashSet<u64> = [103, 105].into_iter().collect();

    let merged = merge_lead_in_messages(fetched, &excluded, |m| m.0);
    assert_eq!(merged, vec![(101, "a"), (102, "b"), (104, "d")]);
}

// --- Outgoing Discord @mention resolution ---

fn cand(user_id: u64, names: &[&str], is_participant: bool) -> MentionCandidate {
    MentionCandidate {
        user_id,
        names: names.iter().map(|s| s.to_string()).collect(),
        is_participant,
    }
}

#[test]
fn resolve_mentions_handles_case_punctuation_possessive_and_multiword_nicks() {
    let members = vec![
        cand(100, &["Kai", "kai_dev"], true),
        cand(200, &["Big Dave", "dave"], false),
        cand(300, &["Big"], false),
    ];

    let input = "Hey @kai, tell @Big Dave's friend (@BIG) that @KAI_DEV is right!";
    let out = resolve_outgoing_mentions(input, &members);
    assert_eq!(
        out,
        "Hey <@100>, tell <@200>'s friend (<@300>) that <@100> is right!"
    );
}

#[test]
fn resolve_mentions_preserves_code_emails_urls_everyone_here_and_existing_pings() {
    let members = vec![
        cand(100, &["alice", "everyone", "here"], true),
        cand(200, &["bob"], true),
    ];

    let input = "Contact alice@bob.com or https://x.com/@alice, `@alice`, ```\n@bob\n```, @everyone @here, <@100>, and hi @alice!";
    let out = resolve_outgoing_mentions(input, &members);
    assert_eq!(
        out,
        "Contact alice@bob.com or https://x.com/@alice, `@alice`, ```\n@bob\n```, @everyone @here, <@100>, and hi <@100>!"
    );
}

#[test]
fn resolve_mentions_breaks_ties_using_participants_and_leaves_unresolved_ties_alone() {
    let members_one_participant = vec![cand(100, &["Alex"], true), cand(200, &["Alex"], false)];
    assert_eq!(
        resolve_outgoing_mentions("Yo @Alex", &members_one_participant),
        "Yo <@100>"
    );

    let members_both_participants = vec![cand(100, &["Alex"], true), cand(200, &["Alex"], true)];
    assert_eq!(
        resolve_outgoing_mentions("Yo @Alex", &members_both_participants),
        "Yo @Alex"
    );
}

#[test]
fn resolve_mentions_does_not_partially_match_longer_unknown_handle() {
    let members = vec![cand(100, &["al"], true)];
    assert_eq!(
        resolve_outgoing_mentions("Check @alice and @al!", &members),
        "Check @alice and <@100>!"
    );
}
