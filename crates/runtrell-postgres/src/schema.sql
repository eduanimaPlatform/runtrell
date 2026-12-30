-- SPDX-License-Identifier: Apache-2.0
CREATE TABLE {{schema}}.schema_config (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    capacity jsonb NOT NULL
);
CREATE TABLE {{schema}}.runs (
    handle jsonb NOT NULL,
    tenant text GENERATED ALWAYS AS (handle->>'tenant') STORED NOT NULL,
    id text GENERATED ALWAYS AS (handle->>'id') STORED NOT NULL,
    spec jsonb NOT NULL,
    request_spec jsonb NOT NULL,
    service_root boolean NOT NULL,
    principal text GENERATED ALWAYS AS (spec->>'principal') STORED NOT NULL,
    request_key text GENERATED ALWAYS AS (spec->>'request_key') STORED NOT NULL,
    account text GENERATED ALWAYS AS (spec->>'account') STORED NOT NULL,
    session_id text GENERATED ALWAYS AS (spec->>'session') STORED,
    parent_tenant text GENERATED ALWAYS AS (spec->'parent'->>'tenant') STORED,
    parent_id text GENERATED ALWAYS AS (spec->'parent'->>'id') STORED,
    schema integer NOT NULL, revision numeric(20,0) NOT NULL,
    sequence numeric(20,0) NOT NULL, generation numeric(20,0) NOT NULL,
    owner jsonb,
    owner_worker text GENERATED ALWAYS AS (owner->>'worker') STORED,
    owner_generation numeric(20,0) GENERATED ALWAYS AS ((owner->>'generation')::numeric) STORED,
    lease_until numeric(20,0) GENERATED ALWAYS AS ((owner->>'lease_until')::numeric) STORED,
    state jsonb NOT NULL, checkpoint jsonb, phase jsonb, cancel text,
    stop jsonb NOT NULL, cleanup jsonb NOT NULL, settlement jsonb NOT NULL,
    settlement_retry jsonb,
    delivery jsonb NOT NULL, output jsonb, receipt jsonb, completion text,
    erasure text CHECK (erasure IN ('pending', 'done')),
    transcript_purge jsonb,
    PRIMARY KEY(tenant,id)
);
CREATE UNIQUE INDEX embedded_request_key
    ON {{schema}}.runs(tenant,principal,request_key) WHERE NOT service_root;
CREATE INDEX run_parent ON {{schema}}.runs(parent_tenant,parent_id);
CREATE INDEX session_pending ON {{schema}}.runs(tenant,session_id,sequence)
    WHERE NOT (state ? 'Terminal');
CREATE TABLE {{schema}}.sessions (
    key text PRIMARY KEY, sequence numeric(20,0) NOT NULL DEFAULT 0,
    context_revision numeric(20,0) NOT NULL DEFAULT 0
);
CREATE TABLE {{schema}}.budget_accounts (
    id text PRIMARY KEY, tenant text NOT NULL,
    parent text REFERENCES {{schema}}.budget_accounts(id),
    "limit" jsonb NOT NULL, reserved jsonb NOT NULL, used jsonb NOT NULL,
    unknown numeric(20,0) NOT NULL, exhausted boolean NOT NULL, warnings jsonb NOT NULL, policy jsonb NOT NULL, quantity_reserved jsonb NOT NULL, quantity_used jsonb NOT NULL, quantity_warnings jsonb NOT NULL
);
CREATE INDEX account_parent ON {{schema}}.budget_accounts(parent);
CREATE TABLE {{schema}}.attempts (
    id text PRIMARY KEY, run jsonb NOT NULL,
    tenant text GENERATED ALWAYS AS (run->>'tenant') STORED NOT NULL,
    run_id text GENERATED ALWAYS AS (run->>'id') STORED NOT NULL,
    request jsonb NOT NULL,
    operation_key text GENERATED ALWAYS AS (request->>'key') STORED NOT NULL,
    attempt bigint GENERATED ALWAYS AS ((request->>'attempt')::bigint) STORED NOT NULL,
    state jsonb NOT NULL, result jsonb,
    external_id text GENERATED ALWAYS AS
      (COALESCE(result->'Applied'->>'external_id',result->'Accepted'->>'external_id')) STORED,
    settled boolean NOT NULL, unknown_usage boolean NOT NULL, retired boolean NOT NULL DEFAULT false,
    send_generation numeric(20,0), send_count bigint NOT NULL,
    replay_proof_generation numeric(20,0), created_at numeric(20,0) NOT NULL,
    finished_at numeric(20,0), usage_observations jsonb NOT NULL, unsettled_result jsonb, lookup_failure jsonb,
    recovery jsonb, body_admission jsonb, releases bigint NOT NULL DEFAULT 0,
    approvals jsonb NOT NULL DEFAULT '[]'::jsonb,
    superseded_by_outcome_retry boolean NOT NULL DEFAULT false,
    accepted_external_id text,
    control_result jsonb,
    usage_receipt jsonb,
    send_worker text,
    UNIQUE(tenant,run_id,operation_key,attempt),
    FOREIGN KEY(tenant,run_id) REFERENCES {{schema}}.runs(tenant,id)
);
CREATE INDEX attempts_awaiting_body ON {{schema}}.attempts(tenant,run_id)
    WHERE NOT settled AND NOT retired AND body_admission IS NOT NULL;
