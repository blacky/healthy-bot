-- Year-scoped activity & bot interaction aggregates for Mark / HealthyBot Wrapped (2027+).
-- All dates/hours/months are bucketed in Europe/Amsterdam time.

CREATE TABLE IF NOT EXISTS user_yearly_stats (
    user_id TEXT NOT NULL,
    year INTEGER NOT NULL,
    messages_sent INTEGER NOT NULL DEFAULT 0,
    words_sent INTEGER NOT NULL DEFAULT 0,
    chars_sent INTEGER NOT NULL DEFAULT 0,
    attachments_sent INTEGER NOT NULL DEFAULT 0,
    replies_sent INTEGER NOT NULL DEFAULT 0,
    active_days INTEGER NOT NULL DEFAULT 0,
    current_streak INTEGER NOT NULL DEFAULT 0,
    longest_streak INTEGER NOT NULL DEFAULT 0,
    last_active_date TEXT,
    ai_chats INTEGER NOT NULL DEFAULT 0,
    ai_chat_tokens INTEGER NOT NULL DEFAULT 0,
    ai_memory_tokens INTEGER NOT NULL DEFAULT 0,
    markov_calls_made INTEGER NOT NULL DEFAULT 0,
    markov_calls_received INTEGER NOT NULL DEFAULT 0,
    tldr_calls INTEGER NOT NULL DEFAULT 0,
    tags_used INTEGER NOT NULL DEFAULT 0,
    tags_created INTEGER NOT NULL DEFAULT 0,
    reminders_created INTEGER NOT NULL DEFAULT 0,
    chimes_received INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, year)
);

CREATE TABLE IF NOT EXISTS user_monthly_stats (
    user_id TEXT NOT NULL,
    year INTEGER NOT NULL,
    month INTEGER NOT NULL,
    messages_sent INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, year, month)
);

CREATE TABLE IF NOT EXISTS user_hourly_stats (
    user_id TEXT NOT NULL,
    year INTEGER NOT NULL,
    hour INTEGER NOT NULL,
    messages_sent INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, year, hour)
);

CREATE TABLE IF NOT EXISTS user_yearly_words (
    user_id TEXT NOT NULL,
    year INTEGER NOT NULL,
    word TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, year, word)
);

CREATE INDEX IF NOT EXISTS idx_user_yearly_words_top
    ON user_yearly_words(user_id, year, count DESC);

CREATE TABLE IF NOT EXISTS user_yearly_channel_stats (
    user_id TEXT NOT NULL,
    year INTEGER NOT NULL,
    channel_id TEXT NOT NULL,
    messages_sent INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, year, channel_id)
);

CREATE TABLE IF NOT EXISTS wrapped_cache (
    user_id TEXT NOT NULL,
    year INTEGER NOT NULL,
    vibe_title TEXT NOT NULL,
    roast_text TEXT NOT NULL,
    markov_quote TEXT,
    generated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, year)
);
