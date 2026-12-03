-- Only Runs registered by execution-service admission are dispatched here.
CREATE TABLE IF NOT EXISTS {{schema}}.service_runs (
    tenant text NOT NULL,
    run_id text NOT NULL,
    source text NOT NULL,
    position bigint GENERATED ALWAYS AS IDENTITY,
    ready_at numeric(20,0) NOT NULL,
    yield_revision numeric(20,0),
    last_claim bigint,
    takeovers bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (tenant, run_id),
    FOREIGN KEY (tenant, run_id) REFERENCES {{schema}}.runs (tenant, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS service_source ON {{schema}}.service_runs (tenant, source, last_claim);
