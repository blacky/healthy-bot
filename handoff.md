# Handoff: Mark / HealthyBot Wrapped (2027+)

## Overview

A year-end **Mark / HealthyBot Wrapped** system has been implemented for **2027 and future years**, generating a dynamic `900×1600` PNG poster per user via pure-Rust SVG rasterization (`resvg` + bundled OFL fonts in `assets/fonts/`).

### Key Files
- **Migration**: `migrations/20261208000000_wrapped_stats.sql` — 6 year-scoped SQLite tables (`user_yearly_stats`, `user_monthly_stats`, `user_hourly_stats`, `user_yearly_words`, `user_yearly_channel_stats`, `wrapped_cache`).
- **Domain & Stats**: `src/wrapped/mod.rs` (`WrappedStats`, `WrappedCardInput`, stopword filtering, streak math, chronotype detection, date gating, `mock_preview_input`).
- **Database**: `src/wrapped/db.rs` (batched message recording, per-feature yearly counters, server rankings, `wrapped_cache` CRUD).
- **Dynamic Palettes**: `src/wrapped/palette.rs` (extracts dominant vibrant hue from Discord avatar PNG via `tiny-skia`, falls back to highest Discord role color → deterministic `(user_id, year)` hash across 6 curated high-contrast palettes).
- **AI Roast**: `src/wrapped/roast.rs` (cached Mark-voiced vibe title & verdict with deterministic fallback).
- **Poster Renderer**: `src/wrapped/render.rs` (modular `900×1600` poster layout with dynamic palette + chronotype-driven geometric hero motif).
- **Command & Settings**: `src/commands/wrapped.rs` (`/wrapped [user] [year] [preview] [regenerate]`) and `src/settings.rs` (`wrapped_enabled`, `wrapped_unlock_date`, `wrapped_cooldown_seconds`).
- **Tests**: `tests/wrapped_tests.rs`.

---

## Requirement for All Future Features

> **Every new user-facing feature, command, or interaction added to HealthyBot MUST record year-scoped per-user metrics so it can be utilized in future Wrapped editions.**

Do **not** rely solely on:
- **All-time cumulative counters** (e.g., `api_usage`, `tags.uses`, `markov_model`) — these cannot be sliced cleanly by calendar year.
- **Ephemeral rows that get deleted after firing** (e.g., `reminder` rows are deleted once announced).

### Checklist When Adding a New Feature

1. **Schema (`migrations/`)**:
   - For simple per-user counts, add a column to `user_yearly_stats` via a new migration:
     ```sql
     ALTER TABLE user_yearly_stats ADD COLUMN <feature>_count INTEGER NOT NULL DEFAULT 0;
     ```
   - For top-N items or distributions (e.g., top channels, top reactions, top games), add a compact `(user_id, year, <key>)` aggregate table rather than logging raw events.
2. **Timezone & Cutoff Freeze Convention**:
   - Always bucket `year` (and any `month`/`hour`/`date`) in **`Europe/Amsterdam`** and gate recording on `data.wrapped_recording_year(now_ams).await` so activity on or after `wrapped_unlock_date` (e.g. `12-10`) does not mutate the frozen year:
     ```rust
     let now_ams = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Amsterdam);
     if let Some(year) = data.wrapped_recording_year(now_ams).await {
         let _ = wrapped::db::record_...(&data.db_pool, &user_id, year).await;
     }
     ```
3. **Persistence Helper (`src/wrapped/db.rs`)**:
   - Add an `INSERT INTO user_yearly_stats ... ON CONFLICT(user_id, year) DO UPDATE SET ...` helper.
   - Keep hooks best-effort (`let _ = wrapped::db::record_...(...).await;`) on hot paths so a stats write never breaks the user-facing command.
4. **Surface in `WrappedStats`**:
   - Add the field to `WrappedStats` (`src/wrapped/mod.rs`), populate it in `fetch_wrapped_stats` (`src/wrapped/db.rs`), and include it in `mock_preview_input` so `/wrapped preview:true` stays accurate.
   - Consider passing notable new metrics into `src/wrapped/roast.rs` (for Mark's AI verdict) and/or `src/wrapped/render.rs` (if worthy of a card highlight).
5. **Respect Attribution Clarity**:
   - Keep AI-token-consuming metrics (`ai_chats`, `tldr_calls`, `facts_learned`, `ai_chat_tokens`, `ai_memory_tokens`) separate from non-AI bot features (`tags_used`, `tags_created`, `reminders_created`, `chimes_received`), and distinguish **created** vs. **used/invoked** counts explicitly.

---

## Testing & Previewing Wrapped

- **Run unit & integration tests**:
  ```powershell
  cargo test --test wrapped_tests
  ```
- **Render local 3-user preview PNGs** (Gold, Electric Sky, Signal Coral):
  ```powershell
  $env:WRAPPED_PREVIEW_DIR = "."
  cargo test --test wrapped_tests test_render_wrapped_preview_png
  ```
- **Preview live in Discord (admins only)**:
  Run `/wrapped preview:true` (optionally with `user:@someone`) to render a mock 2027 poster using real Discord display names, `@username`s, avatars, and role colors, bypassing `wrapped_enabled` and `wrapped_unlock_date`.
