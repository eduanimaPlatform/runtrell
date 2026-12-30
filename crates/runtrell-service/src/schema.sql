-- SPDX-License-Identifier: Apache-2.0
CREATE TABLE {{schema}}.service_admissions (
    tenant text NOT NULL,
    principal text NOT NULL,
    request_source text NOT NULL,
    idempotency_key text NOT NULL,
    specification_digest text NOT NULL,
    input_revision text NOT NULL,
    run_id text NOT NULL,
    PRIMARY KEY (tenant, principal, request_source, idempotency_key),
    UNIQUE (tenant, run_id),
    FOREIGN KEY (tenant, run_id) REFERENCES {{schema}}.runs (tenant, id) ON DELETE CASCADE
);
CREATE TABLE {{schema}}.service_events (
    tenant text NOT NULL,
    run_id text NOT NULL,
    sequence bigint NOT NULL,
    -- NULL marks a terminal event projected from the current Run.
    snapshot jsonb CHECK (
        snapshot IS NULL OR (snapshot->>'state' IN ('queued', 'running', 'finalizing', 'waiting')) IS TRUE
    ),
    PRIMARY KEY (tenant, run_id, sequence),
    FOREIGN KEY (tenant, run_id) REFERENCES {{schema}}.service_admissions (tenant, run_id) ON DELETE CASCADE
);
CREATE FUNCTION {{schema}}.service_snapshot(
    state jsonb, cancel text, stop jsonb, cleanup jsonb, settlement jsonb
) RETURNS jsonb LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object('state',
        CASE
            WHEN state ? 'Queued' THEN 'queued'
            WHEN state ? 'Running' THEN 'running'
            WHEN state ? 'Finalizing' THEN 'finalizing'
            WHEN state ? 'Waiting' THEN 'waiting'
            WHEN state->'Terminal' ? 'Succeeded' THEN 'succeeded'
            WHEN state->'Terminal' ? 'Cancelled' THEN 'canceled'
            WHEN state->'Terminal' ? 'DeadlineReached' THEN 'deadline_reached'
            WHEN state->'Terminal' ? 'BudgetReached' THEN 'budget_reached'
            WHEN state->'Terminal' ? 'StorageByteLimit' THEN 'storage_byte_limit'
            WHEN state->'Terminal' ? 'OutcomeUnknown' THEN 'outcome_unknown'
            WHEN state->'Terminal' ? 'Stalled' THEN 'stalled'
            ELSE 'execution_failed'
        END, 'canceled', cancel IS NOT NULL,
                             'stop', stop, 'cleanup', cleanup, 'settlement', settlement)
$$;
CREATE FUNCTION {{schema}}.service_record_event()
RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    current_run {{schema}}.runs%ROWTYPE;
    next_sequence bigint;
BEGIN
    IF TG_OP = 'INSERT' THEN
        SELECT * INTO STRICT current_run FROM {{schema}}.runs
        WHERE (tenant, id) = (NEW.tenant, NEW.run_id) FOR NO KEY UPDATE;
    ELSE
        current_run := NEW;
        IF NOT EXISTS (
            SELECT 1 FROM {{schema}}.service_admissions
            WHERE (tenant, run_id) = (current_run.tenant, current_run.id)
        ) THEN RETURN NEW;
        END IF;
    END IF;

    -- The Run row lock serializes recording and pruning with transitions.
    SELECT COALESCE(MAX(sequence), 0) + 1 INTO next_sequence
      FROM {{schema}}.service_events
      WHERE (tenant, run_id) = (current_run.tenant, current_run.id);
    INSERT INTO {{schema}}.service_events VALUES (
        current_run.tenant, current_run.id, next_sequence,
        CASE WHEN NOT (current_run.state ? 'Terminal') THEN
            {{schema}}.service_snapshot(
                current_run.state, current_run.cancel, current_run.stop, current_run.cleanup, current_run.settlement
            )
        END
    );
    DELETE FROM {{schema}}.service_events
      WHERE (tenant, run_id) = (current_run.tenant, current_run.id)
        AND sequence <= next_sequence - 256;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.service_record_event() FROM PUBLIC;

CREATE TRIGGER service_record_admission AFTER INSERT ON {{schema}}.service_admissions
FOR EACH ROW EXECUTE FUNCTION {{schema}}.service_record_event();

CREATE TRIGGER service_record_event AFTER UPDATE ON {{schema}}.runs
FOR EACH ROW WHEN (
    (OLD.state, OLD.cancel, OLD.stop, OLD.cleanup, OLD.settlement)
    IS DISTINCT FROM (NEW.state, NEW.cancel, NEW.stop, NEW.cleanup, NEW.settlement)
) EXECUTE FUNCTION {{schema}}.service_record_event();
