-- Hold unreviewed observations for reconciliation and remember explicit rejections.
DO $migration$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid='{{schema}}.late_results'::regclass
          AND attname='rejected' AND NOT attisdropped
    ) THEN
        ALTER TABLE {{schema}}.late_results ADD COLUMN rejected boolean NOT NULL DEFAULT false;
    END IF;
END
$migration$;
