# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Overview

A Discord bot (Serenity + Poise framework) with SQLite persistence via SQLx. It provides reminders, per-user Markov chain generation, context-aware OpenAI chat replies (with vision), channel TL;DR summaries, spontaneous random chimes, per-user memory, custom tags with local media, and year-end Mark Wrapped PNG cards. This is a Rust rewrite of a former Kotlin/Spring/JDA bot, optimized for low memory (~15 MB steady state).

## Commands

```bash
cargo build                               # build
cargo test                                # run all tests
cargo test --test db_tests                # run one test file (integration tests live in tests/)
cargo test test_db_update_last_message    # run a single test by name
cargo fmt --all -- --check                # formatting check (CI enforces this)
cargo clippy --all-targets -- -D warnings # lint; CI treats all warnings as errors
cargo run                                 # run locally (needs env vars below)
```

CI (`.github/workflows/rust.yml`) runs, in order: `fmt --check`, `clippy -D warnings`, `build`, `test`. The Dockerfile also defines a `tester` stage (`cargo test --release`), while the CI `deploy` job builds the default `runtime` stage after `ci` passes.

### Environment variables

`DISCORD_TOKEN` and `OPENAI_SECRET` are required or the process panics at startup. `DB_FILE` defaults to `healthybot.db`. `DISCORD_GUILD_ID` is used by the reminder-VC background task and memory nickname lookup (without it the VC task errors each tick, while the bot otherwise runs). `RUST_LOG` overrides the default filter (`none,healthy_bot=info,poise=warn,...`). Optional: `TAG_ASSETS_DIR`, `TAG_SEED_FILE`.

## Architecture

Binary (`main.rs`) + library (`lib.rs`) split; integration tests depend on the `healthy_bot` library crate.

- **`src/main.rs`** — startup, DB pool config (WAL + busy timeout), migrations, Poise `Framework` builder (command list, error handler, dynamic prefix, graceful shutdown).
- **`src/lib.rs`** — shared `Data` struct (canonical `setting_*` / `resolve_model` / `current_wrapped_recording_year` accessors), `BOT_OWNER_ID`, `Error`/`UserError`, `now_amsterdam`, `check_cooldown`, `parse_activity`, `resolve_display_name`, and Discord UI/text helpers (`truncate_str`, `split_message`, `user_error`, `create_embed`, `safe_allowed_mentions`, `no_allowed_mentions`).
- **`src/events.rs`** — `event_handler` → `handle_message`, `handle_ai_reply`, and `try_random_chime` driving message tracking, Markov training, Wrapped stats, OpenAI reply flow, and random chimes.
- **`src/commands/`** — modular slash+prefix commands (`admin.rs`, `memory.rs`, `misc.rs`, `reminders.rs`, `settings.rs`, `wrapped.rs`, and `tags/{mod,assets,handlers,slash}.rs`) plus shared permission, cooldown-reply, and user-resolution helpers in `mod.rs`.
- **`src/settings.rs`** — single source of truth (`KNOWN_SETTINGS`) for all setting keys, canonical defaults, secret-redaction flags, `parse_bool`, validation, and autocomplete recommendations.
- **`src/db.rs`** — row structs (`User`, `Reminder`, `Setting`, `UserFact`, `ApiUsage`, `Tag`) and all typed SQLx query helpers for core tables. **Keep raw SQL out of `main.rs`, `tasks.rs`, and `commands/`.**
- **`src/markov.rs`** — `MarkovRepository`, fully DB-backed Markov chain storage/generation.
- **`src/openai.rs`** — `OpenAIClient`, request/response types, `model_supports_vision`, `parse_json_object`, and SSRF-safe / size-bounded `build_message_content`.
- **`src/wrapped/`** — year-end Mark Wrapped subsystem (`mod.rs`, `db.rs`, `palette.rs`, `roast.rs`, `render.rs`).
- **`src/memory.rs`**, **`src/chime.rs`**, **`src/recent.rs`**, **`src/tags.rs`**, **`src/pagination.rs`** — pure domain logic and interactive UI helpers (`paginate`, `paginate_async`, `confirm_dialog`).
- **`src/tasks.rs`** — background Tokio loops (reminder announcer, reminder-VC updater, memory extractor).

