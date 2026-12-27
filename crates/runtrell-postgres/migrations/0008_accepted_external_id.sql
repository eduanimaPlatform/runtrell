-- Preserve the external job ID when boundary evidence supersedes acceptance.
ALTER TABLE {{schema}}.attempts ADD COLUMN IF NOT EXISTS accepted_external_id text;
ALTER TABLE {{schema}}.schema_config DROP CONSTRAINT IF EXISTS schema_config_version_check;
ALTER TABLE {{schema}}.schema_config ADD CONSTRAINT schema_config_version_check CHECK (version = 13);