-- Immutable attribution only: preserve referential integrity without copying
-- reservation, usage or settlement state to every ancestor account.
CREATE TABLE {{schema}}.attempt_accounts (
    attempt_id text REFERENCES {{schema}}.attempts(id),
    account_id text REFERENCES {{schema}}.budget_accounts(id),
    PRIMARY KEY(attempt_id,account_id)
);
CREATE INDEX attempt_accounts_account ON {{schema}}.attempt_accounts(account_id);
-- Query projection only. Balances remain atomically maintained on accounts.
CREATE VIEW {{schema}}.budget_entries AS
SELECT a.id AS attempt_id, p.account_id, a.request->'reserve' AS reservation,
    COALESCE(a.control_result->'Applied'->'usage',a.control_result->'Failed'->'usage',
             a.result->'Applied'->'usage',a.result->'Failed'->'usage') AS usage,
    a.unknown_usage AS unknown, a.settled
FROM {{schema}}.attempts a
JOIN {{schema}}.attempt_accounts p ON p.attempt_id=a.id;
CREATE TABLE {{schema}}.slots (
    key text PRIMARY KEY, tenant text NOT NULL, run text NOT NULL, kind jsonb NOT NULL,
    provider_quota_group text
);
CREATE INDEX slot_run ON {{schema}}.slots(tenant,run,kind);
CREATE TABLE {{schema}}.queue_tenants (
    tenant text PRIMARY KEY
);
CREATE TABLE {{schema}}.queue_entries (
    key text PRIMARY KEY, tenant text NOT NULL REFERENCES {{schema}}.queue_tenants(tenant),
    position bigserial UNIQUE, scheduling jsonb NOT NULL, deadline numeric(20,0) NOT NULL
);
CREATE INDEX queue_tenant_order ON {{schema}}.queue_entries(tenant,position);
CREATE INDEX queue_deadline ON {{schema}}.queue_entries(deadline,position);
-- Each permit is an independent lockable row, not a shared counter.
CREATE TABLE {{schema}}.capacity_slots (
    scope text NOT NULL, ordinal bigint NOT NULL, holder text,
    PRIMARY KEY(scope,ordinal), UNIQUE(scope,holder)
);
CREATE INDEX capacity_free ON {{schema}}.capacity_slots(scope,ordinal) WHERE holder IS NULL;
CREATE INDEX capacity_holder ON {{schema}}.capacity_slots(holder) WHERE holder IS NOT NULL;
CREATE TABLE {{schema}}.late_results (
    operation text NOT NULL REFERENCES {{schema}}.attempts(id), generation text NOT NULL,
    worker text NOT NULL, digest text NOT NULL, observed_at numeric(20,0) NOT NULL,
    result jsonb NOT NULL,
    rejected boolean NOT NULL DEFAULT false,
    PRIMARY KEY(operation,generation,worker,digest)
);
-- Dispatch ordering metadata only; never acquired by Run/budget/slot updates.
CREATE TABLE {{schema}}.queue_policy (
    singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
    last_tenant text, priority_streak integer NOT NULL DEFAULT 0
);
INSERT INTO {{schema}}.queue_policy(singleton) VALUES(true);
CREATE INDEX attempts_unsettled ON {{schema}}.attempts(tenant,run_id) WHERE NOT settled;
CREATE INDEX slot_kind ON {{schema}}.slots(kind);
-- Independent execution inventory: fixed inputs plus monotonic cleanup receipts.
CREATE TABLE {{schema}}.executions (
    owner jsonb NOT NULL,
    tenant text GENERATED ALWAYS AS (owner->>'tenant') STORED NOT NULL,
    run_id text GENERATED ALWAYS AS (owner->>'id') STORED NOT NULL,
    context_operation text NOT NULL,
    request jsonb NOT NULL,
    revision numeric(20,0) NOT NULL CHECK (revision >= 0),
    cancel_requested boolean NOT NULL,
    observation jsonb,
    resources jsonb NOT NULL,
    reclaimed boolean NOT NULL,
    PRIMARY KEY(tenant,run_id,context_operation)
);
CREATE INDEX execution_pending ON {{schema}}.executions(tenant,run_id,context_operation)
    WHERE NOT reclaimed;

