-- Required operation permit scopes and their configured limits.
ALTER TABLE {{schema}}.service_runs ADD COLUMN IF NOT EXISTS capacity_scopes jsonb;
CREATE INDEX IF NOT EXISTS service_capacity_scopes ON {{schema}}.service_runs USING gin(capacity_scopes);
