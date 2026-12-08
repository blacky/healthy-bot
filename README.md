# HealthyBot (Rust Rewrite)

A fast, low-memory Discord bot rewritten in Rust with Serenity, Poise, and SQLite (SQLx). Originally rewritten from the Kotlin/Spring/JDA [healthy-bot](https://github.com/buracc/healthy-bot), dropping steady-state RAM from ~1.8 GB (JVM) to **~15 MB**.

## Features

- **Context-Aware AI Chat (Mark):** Mention the bot or reply to its messages for sharp-witted OpenAI replies. Walks reply chains up to 10 hops, supports vision (image attachments and SSRF-safe public image URLs on vision-capable models), splits replies over 2000 chars, and enforces configurable cooldowns and token caps.
- **Channel TL;DR (`/tldr`):** Summarizes up to the last 100 messages in the current channel into concise bullet points.
- **Spontaneous Random Chimes:** Occasionally joins ongoing conversations in `main_text_channel` on its own, gated by chance, cooldown, daily cap, and an optional LLM relevance pre-check. Off by default (`random_chime_chance = 0`). See [docs/chime-future-work.md](docs/chime-future-work.md) for the feature backlog.
- **Per-User Memory (`/memory`, `/remember`):** Periodically extracts and consolidates durable facts about users from chat (and optionally from direct `@Mark` conversations) and injects them into Mark's system prompt. Users can inspect, forget specific items/ranges, or opt out completely; admins can pin manual facts (`/remember`, `!memory insert`) and run AI consolidation (`/memory consolidate`).
- **Custom Tags (`!t` / `/tag`):** Server-scoped tags with template evaluation (`{user}`, `{nick}`, `{args}`, `{arg:N}`, `{range:min|max}`, `{set:k|v}`, `{get:k}`, `{if:a|=|b|then:x|else:y}`), local media attachment & Discord CDN archiving, aliases, search, pagination, JSON export, and orphaned asset cleanup.
- **Reminders (`/remind`, `/reminders`):** Schedule one or multiple reminders in `Europe/Amsterdam` time (`DD-MM-YYYY HH:MM <message>`, separated by `;` or newlines), announce expired reminders in `main_text_channel`, and reconcile today's upcoming reminders into voice-channel names under `reminder_category`.
- **Markov Chains (`/markov`):** Fully SQLite-backed per-user and server-wide Markov chain text generation.
- **Mark Wrapped (`/wrapped`):** Year-end `900×1600` PNG poster generator using pure-Rust SVG rasterization (`resvg` + bundled OFL fonts), avatar/role-driven dynamic palettes, chronotype hero motifs, and cached AI verdicts. See [docs/wrapped.md](docs/wrapped.md).
- **Member Activity & AI Governance:** Track inactive members (`/inthards`, `/user sync`, `/user latest_message`), authorize reminder creators (`/user authorize`), monitor token usage (`/usage_leaderboard`), and restrict abusive users from AI features (`/restrict`).
- **Live Configuration (`/settings`, `/status`):** View and update settings on the fly with validation, autocomplete, secret redaction for prompts, and persistent Discord activity status.

## Tech Stack

- **[Serenity](https://github.com/serenity-rs/serenity) + [Poise](https://github.com/serenity-rs/poise):** Discord gateway, slash/prefix commands, and component interactions.
- **[SQLx](https://github.com/launchbadge/sqlx) (SQLite):** Async persistence in WAL mode with embedded migrations (`migrations/`).
- **[Tokio](https://github.com/tokio-rs/tokio):** Async runtime and background loops (reminders, VC sync, memory extraction).
- **[Reqwest](https://github.com/seanmonstar/reqwest) + OpenAI API:** Chat completions, structured JSON extraction, and vision support.
- **[resvg](https://github.com/linebender/resvg):** Pure-Rust SVG-to-PNG rendering for Mark Wrapped cards.

## Configuration (Environment Variables)

Set these in a `.env` file or your container environment:

| Variable | Description | Default |
| :--- | :--- | :--- |
| `DISCORD_TOKEN` | Discord bot token (**Required**) | — |
| `OPENAI_SECRET` | OpenAI API key (**Required**) | — |
| `DB_FILE` | Path to the SQLite database file | `healthybot.db` |
| `DISCORD_GUILD_ID` | Guild ID used by the reminder voice-channel updater and memory nickname lookup | — |
| `RUST_LOG` | Log filter override | `none,healthy_bot=info,poise=warn,serenity=error,sqlx=warn,tracing=error` |
| `TAG_ASSETS_DIR` | Directory for locally archived tag media files | `/healthybot/data/tag_assets` (if `/healthybot/data` exists) else `data/tag_assets` |
| `TAG_SEED_FILE` | Optional path to a one-shot SQL seed file for tags (deleted after applying) | Checks `/healthybot/data/{tags_seed,seed}.sql` and `data/{tags_seed,seed}.sql` |

## Commands

Most commands work as both slash commands (`/`) and prefix commands (default `!`, configurable via `command_prefix`):

| Command | Description | Access |
| :--- | :--- | :--- |
| `/remind [input]` / `!reminders` | List reminders (`today`, `tomorrow`, `week`, `month`, page), create (`DD-MM-YYYY HH:MM msg`), or remove (`remove <id...>`) | Listing/own-remove: Everyone · Create: Authorized / Admin / HoF |
| `/markov [user]` | Generate a Markov chain sentence for a user (or yourself) | Everyone (+ optional `allowed_bot_id`) |
| `/tldr [count]` | Summarize the last N messages (default 50, max 100) in the channel | Everyone (unless AI-restricted) |
| `/tag <subcommand>` / `!t <name\|subcommand>` | Invoke, `random`, `create`/`add`, `edit`, `rename`, `alias`, `delete`, `info`/`raw`/`owner`, `list`, `search`; admin: `export`, `remove_all`, `cleanup`, `seed` | Everyone (edit/delete: author or server admin; bulk: server admin) |
| `/memory [subcommand]` | `view`, `forget <1, 2\|2-4\|all>`, `optout`, `optin`; admin: `clear`, `consolidate`, `!memory insert` | Everyone (other users & admin ops: Admin) |
| `/remember <user> <fact>` | Silently pin a manual (protected) fact about a user | Server Admin |
| `/wrapped [user] [year] [preview] [regenerate]` | Generate a year-end Mark Wrapped PNG card | Everyone (other users / `preview` / `regenerate` / pre-unlock: Admin) |
| `/inthards [count]` | Show the top N most inactive users | Everyone |
| `/user <authorize\|sync\|latest_message\|inthards>` | Member management and activity inspection | Admin (except `inthards`) |
| `/settings [get\|set] [key] [value]` | Inspect or update bot configuration live | View: Everyone (prompts redacted) · Set: Server Admin |
| `/status <type> <message>` | Set and persist the bot's Discord activity (`playing`, `watching`, `listening`, `competing`, `custom`) | Server Admin |
| `/usage_leaderboard` | View top OpenAI token consumers (chat + memory) | Server Admin |
| `/restrict <user> <true\|false>` | Restrict or unrestrict a user from AI chat and `/tldr` | Server Admin |
| `/help [command]` | Show command help | Everyone |
| `!register` | Interactively register/unregister Discord slash commands | Server Owner / Bot Owner |

### Bot Exception (`allowed_bot_id`)

To allow one specific bot to contribute to Markov chains and invoke `!markov`:

```text
!settings set allowed_bot_id 123456789012345678
```

All other commands and AI interactions remain disabled for bots.

## Running & Development

### Local (Cargo)

```bash
cargo build
cargo test
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo run
```

### Docker

- **Local build & run** (`compose.dev.yaml`):
  ```bash
  docker compose -f compose.dev.yaml up -d --build
  ```
- **Production image** (`compose.yaml` — pulls published GHCR image):
  ```bash
  docker compose up -d
  ```

Persistent volumes:
- `/healthybot/db` — SQLite database (`DB_FILE=/healthybot/db/healthybot.db`).
- `/healthybot/data` — Tag media assets (`tag_assets/`) and optional legacy Markov/seed files.

For automated CI/CD (push to `main` → GHCR → Komodo redeploy) and rollback instructions, see [docs/deployment.md](docs/deployment.md).

## Documentation

- [docs/deployment.md](docs/deployment.md) — CI/CD pipeline, GitHub/Komodo setup, and rollback.
- [docs/wrapped.md](docs/wrapped.md) — Mark Wrapped architecture, preview commands, and metrics checklist for new features.
- [docs/chime-future-work.md](docs/chime-future-work.md) — Random chime baseline and future enhancement backlog.
- [CLAUDE.md](CLAUDE.md) — Developer & AI-agent architecture guide.