CREATE TABLE {{schema}}.owner_receipts (
    key text PRIMARY KEY,
    receipt jsonb NOT NULL,
    CHECK (key = receipt->'command'->>'key')
);

-- Only opaque SVG provider JSON is redacted from immutable owner accounting
-- receipts. Normalized counters, model, price, amount and basis remain intact.
CREATE FUNCTION {{schema}}.erase_svg_reported(svg jsonb) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    reported jsonb := svg->'reported';
    cleaned jsonb;
    field text;
    counter jsonb;
BEGIN
    IF jsonb_typeof(reported) IS DISTINCT FROM 'object' THEN
        RETURN 'null'::jsonb;
    END IF;
    cleaned := jsonb_build_object('model', CASE
        WHEN jsonb_typeof(svg->'model') = 'string' AND reported->'model' = svg->'model'
        THEN svg->'model' ELSE 'false'::jsonb END);
    FOREACH field IN ARRAY ARRAY['input_tokens','output_tokens','reasoning_tokens','total_tokens'] LOOP
        counter := reported->field;
        IF counter IS NULL OR counter = 'null'::jsonb THEN
            counter := 'null'::jsonb;
        ELSIF jsonb_typeof(counter) = 'number'
              AND counter::text ~ '^(0|[1-9][0-9]*)$' THEN
            IF counter::text::numeric > 18446744073709551615 THEN
                counter := 'false'::jsonb;
            END IF; -- Retain valid u64 numbers, including normalized-counter mismatches.
        ELSE
            counter := 'false'::jsonb; -- Preserve invalid evidence without retaining its text.
        END IF;
        cleaned := cleaned || jsonb_build_object(field, counter);
    END LOOP;
    RETURN cleaned;
END $$;

CREATE FUNCTION {{schema}}.erase_receipt_payload(receipt jsonb) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    cleaned jsonb := receipt;
    usage_path text[];
    svg jsonb;
BEGIN
    FOR usage_path IN SELECT path FROM (VALUES
        (ARRAY['request','Settle','recovery','usage','svg_usage']),
        (ARRAY['result','Settled','previous','svg_usage']),
        (ARRAY['result','Settled','settled','svg_usage'])
    ) AS paths(path) LOOP
        svg := cleaned #> usage_path;
        IF jsonb_typeof(svg) = 'object' THEN
            cleaned := jsonb_set(cleaned, array_append(usage_path, 'reported'), {{schema}}.erase_svg_reported(svg));
        END IF;
    END LOOP;
    RETURN cleaned;
END $$;

-- The sole receipt UPDATE permitted is the exact deterministic redaction above,
-- while its owning Run is fenced pending erasure or phase purge.
CREATE FUNCTION {{schema}}.immutable_owner_receipt() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF NEW.key = OLD.key
           AND NEW.receipt = {{schema}}.erase_receipt_payload(OLD.receipt)
           AND NEW.receipt <> OLD.receipt
           AND EXISTS (
               SELECT 1 FROM {{schema}}.runs r
               WHERE r.tenant = OLD.receipt->'run'->>'tenant'
                 AND r.id = OLD.receipt->'run'->>'id'
                 AND (r.erasure = 'pending' OR r.phase->'seals'->-1->'purged_at' = 'null'::jsonb)
           ) THEN
            RETURN NEW;
        END IF;
    END IF;
    RAISE EXCEPTION 'owner receipts are immutable' USING ERRCODE = '55000';
END $$;