### Key cross-cutting patterns

**Settings are dual-stored.** Every setting lives in the `setting` table *and* an in-memory `settings_cache: Arc<RwLock<HashMap<String, String>>>` on `Data`, loaded once at startup. The hot path reads from the cache via `Data::setting_*` / `Data::resolve_model` (which automatically pull canonical defaults from `settings::KNOWN_SETTINGS`). **Any code that changes a setting must go through `Data::set_setting`** so both SQLite and the cache stay in sync. Background tasks in `tasks.rs` use `db::get_setting_*_or_default` and `db::resolve_model`.

**SQLx is used in runtime mode, not compile-time.** All queries use `sqlx::query`/`query_as` with string SQL, *not* the `query!` macros. Schema changes go in `migrations/` and are applied at startup and in tests via `sqlx::migrate!()`.

**Error visibility is deliberate.** `UserError` (in `lib.rs`) is the only error type whose message is shown to users verbatim. The Poise `on_error` handler replaces every other error with a generic message so DB/parse/internal error text never leaks into chat. Use `user_error("...")` for anything a user should read; return raw errors (`?`) for internal failures.

**All human-facing times use `Europe/Amsterdam`.** Use `healthy_bot::now_amsterdam()` rather than repeating `Utc::now().with_timezone(&Amsterdam)`. Reminder timestamps are stored as **milliseconds**; `db::to_utc` heuristically handles both seconds and millis for legacy data.

**Discord field-length limits.** User-controlled strings placed into embeds/channel names must pass through `truncate_str` first (Discord rejects the whole payload if any field exceeds its limit — 256 name / 1024 value / 100 channel name).

**Wrapped metrics requirement.** Every new user-facing feature, command, or interaction MUST record year-scoped per-user metrics gated on `data.current_wrapped_recording_year().await`. See [docs/wrapped.md](docs/wrapped.md) for the full checklist.

### OpenAI reply flow (`handle_ai_reply` in `src/events.rs`)

Triggered when the bot is mentioned or a message replies to the bot. Walks the reply chain upward up to 10 hops (fetching deeper ancestors via `message_reference`). Vision is gated via `openai::model_supports_vision`; images are only attached for the current message and immediate parent to save tokens. `ai_cooldown_seconds` throttles calls via `check_cooldown`. Empty `finish_reason == "length"` responses trigger 1 automatic brevity retry while accumulating tokens from both attempts. Responses over 2000 chars are split across chained replies.

### Markov storage (`src/markov.rs`)

Each message's word-pairs are tallied in memory then written in a **single transaction** under **both** the author's ID and the bot's own ID (skipping `author == bot`). `_start`/`_end` are sentinel tokens. Generation is a weighted random walk. Discord mentions are stripped via `MENTION_REGEX`. Bots are ignored except one optional `allowed_bot_id` setting, which lets a whitelisted bot contribute to and trigger Markov only.

### Permissions (`src/commands/mod.rs`)

Two overlapping checks: `is_server_admin` (guild owner or Administrator permission, computed from roles so it works for prefix commands too) and `is_user_admin` (server admin OR DB `role == "ADMIN"`). Reminder creation additionally accepts an `authorized` flag or a hardcoded "Hall of Fame" role (`HOF_ROLE_ID`). `BOT_OWNER_ID` gates the `register` command and is in the Poise `owners` set.

## Testing conventions

Integration tests are in `tests/` (one file per module area). DB tests spin up a fresh temp-file SQLite via `tests/common/mod.rs::setup_test_db` and run the real `migrations/` so they exercise the production schema.
