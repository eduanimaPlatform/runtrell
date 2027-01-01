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

-- Receipt lookup, capacity accounting, Run creation and dispatch registration
-- are one transaction. Only this function can create a service receipt.
CREATE FUNCTION {{schema}}.admit_run(
    request_spec jsonb, effective_spec jsonb, fingerprint text, phase_digest text,
    source text, idempotency_key text, specification_digest text, input_revision text, ready_at numeric
) RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    target_tenant text := request_spec->>'tenant';
    target_principal text := request_spec->>'principal';
    previous {{schema}}.service_admissions%ROWTYPE;
    run_id text;
BEGIN
    IF NULLIF(target_tenant, '') IS NULL OR target_principal IS NULL
       OR NULLIF(source, '') IS NULL OR NULLIF(idempotency_key, '') IS NULL
       OR NULLIF(specification_digest, '') IS NULL OR NULLIF(input_revision, '') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid service admission';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended(
        jsonb_build_array('{{schema}}', target_tenant, target_principal, source, idempotency_key)::text, 0));
    SELECT a.* INTO previous FROM {{schema}}.service_admissions a
    WHERE (a.tenant, a.principal, a.request_source, a.idempotency_key) =
          (target_tenant, target_principal, source, admit_run.idempotency_key);
    IF FOUND THEN
        IF previous.specification_digest <> admit_run.specification_digest THEN
            RAISE EXCEPTION USING ERRCODE = '23505', MESSAGE = 'conflicting service admission';
        END IF;
        RETURN previous.run_id;
    END IF;
    run_id := {{schema}}.create_service_run(request_spec, effective_spec, fingerprint, phase_digest, source, ready_at);
    INSERT INTO {{schema}}.service_admissions
        (tenant, principal, request_source, idempotency_key, specification_digest, input_revision, run_id)
    VALUES (target_tenant, target_principal, source, idempotency_key, specification_digest, input_revision, run_id);
    RETURN run_id;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.admit_run(jsonb, jsonb, text, text, text, text, text, text, numeric) FROM PUBLIC;

CREATE FUNCTION {{schema}}.owns_service_run(
    target_tenant text, target_id text, owner_principal text, owner_source text
) RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM {{schema}}.service_admissions
                   WHERE (tenant, run_id, principal, request_source) =
                         (target_tenant, target_id, owner_principal, owner_source))
$$;
REVOKE ALL ON FUNCTION {{schema}}.owns_service_run(text, text, text, text) FROM PUBLIC;

