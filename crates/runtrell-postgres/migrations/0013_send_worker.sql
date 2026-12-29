-- SPDX-License-Identifier: Apache-2.0
-- Initialization runs again beside active workers. ALTER TABLE takes an
-- exclusive lock even when the column exists, so look first.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT FROM pg_attribute
        WHERE attrelid = '{{schema}}.attempts'::regclass
          AND attname = 'send_worker' AND NOT attisdropped
    ) THEN
        ALTER TABLE {{schema}}.attempts ADD COLUMN send_worker text;
    END IF;
END
$$;
