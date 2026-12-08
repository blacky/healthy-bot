-- Add source tracking ('auto' vs 'manual') and updated_at timestamp to user_fact.
-- Manual facts (added via /remember or !memory insert) are protected from
-- automatic LLM updates/deletions and FIFO pruning.
ALTER TABLE user_fact ADD COLUMN source TEXT NOT NULL DEFAULT 'auto';
ALTER TABLE user_fact ADD COLUMN updated_at INTEGER;
