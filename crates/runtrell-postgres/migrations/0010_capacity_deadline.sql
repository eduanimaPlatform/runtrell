-- Wake blocked operations when their own admission or recovery window expires.
DO $migration$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid='{{schema}}.service_runs'::regclass
          AND attname='capacity_deadline' AND NOT attisdropped
    ) THEN
        ALTER TABLE {{schema}}.service_runs ADD COLUMN capacity_deadline numeric;
    END IF;
END
$migration$;
