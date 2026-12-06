-- Separate response selection from settlement of the superseded attempt.
DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = '{{schema}}.attempts'::regclass
                   AND attname = 'superseded_by_outcome_retry' AND NOT attisdropped) THEN
        ALTER TABLE {{schema}}.attempts
            ADD COLUMN superseded_by_outcome_retry boolean NOT NULL DEFAULT false;
    END IF;
END $$;