-- Admission has no table access to specifications or ownership bindings.
-- The transport supplies the authenticated tenant, principal and source.
CREATE FUNCTION {{schema}}.owned_service_admission(
    target_tenant text, target_id text, owner_principal text, owner_source text
) RETURNS TABLE(specification_digest text, input_revision text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT a.specification_digest, a.input_revision FROM {{schema}}.service_admissions a
    WHERE (a.tenant, a.run_id, a.principal, a.request_source) =
          (target_tenant, target_id, owner_principal, owner_source)
$$;
REVOKE ALL ON FUNCTION {{schema}}.owned_service_admission(text, text, text, text) FROM PUBLIC;

CREATE FUNCTION {{schema}}.owned_service_result_run(
    target_tenant text, target_id text, owner_principal text, owner_source text
) RETURNS TABLE(run_id text, sequence bigint, snapshot jsonb, completion text, configuration_revision text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    -- An owned Run without an available result returns one row with null fields.
    -- An absent Run or ownership binding returns no rows.
    SELECT result.*
    FROM {{schema}}.runs r
    JOIN {{schema}}.service_admissions a ON (a.tenant, a.run_id) = (r.tenant, r.id)
    LEFT JOIN LATERAL (
        SELECT r.id,
               (SELECT max(e.sequence) FROM {{schema}}.service_events e
                WHERE (e.tenant, e.run_id) = (r.tenant, r.id)),
               {{schema}}.service_snapshot(r.state, r.cancel, r.stop, r.cleanup, r.settlement),
               r.completion, r.spec->>'config_version'
        WHERE r.erasure IS NULL AND r.state ? 'Terminal'
    ) result ON true
    WHERE (a.tenant, a.run_id, a.principal, a.request_source) =
          (target_tenant, target_id, owner_principal, owner_source)
$$;
REVOKE ALL ON FUNCTION {{schema}}.owned_service_result_run(text, text, text, text) FROM PUBLIC;

-- A null cursor selects the current status. A cursor reads one retained page.
CREATE FUNCTION {{schema}}.owned_service_events(
    target_tenant text, target_id text, owner_principal text, owner_source text, after_sequence bigint
) RETURNS TABLE(first bigint, last bigint, run_id text, sequence bigint, snapshot jsonb, completion text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH retained AS (
        SELECT e.run_id, e.sequence, e.snapshot
        FROM {{schema}}.service_events e
        JOIN {{schema}}.service_admissions a USING (tenant, run_id)
        WHERE (a.tenant, a.run_id, a.principal, a.request_source) =
              (target_tenant, target_id, owner_principal, owner_source)
    ), bounds AS (
        SELECT min(e.sequence) AS first, max(e.sequence) AS last FROM retained e
    )
    SELECT b.first, b.last, event.run_id, event.sequence,
           CASE WHEN after_sequence IS NOT NULL AND event.snapshot IS NOT NULL THEN event.snapshot
                ELSE {{schema}}.service_snapshot(r.state, r.cancel, r.stop, r.cleanup, r.settlement)
           END,
           CASE WHEN after_sequence IS NULL OR (event.snapshot IS NULL AND r.state->'Terminal' ? 'Succeeded')
                THEN r.completion END
    FROM bounds b
    JOIN {{schema}}.runs r ON (r.tenant, r.id) = (target_tenant, target_id)
    LEFT JOIN LATERAL (
        SELECT e.run_id, e.sequence, e.snapshot FROM retained e
        WHERE (after_sequence IS NULL AND e.sequence = b.last) OR e.sequence > after_sequence
        ORDER BY e.sequence LIMIT 64
    ) event ON true
    WHERE b.first IS NOT NULL
    ORDER BY event.sequence
$$;
REVOKE ALL ON FUNCTION {{schema}}.owned_service_events(text, text, text, text, bigint) FROM PUBLIC;

CREATE FUNCTION {{schema}}.request_service_erasure(
    target_tenant text, target_id text, owner_principal text, owner_source text
) RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT {{schema}}.owns_service_run(target_tenant, target_id, owner_principal, owner_source) THEN
        RAISE EXCEPTION USING ERRCODE = 'RT002', MESSAGE = 'Run not found';
    END IF;
    PERFORM {{schema}}.request_run_erasure(target_tenant, target_id);
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.request_service_erasure(text, text, text, text) FROM PUBLIC;

CREATE FUNCTION {{schema}}.clear_run_spec_transcript(spec jsonb) RETURNS jsonb
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE WHEN spec ? 'phases' THEN jsonb_set(clean, '{phases}', (
        SELECT jsonb_agg(jsonb_set(phase, '{completion,output_schema}', 'null') ORDER BY ordinal)
        FROM jsonb_array_elements(spec->'phases') WITH ORDINALITY AS items(phase, ordinal)
    )) ELSE clean END
    FROM (SELECT jsonb_set(jsonb_set(spec || '{"input":"","images":[]}', '{continuation,instruction}', '""'),
                          '{completion,output_schema}', 'null') AS clean) scrubbed
$$;
REVOKE ALL ON FUNCTION {{schema}}.clear_run_spec_transcript(jsonb) FROM PUBLIC;

-- Internal shared transition for owner cancellation and host-authorized
-- erasure commands. Runtime logins receive only the authorized entry point.
CREATE FUNCTION {{schema}}.cancel_run_tree(target_tenant text, target_id text)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    targets jsonb;
    current_run {{schema}}.runs%ROWTYPE;
    current_handle jsonb;
    work_pending boolean;
    purge_now boolean;
    progress jsonb;
BEGIN
    targets := {{schema}}.lock_run_tree(target_tenant, target_id);
    FOR current_handle IN SELECT value FROM jsonb_array_elements(targets) LOOP
        SELECT * INTO STRICT current_run FROM {{schema}}.runs
        WHERE (tenant,id) = (current_handle->>'tenant',current_handle->>'id');
        IF current_run.state ? 'Terminal' THEN
            CONTINUE;
        END IF;
        PERFORM FROM {{schema}}.attempts
        WHERE (tenant,run_id) = (current_run.tenant,current_run.id) ORDER BY id FOR NO KEY UPDATE;
        -- A pre-dispatch intent with no settlement evidence needs no stop.
        -- Uncertain evidence stays pending for the worker to reconcile.
        SELECT EXISTS (
            SELECT FROM {{schema}}.attempts a
            WHERE (a.tenant,a.run_id) = (current_run.tenant,current_run.id) AND NOT a.settled
              AND NOT COALESCE(
                  NOT a.retired AND a.request->>'kind' <> 'ChildRun'
                  AND COALESCE(a.unsettled_result, 'null') = 'null'
                  AND (a.state = '"Intent"' OR (a.state = '"Sent"' AND COALESCE(a.body_admission, 'null') <> 'null')),
                  false
              )
        ) OR (((current_run.stop, current_run.cleanup) <> ('"Confirmed"','"Confirmed"'))
              AND {{schema}}.run_has_retained_effects(current_run.tenant, current_run.id))
          OR EXISTS (SELECT FROM {{schema}}.executions e
                     WHERE (e.tenant,e.run_id) = (current_run.tenant,current_run.id) AND NOT e.reclaimed)
          OR current_run.delivery = '"Unknown"' OR current_run.delivery ? 'Accepted'
        INTO work_pending;

        UPDATE {{schema}}.attempts a SET approvals = CASE
            WHEN a.approvals->-1->'decision' = 'null'
                THEN jsonb_set(a.approvals, '{-1,decision}', '"Cancelled"')
            ELSE jsonb_set(a.approvals, '{-1,invalidated}', 'true')
        END
        WHERE (a.tenant,a.run_id) = (current_run.tenant,current_run.id) AND NOT a.settled
          AND (a.approvals->-1->'request'->>'send_count')::bigint = a.send_count
          AND a.approvals->-1->'decision' IN ('null', '"AllowOnce"');

        -- If copies of the transcript may exist, the worker performs their
        -- scrub under the ordinary cleanup and settlement fences.
        purge_now := current_run.spec->>'transcript' IN ('purge_on_failure', 'purge_on_terminal')
            AND NOT work_pending AND current_run.transcript_purge IS NULL
            AND current_run.settlement IN ('"NotRequired"', '"Confirmed"')
            AND COALESCE(current_run.phase->'seals', '[]') = '[]'
            AND NOT EXISTS (SELECT FROM {{schema}}.attempts a
                            WHERE (a.tenant,a.run_id) = (current_run.tenant,current_run.id))
            AND NOT EXISTS (SELECT FROM {{schema}}.executions e
                            WHERE (e.tenant,e.run_id) = (current_run.tenant,current_run.id))
            AND NOT EXISTS (SELECT FROM {{schema}}.runs child
                            WHERE (child.parent_tenant,child.parent_id) = (current_run.tenant,current_run.id));
        progress := CASE WHEN work_pending THEN '"Pending"'::jsonb ELSE '"NotRequired"'::jsonb END;
        UPDATE {{schema}}.runs SET
            state = '{"Terminal":{"Cancelled":"client_canceled"}}', cancel = 'client_canceled',
            stop = progress, cleanup = progress,
            revision = revision + 1,
            spec = CASE WHEN purge_now THEN {{schema}}.clear_run_spec_transcript(spec) ELSE spec END,
            request_spec = CASE WHEN purge_now THEN {{schema}}.clear_run_spec_transcript(request_spec) ELSE request_spec END,
            checkpoint = CASE WHEN NOT purge_now THEN checkpoint END,
            output = CASE WHEN NOT purge_now THEN output END,
            receipt = CASE WHEN NOT purge_now THEN receipt END,
            transcript_purge = CASE WHEN purge_now THEN
                jsonb_build_object('request', request_fingerprint, 'completion', NULL, 'at', NULL)
                ELSE transcript_purge END
        WHERE (tenant,id) = (current_run.tenant,current_run.id);
        DELETE FROM {{schema}}.queue_entries WHERE key = current_run.tenant || ':' || current_run.id;
        UPDATE {{schema}}.capacity_slots SET holder = NULL
        WHERE holder = 'queue:' || current_run.tenant || ':' || current_run.id;
    END LOOP;
    PERFORM pg_notify('runtrell_service_ready', '{{schema}}');
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.cancel_run_tree(text, text) FROM PUBLIC;

CREATE FUNCTION {{schema}}.cancel_run(
    target_tenant text, target_id text, owner_principal text, owner_source text
) RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT {{schema}}.owns_service_run(target_tenant, target_id, owner_principal, owner_source) THEN
        RAISE EXCEPTION USING ERRCODE = 'RT002', MESSAGE = 'Run not found';
    END IF;
    PERFORM {{schema}}.cancel_run_tree(target_tenant, target_id);
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.cancel_run(text, text, text, text) FROM PUBLIC;