CREATE TRIGGER immutable_owner_receipt BEFORE UPDATE OR DELETE ON {{schema}}.owner_receipts
FOR EACH ROW EXECUTE FUNCTION {{schema}}.immutable_owner_receipt();

CREATE TABLE {{schema}}.allowance_periods (
    allowance text NOT NULL,
    scope text NOT NULL,
    period text NOT NULL,
    capacity numeric(20,0) NOT NULL CHECK (capacity BETWEEN 0 AND 18446744073709551615),
    consumed numeric(20,0) NOT NULL DEFAULT 0 CHECK (consumed BETWEEN 0 AND capacity),
    PRIMARY KEY (allowance, scope, period)
);
CREATE TABLE {{schema}}.allowance_receipts (
    allowance text NOT NULL,
    scope text NOT NULL,
    period text NOT NULL,
    receipt text NOT NULL,
    quantity numeric(20,0) NOT NULL CHECK (quantity BETWEEN 0 AND 18446744073709551615),
    included numeric(20,0) NOT NULL CHECK (included BETWEEN 0 AND quantity),
    PRIMARY KEY (allowance, scope, period, receipt),
    FOREIGN KEY (allowance, scope, period) REFERENCES {{schema}}.allowance_periods
);

-- Only Runs registered by execution-service admission are dispatched here.
CREATE TABLE {{schema}}.service_runs (
    tenant text NOT NULL,
    run_id text NOT NULL,
    source text NOT NULL,
    position bigint GENERATED ALWAYS AS IDENTITY,
    ready_at numeric(20,0) NOT NULL,
    yield_revision numeric(20,0),
    last_claim bigint,
    takeovers bigint NOT NULL DEFAULT 0,
    capacity_scopes jsonb,
    capacity_deadline numeric,
    PRIMARY KEY (tenant, run_id),
    FOREIGN KEY (tenant, run_id) REFERENCES {{schema}}.runs (tenant, id) ON DELETE CASCADE
);
CREATE INDEX service_source ON {{schema}}.service_runs (tenant, source, last_claim);
CREATE INDEX service_capacity_scopes ON {{schema}}.service_runs USING gin(capacity_scopes);

