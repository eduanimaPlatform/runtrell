-- Keep terminal and settlement metadata outside the body quota.
DO $migration$
BEGIN
    -- Initializers are serialized. Skip ALTER locks when opening a schema
    -- that can already be handling reservations in a different process.
    IF NOT EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid='{{schema}}.runs'::regclass
          AND attname='transcript_purge' AND NOT attisdropped
    ) THEN
        ALTER TABLE {{schema}}.runs ADD COLUMN IF NOT EXISTS transcript_purge jsonb;
        ALTER TABLE {{schema}}.attempts ADD COLUMN IF NOT EXISTS control_result jsonb;
        ALTER TABLE {{schema}}.attempts ADD COLUMN IF NOT EXISTS usage_receipt jsonb;

        UPDATE {{schema}}.runs
        SET transcript_purge = checkpoint->'payload'->'transcript_purge', checkpoint = NULL
        WHERE transcript_purge IS NULL AND (checkpoint->'payload') ? 'transcript_purge'
          AND ((state->>'Terminal' = 'Succeeded' AND spec->>'transcript' IN ('purge_on_success', 'purge_on_terminal'))
            OR (state ? 'Terminal' AND state->>'Terminal' IS DISTINCT FROM 'StorageByteLimit'
              AND state->>'Terminal' IS DISTINCT FROM 'Succeeded' AND spec->>'transcript' = 'purge_on_terminal'));
    END IF;
END
$migration$;

CREATE OR REPLACE VIEW {{schema}}.budget_entries AS
SELECT a.id AS attempt_id, p.account_id, a.request->'reserve' AS reservation,
    COALESCE(a.control_result->'Applied'->'usage',a.control_result->'Failed'->'usage',
             a.result->'Applied'->'usage',a.result->'Failed'->'usage') AS usage,
    a.unknown_usage AS unknown, a.settled
FROM {{schema}}.attempts a
JOIN {{schema}}.attempt_accounts p ON p.attempt_id=a.id;
