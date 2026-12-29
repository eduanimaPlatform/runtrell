-- SPDX-License-Identifier: Apache-2.0
-- Only the current execution claim may change a nonterminal service wait.
CREATE OR REPLACE FUNCTION {{schema}}.set_service_capacity_wait(
    run_tenant text, target_run text, claim_worker text, claim_generation numeric,
    now_ms numeric, scopes jsonb, deadline_ms numeric
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$
BEGIN
    PERFORM 1 FROM {{schema}}.runs r
    WHERE (r.tenant, r.id) = (run_tenant, target_run)
      AND r.owner_worker = claim_worker AND r.owner_generation = claim_generation
      AND r.lease_until > now_ms
      AND r.cancel IS NULL AND NOT (r.state ? 'Terminal')
      AND r.state->>'Waiting' IS DISTINCT FROM 'operator action: usage unsettled'
      AND ((r.spec->>'deadline')::numeric > now_ms OR r.spec->>'deadline' IS NULL)
    FOR UPDATE;

    IF FOUND THEN
        UPDATE {{schema}}.service_runs s
        SET capacity_scopes = scopes, capacity_deadline = deadline_ms
        WHERE (s.tenant, s.run_id) = (run_tenant, target_run)
          AND (s.capacity_scopes, s.capacity_deadline) IS DISTINCT FROM (scopes, deadline_ms);
    END IF;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.set_service_capacity_wait(
    text, text, text, numeric, numeric, jsonb, numeric
) FROM PUBLIC;

-- The locked Run row supplies the identity and state. Cancellation may
-- legitimately close a Run without a worker claim, including one still leased.
CREATE OR REPLACE FUNCTION {{schema}}.clear_terminal_service_wait() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
AS $$
BEGIN
    UPDATE {{schema}}.service_runs s
    SET capacity_scopes = NULL, capacity_deadline = NULL
    WHERE (s.tenant, s.run_id) = (NEW.tenant, NEW.id)
      AND (s.capacity_scopes IS NOT NULL OR s.capacity_deadline IS NOT NULL);
    RETURN NULL;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.clear_terminal_service_wait() FROM PUBLIC;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_trigger
                   WHERE tgrelid = '{{schema}}.runs'::regclass
                     AND tgname = 'clear_terminal_service_wait') THEN
        CREATE TRIGGER clear_terminal_service_wait
        AFTER UPDATE OF state ON {{schema}}.runs
        FOR EACH ROW
        WHEN (NOT (OLD.state ? 'Terminal') AND NEW.state ? 'Terminal')
        EXECUTE FUNCTION {{schema}}.clear_terminal_service_wait();
    END IF;
END
$$;