-- Only the current execution claim may change a nonterminal service wait.
CREATE FUNCTION {{schema}}.set_service_capacity_wait(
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
CREATE FUNCTION {{schema}}.clear_terminal_service_wait() RETURNS trigger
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

CREATE TRIGGER clear_terminal_service_wait
AFTER UPDATE OF state ON {{schema}}.runs
FOR EACH ROW
WHEN (NOT (OLD.state ? 'Terminal') AND NEW.state ? 'Terminal')
EXECUTE FUNCTION {{schema}}.clear_terminal_service_wait();

-- Admission can create an initial row. The caller never supplies lifecycle
-- fields, even when it is the owner or a worker using the same entry point.
CREATE FUNCTION {{schema}}.admit_run(requested jsonb) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    initial_sequence numeric := (requested->>'sequence')::numeric;
    session_id text := requested->'spec'->>'session';
BEGIN
    IF NOT COALESCE(
        (session_id IS NULL AND initial_sequence = 0) OR (session_id IS NOT NULL AND initial_sequence > 0),
        false
    ) THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'invalid Run admission sequence';
    END IF;
    INSERT INTO {{schema}}.runs (
        handle, spec, request_spec, service_root, schema, revision, sequence,
        generation, state, stop, cleanup, settlement, delivery, phase
    )
    SELECT requested->'handle', requested->'spec', requested->'request_spec',
           (requested->>'service_root')::boolean, 1, 0, initial_sequence,
           0, '"Queued"', '"NotRequired"', '"NotRequired"', '"NotRequired"', '"None"',
           CASE WHEN requested->'phase'->>'request_digest' IS NOT NULL THEN
               jsonb_build_object('request_digest', requested->'phase'->>'request_digest', 'seals', '[]'::jsonb)
           END;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.admit_run(jsonb) FROM PUBLIC;

CREATE FUNCTION {{schema}}.cancel_run(
    target_tenant text, target_id text, reason text, pending boolean, purge jsonb
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    progress jsonb := CASE WHEN pending THEN '"Pending"'::jsonb ELSE '"NotRequired"'::jsonb END;
BEGIN
    UPDATE {{schema}}.runs r SET
        state = jsonb_build_object('Terminal', jsonb_build_object('Cancelled', reason)),
        cancel = reason, stop = progress, cleanup = progress, revision = r.revision + 1,
        spec = CASE WHEN purge IS NULL THEN r.spec ELSE purge->'spec' END,
        request_spec = CASE WHEN purge IS NULL THEN r.request_spec ELSE purge->'request_spec' END,
        phase = CASE WHEN purge IS NULL THEN r.phase ELSE NULLIF(purge->'phase', 'null') END,
        transcript_purge = CASE WHEN purge IS NULL THEN r.transcript_purge ELSE
            jsonb_build_object('request', purge->'transcript_purge'->>'request', 'completion', NULL, 'at', NULL) END,
        checkpoint = CASE WHEN purge IS NULL THEN r.checkpoint END,
        output = CASE WHEN purge IS NULL THEN r.output END,
        receipt = CASE WHEN purge IS NULL THEN r.receipt END
    WHERE (r.tenant, r.id) = (target_tenant, target_id)
        AND r.erasure IS NULL AND NOT (r.state ? 'Terminal') AND reason IS NOT NULL
        AND (purge IS NULL OR (
            NOT pending AND r.spec->>'transcript' IN ('purge_on_failure', 'purge_on_terminal')
            AND r.settlement IN ('"NotRequired"', '"Confirmed"') AND r.transcript_purge IS NULL
            AND purge->'spec'->>'input' = '' AND purge->'request_spec'->>'input' = ''
            AND ((purge->'spec') - ARRAY['input', 'images', 'continuation', 'completion', 'phases'])::text
                = (r.spec - ARRAY['input', 'images', 'continuation', 'completion', 'phases'])::text
            AND ((purge->'request_spec') - ARRAY['input', 'images', 'continuation', 'completion', 'phases'])::text
                = (r.request_spec - ARRAY['input', 'images', 'continuation', 'completion', 'phases'])::text
            AND NULLIF(purge->'phase', 'null')::text IS NOT DISTINCT FROM (
                CASE WHEN r.phase IS NOT NULL THEN jsonb_set(r.phase, '{seals}', (
                    SELECT COALESCE(jsonb_agg(
                        jsonb_set(jsonb_set(seal, '{output}', 'null'), '{receipt,diagnostics}', '[]')
                        ORDER BY ordinal), '[]')
                    FROM jsonb_array_elements(r.phase->'seals') WITH ORDINALITY AS items(seal, ordinal)
                )) END
            )::text
        ));
    IF NOT FOUND THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'invalid Run cancellation';
    END IF;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.cancel_run(text, text, text, boolean, jsonb) FROM PUBLIC;

CREATE FUNCTION {{schema}}.erase_run(target_tenant text, target_id text, scrubbed_spec jsonb)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF scrubbed_spec IS NULL THEN
        UPDATE {{schema}}.runs SET erasure = 'done'
        WHERE (tenant, id) = (target_tenant, target_id) AND erasure = 'pending';
    ELSE
        UPDATE {{schema}}.runs r SET erasure = 'pending', spec = scrubbed_spec,
            request_spec = scrubbed_spec, owner = NULL, state = '{"Terminal":{"Cancelled":"erased"}}',
            checkpoint = NULL, transcript_purge = NULL, phase = NULL, cancel = NULL,
            delivery = '"None"', output = NULL, receipt = NULL, completion = NULL
        WHERE (r.tenant, r.id) = (target_tenant, target_id)
            AND r.erasure IS NULL AND r.state ? 'Terminal'
            AND r.stop IN ('"NotRequired"', '"Confirmed"')
            AND r.cleanup IN ('"NotRequired"', '"Confirmed"')
            AND r.settlement IN ('"NotRequired"', '"Confirmed"')
            AND scrubbed_spec->>'input' = ''
            AND (scrubbed_spec->>'tenant', scrubbed_spec->>'principal', scrubbed_spec->>'request_key',
                 scrubbed_spec->>'account') = (r.spec->>'tenant', r.principal, r.request_key, r.account)
            AND scrubbed_spec->'parent' IS NOT DISTINCT FROM r.spec->'parent'
            AND scrubbed_spec->'session' IS NOT DISTINCT FROM r.spec->'session';
    END IF;
    IF NOT FOUND THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'invalid Run erasure';
    END IF;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.erase_run(text, text, jsonb) FROM PUBLIC;
