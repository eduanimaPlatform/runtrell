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
    request_fingerprint text NOT NULL,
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
-- Admission may create a new account but cannot change saved accounting.
CREATE FUNCTION {{schema}}.create_budget_account(
    account_id text, account_tenant text, parent_id text, spend_limit jsonb, account_policy jsonb
) RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF parent_id IS NOT NULL THEN
        PERFORM FROM {{schema}}.budget_accounts a WHERE a.id = parent_id;
        IF NOT FOUND THEN
            RAISE EXCEPTION USING ERRCODE = 'RT002', MESSAGE = 'Budget account not found';
        END IF;
        IF NOT EXISTS (
            SELECT FROM {{schema}}.budget_accounts a
            WHERE a.id = parent_id AND a.tenant IN (account_tenant, '*')
        ) THEN
            RETURN false;
        END IF;
    END IF;
    INSERT INTO {{schema}}.budget_accounts
        (id, tenant, parent, "limit", policy, reserved, used, unknown, exhausted, warnings,
         quantity_reserved, quantity_used, quantity_warnings)
    VALUES (account_id, account_tenant, parent_id, spend_limit, account_policy,
            '{"tokens":0,"micro_usd":0}', '{"tokens":0,"micro_usd":0}', 0, false, '[0,0]',
            '{}', '{}', '{}');
    RETURN true;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.create_budget_account(text, text, text, jsonb, jsonb) FROM PUBLIC;

CREATE FUNCTION {{schema}}.lock_budget_account(account_id text, account_tenant text)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    saved jsonb;
BEGIN
    -- The same order as reservation and settlement, including shared ancestors.
    PERFORM FROM {{schema}}.budget_accounts a
    WHERE a.id IN (
        WITH RECURSIVE chain AS (
            SELECT id,parent FROM {{schema}}.budget_accounts WHERE (id, tenant) = (account_id, account_tenant)
            UNION SELECT p.id,p.parent FROM {{schema}}.budget_accounts p JOIN chain c ON p.id = c.parent
        )
        SELECT id FROM chain
    ) ORDER BY a.id FOR UPDATE;
    SELECT to_jsonb(a) INTO saved FROM {{schema}}.budget_accounts a
    WHERE (a.id, a.tenant) = (account_id, account_tenant);
    RETURN saved;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.lock_budget_account(text, text) FROM PUBLIC;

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
CREATE INDEX owner_receipts_run ON {{schema}}.owner_receipts
    ((receipt#>>'{run,tenant}'), (receipt#>>'{run,id}'));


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


CREATE TABLE {{schema}}.service_admission_gate (
    singleton boolean PRIMARY KEY CHECK (singleton)
);
INSERT INTO {{schema}}.service_admission_gate VALUES (true);

-- Wire shape of the Rust RunSpec and its nested types. The conformance
-- fixture constructs the Rust types explicitly and checks each field.
CREATE FUNCTION {{schema}}.service_run_spec_valid(spec jsonb)
RETURNS boolean LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE inventory AS (
        SELECT '{
            "RunSpec": {
                "tenant":"string", "principal":"string", "request_key":"string",
                "account":"string", "parent":"?RunHandle", "session":"?string",
                "context_revision":"u64", "basis_revision":"u64",
                "config_version":"string", "input":"string", "images":"[]ImageReference",
                "purpose":"string", "deadline":"?u64", "trigger":"Trigger",
                "validator":"string", "validator_version":"string",
                "budget":"ReservationPolicy", "scheduling":"SchedulingPolicy",
                "continuation":"ContinuationPolicy", "compaction":"?CompactionPolicy",
                "completion":"~CompletionPolicy", "transcript":"~TranscriptPolicy",
                "phases":"~[]PhaseConfig", "max_repeated_reads":"?nonzero_u64"
            },
            "RunHandle": {"tenant":"string", "id":"string"},
            "SchedulingPolicy": {"priority":"i32", "weight":"nonzero_u16"},
            "ContinuationPolicy": {"instruction":"string", "max_continuations":"?u64"},
            "CompactionPolicy": {
                "min_remaining_tokens":"u64", "preserve_progress":"~boolean",
                "max_without_progress":"?nonzero_u64"
            },
            "CompletionPolicy": {
                "mode":"CompletionMode", "validation_tool":"?string",
                "output_schema":"?json", "provider_format":"boolean"
            },
            "PhaseConfig": {"id":"string", "tools":"[]string", "completion":"CompletionPolicy"},
            "Namespace": {"owner":"RunHandle", "agent":"string"},
            "FileVersion": {
                "path":"string", "revision":"u64", "hash":"string", "bytes":"u64", "media_type":"?string"
            },
            "ArtifactRef": {
                "owner":"Namespace", "id":"string", "revision":"u64", "hash":"string",
                "bytes":"u64", "manifest":"[]FileVersion", "retention_until":"u64",
                "class":"DataClass", "media_type":"string"
            },
            "WorkspaceImage": {"namespace":"Namespace", "file":"FileVersion", "mime_type":"string"},
            "PdfWorkspace": {"namespace":"Namespace", "file":"FileVersion"},
            "PdfSelection": {"source":"PdfSelectionSource", "pages":"PageRange", "hash":"string", "bytes":"u64"},
            "PageRange": {"first":"u32", "last":"u32"},
            "Wait": {"until":"nonzero_u64"},
            "Shrink": {"min_output_budget_tokens":"nonzero_u64"}
        }'::jsonb AS records, '{
            "ImageReference": {"Artifact":"ArtifactRef", "Workspace":"WorkspaceImage", "PdfSelection":"PdfSelection"},
            "PdfSelectionSource": {"Artifact":"ArtifactRef", "Workspace":"PdfWorkspace"},
            "ReservationPolicy": {"Wait":"Wait", "Shrink":"Shrink"}
        }'::jsonb AS variants, '{
            "ReservationPolicy": ["EndRun","EndAccount"],
            "Trigger": ["Api","Event","Schedule","CaseAppend"],
            "CompletionMode": ["final_submission","validated_ack"],
            "TranscriptPolicy": ["retain","purge_on_success","purge_on_failure","purge_on_terminal"],
            "DataClass": ["Workspace","Intermediate","Final","Checkpoint","Log"]
        }'::jsonb AS enums
    ), integers(kind, minimum, maximum) AS (
        VALUES ('i32', -2147483648::numeric, 2147483647::numeric),
               ('u32', 0, 4294967295),
               ('nonzero_u16', 1, 65535),
               ('u64', 0, 18446744073709551615),
               ('nonzero_u64', 1, 18446744073709551615)
    ), nodes(value, rule, depth) AS (
        VALUES (spec, 'RunSpec'::text, 0)
        UNION ALL
        SELECT child.value, child.rule, n.depth + 1
        FROM nodes n CROSS JOIN inventory i
        CROSS JOIN LATERAL (SELECT ltrim(n.rule, '?~') AS kind, jsonb_typeof(n.value) AS tag) t
        CROSS JOIN LATERAL (
            SELECT n.value->field.name, field.rule
            FROM jsonb_each_text(i.records->t.kind) AS field(name, rule)
            WHERE t.tag = 'object'
            UNION ALL
            SELECT item.value, i.variants->t.kind->>item.name
            FROM jsonb_each(CASE WHEN t.tag = 'object' AND i.variants ? t.kind THEN n.value END)
                AS item(name, value)
            UNION ALL
            SELECT item.value, substring(t.kind FROM 3)
            FROM jsonb_array_elements(CASE WHEN t.tag = 'array' AND left(t.kind, 2) = '[]' THEN n.value END) item
            UNION ALL
            SELECT item.value, 'json'
            FROM jsonb_array_elements(CASE WHEN t.tag = 'array' AND t.kind = 'json' THEN n.value END) item
            UNION ALL
            SELECT item.value, 'json'
            FROM jsonb_each(CASE WHEN t.tag = 'object' AND t.kind = 'json' THEN n.value END) item
        ) AS child(value, rule)
        WHERE n.depth < 127
    )
    SELECT NOT EXISTS (
        SELECT FROM nodes n CROSS JOIN inventory i
        CROSS JOIN LATERAL (SELECT ltrim(n.rule, '?~') AS kind, jsonb_typeof(n.value) AS tag) t
        LEFT JOIN integers b ON b.kind = t.kind
        -- ? allows omission or null. ~ allows omission for a serde default.
        -- serde_json accepts 127 nested containers including the RunSpec at depth zero.
        WHERE (n.depth = 127 AND t.tag IN ('object', 'array')) OR (CASE
            WHEN n.value IS NULL THEN left(n.rule, 1) IN ('?', '~')
            WHEN t.tag = 'null' AND left(n.rule, 1) = '?' THEN true
            WHEN b.kind IS NOT NULL THEN
                CASE WHEN t.tag = 'number' AND n.value::text ~ '^-?[0-9]+$'
                    THEN n.value::numeric BETWEEN b.minimum AND b.maximum ELSE false END
            WHEN t.kind = 'json' THEN
                -- The float parser rounds finite values near the overflow boundary.
                -- serde_json also accepts underflow to zero.
                CASE WHEN t.tag = 'number' THEN abs(n.value::numeric) <= 1
                    OR pg_input_is_valid(n.value::text, 'double precision')
                    ELSE true END
            WHEN t.kind IN ('string', 'boolean') THEN t.tag = t.kind
            WHEN left(t.kind, 2) = '[]' THEN t.tag = 'array'
            WHEN i.records ? t.kind AND t.tag = 'object' THEN
                n.value - ARRAY(SELECT jsonb_object_keys(i.records->t.kind)) = '{}'::jsonb
            WHEN i.variants ? t.kind AND t.tag = 'object' THEN
                (SELECT count(*) = 1 FROM jsonb_object_keys(n.value))
            WHEN i.enums ? t.kind AND t.tag = 'string' THEN i.enums->t.kind @> n.value
            ELSE false
        END) IS NOT TRUE
    )
$$;
REVOKE ALL ON FUNCTION {{schema}}.service_run_spec_valid(jsonb) FROM PUBLIC;

-- Internal entry point shared by service receipts and trusted embedded hosts.
CREATE FUNCTION {{schema}}.create_service_run(
    requested jsonb, effective jsonb, fingerprint text, phase_digest text, source text, ready_at numeric
) RETURNS text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    target_tenant text := requested->>'tenant';
    target_principal text := requested->>'principal';
    target_id text := gen_random_uuid()::text;
    session_id text := requested->>'session';
    session_key text;
    next_sequence numeric := 0;
    limits jsonb;
    occupancy record;
    permit record;
    selected bigint;
    queue_key text := target_tenant || ':' || target_id;
BEGIN
    IF NULLIF(target_tenant, '') IS NULL OR target_principal IS NULL
       OR NULLIF(requested->>'request_key', '') IS NULL OR NULLIF(source, '') IS NULL
       OR requested->>'parent' IS NOT NULL
       OR (requested - 'completion') IS DISTINCT FROM (effective - 'completion') THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid service Run';
    END IF;
    IF NOT {{schema}}.service_run_spec_valid(requested)
       OR NOT {{schema}}.service_run_spec_valid(effective) THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid service Run specification';
    END IF;
    PERFORM FROM {{schema}}.budget_accounts WHERE id = requested->>'account' AND tenant = target_tenant;
    IF NOT FOUND THEN
        IF EXISTS (SELECT FROM {{schema}}.budget_accounts WHERE id = requested->>'account') THEN
            RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'invalid service account';
        END IF;
        RAISE EXCEPTION USING ERRCODE = 'RT002', MESSAGE = 'service account not found';
    END IF;
    -- A write fence also rejects stale snapshots under REPEATABLE READ.
    UPDATE {{schema}}.service_admission_gate SET singleton = true;
    SELECT capacity INTO STRICT limits FROM {{schema}}.schema_config WHERE singleton;
    SELECT count(*) AS total, count(*) FILTER (WHERE s.tenant = target_tenant) AS tenant,
           count(*) FILTER (WHERE s.tenant = target_tenant AND r.principal = target_principal) AS principal
    INTO occupancy
    FROM {{schema}}.service_runs s JOIN {{schema}}.runs r ON (r.tenant,r.id) = (s.tenant,s.run_id)
    WHERE NOT (r.state ? 'Terminal') OR r.stop IN ('"Pending"','"Unknown"')
       OR r.cleanup IN ('"Pending"','"Unknown"') OR r.settlement IN ('"Pending"','"Unknown"')
       -- A worker can yield its retry without finishing transcript cleanup.
       OR (r.state->'Terminal' ? 'Cancelled' AND r.cancel IS NOT NULL AND r.transcript_purge IS NULL
           AND r.spec->>'transcript' IN ('purge_on_failure', 'purge_on_terminal'));
    IF occupancy.total >= (limits->>'queue')::bigint
       OR occupancy.tenant >= (limits->>'tenant_queue')::bigint
       OR occupancy.principal >= (limits->>'service_principal_queue')::bigint THEN
        RAISE EXCEPTION USING ERRCODE = 'RT001', MESSAGE = 'service admission limit reached';
    END IF;
    IF session_id IS NOT NULL THEN
        session_key := octet_length(target_tenant) || ':' || target_tenant || session_id;
        INSERT INTO {{schema}}.sessions(key) VALUES (session_key) ON CONFLICT DO NOTHING;
        UPDATE {{schema}}.sessions SET sequence = sequence + 1
        WHERE key = session_key AND context_revision = (requested->>'context_revision')::numeric
        RETURNING sequence INTO next_sequence;
        IF NOT FOUND THEN
            RAISE EXCEPTION USING ERRCODE = '23505', MESSAGE = 'service session revision changed';
        END IF;
    END IF;
    INSERT INTO {{schema}}.runs (
        handle, spec, request_spec, request_fingerprint, service_root, schema, revision, sequence,
        generation, state, stop, cleanup, settlement, delivery, phase
    ) VALUES (
        jsonb_build_object('tenant', target_tenant, 'id', target_id), effective, requested,
        fingerprint, true, 1, 0, next_sequence, 0,
        '"Queued"', '"NotRequired"', '"NotRequired"', '"NotRequired"', '"None"',
        CASE WHEN phase_digest IS NOT NULL THEN jsonb_build_object('request_digest', phase_digest, 'seals', '[]'::jsonb) END
    );
    INSERT INTO {{schema}}.queue_tenants(tenant) VALUES (target_tenant) ON CONFLICT DO NOTHING;
    INSERT INTO {{schema}}.queue_entries(key, tenant, scheduling, deadline)
    VALUES (queue_key, target_tenant, effective->'scheduling',
            COALESCE((effective->>'deadline')::numeric, 18446744073709551615));
    -- Service roots share the ordinary queue's permits with embedded Runs.
    FOR permit IN SELECT * FROM (VALUES
        ('q:global', (limits->>'queue')::bigint),
        ('q:' || to_json(target_tenant)::text, (limits->>'tenant_queue')::bigint)
    ) AS scopes(name, capacity)
    LOOP
        INSERT INTO {{schema}}.capacity_slots(scope, ordinal)
        SELECT permit.name, n FROM generate_series(1, permit.capacity) n
        WHERE NOT EXISTS (SELECT FROM {{schema}}.capacity_slots WHERE scope = permit.name AND ordinal = n)
        ON CONFLICT DO NOTHING;
        IF EXISTS (SELECT FROM {{schema}}.capacity_slots
                   WHERE scope = permit.name AND ordinal > permit.capacity AND holder IS NOT NULL) THEN
            PERFORM pg_advisory_xact_lock(hashtextextended('{{schema}}:capacity:' || permit.name, 0));
            IF (SELECT count(*) FROM {{schema}}.capacity_slots WHERE scope = permit.name AND holder IS NOT NULL)
                >= permit.capacity THEN
                RAISE EXCEPTION USING ERRCODE = 'RT001', MESSAGE = 'queue permit unavailable';
            END IF;
        END IF;
        SELECT ordinal INTO selected FROM {{schema}}.capacity_slots
        WHERE scope = permit.name AND ordinal <= permit.capacity AND holder IS NULL
        ORDER BY ordinal FOR UPDATE SKIP LOCKED LIMIT 1;
        IF NOT FOUND THEN
            SELECT ordinal INTO selected FROM {{schema}}.capacity_slots
            WHERE scope = permit.name AND ordinal <= permit.capacity AND holder IS NULL
            ORDER BY ordinal FOR UPDATE LIMIT 1;
        END IF;
        IF NOT FOUND THEN
            RAISE EXCEPTION USING ERRCODE = 'RT001', MESSAGE = 'queue permit unavailable';
        END IF;
        UPDATE {{schema}}.capacity_slots SET holder = 'queue:' || queue_key
        WHERE scope = permit.name AND ordinal = selected;
    END LOOP;
    INSERT INTO {{schema}}.service_runs(tenant, run_id, source, ready_at)
    VALUES (target_tenant, target_id, source, ready_at);
    PERFORM pg_notify('runtrell_service_ready', '{{schema}}');
    RETURN target_id;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.create_service_run(jsonb, jsonb, text, text, text, numeric) FROM PUBLIC;

CREATE TABLE {{schema}}.run_erasure_requests (
    tenant text NOT NULL,
    run_id text NOT NULL,
    targets jsonb NOT NULL CHECK (jsonb_typeof(targets) = 'array'),
    PRIMARY KEY (tenant, run_id),
    FOREIGN KEY (tenant, run_id) REFERENCES {{schema}}.runs(tenant, id) ON DELETE CASCADE
);

-- Lock parents before discovering children. Child admission uses the same
-- parent lock, so a child cannot be inserted behind the traversal.
CREATE FUNCTION {{schema}}.lock_run_tree(target_tenant text, target_id text) RETURNS jsonb
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    targets jsonb := jsonb_build_array(jsonb_build_object('tenant', target_tenant, 'id', target_id));
    current_handle jsonb;
    children jsonb;
    position integer := 0;
BEGIN
    WHILE position < jsonb_array_length(targets) LOOP
        current_handle := targets->position;
        PERFORM FROM {{schema}}.runs WHERE (tenant,id) = (current_handle->>'tenant', current_handle->>'id')
        FOR NO KEY UPDATE;
        IF NOT FOUND THEN
            RAISE EXCEPTION USING ERRCODE = 'RT002', MESSAGE = 'Run not found';
        END IF;
        SELECT jsonb_agg(handle ORDER BY tenant, id) INTO children
        FROM {{schema}}.runs WHERE (parent_tenant,parent_id) = (current_handle->>'tenant', current_handle->>'id');
        targets := targets || COALESCE(children, '[]');
        position := position + 1;
    END LOOP;
    RETURN targets;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.lock_run_tree(text, text) FROM PUBLIC;

CREATE FUNCTION {{schema}}.request_run_erasure(target_tenant text, target_id text) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    targets jsonb;
BEGIN
    targets := {{schema}}.lock_run_tree(target_tenant, target_id);
    IF EXISTS (
        SELECT FROM jsonb_array_elements(targets) item
        JOIN {{schema}}.runs r ON (r.tenant,r.id) = (item->>'tenant',item->>'id')
        WHERE NOT (r.state ? 'Terminal')
    ) THEN
        RAISE EXCEPTION USING ERRCODE = 'RT003', MESSAGE = 'Run tree has unfinished Runs';
    END IF;
    INSERT INTO {{schema}}.run_erasure_requests(tenant, run_id, targets)
    VALUES (target_tenant, target_id, targets) ON CONFLICT (tenant,run_id) DO NOTHING;
    RETURN (SELECT e.targets FROM {{schema}}.run_erasure_requests e
            WHERE (e.tenant,e.run_id) = (target_tenant,target_id));
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.request_run_erasure(text, text) FROM PUBLIC;

-- Read the locked targets and only the metadata needed to stage erasure.
CREATE FUNCTION {{schema}}.lock_erasure_targets(target_tenant text, target_id text) RETURNS SETOF jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    saved jsonb;
BEGIN
    SELECT targets INTO saved FROM {{schema}}.run_erasure_requests e
    WHERE (e.tenant,e.run_id) = (target_tenant,target_id);
    IF NOT FOUND THEN
        RAISE EXCEPTION USING ERRCODE = 'RT002', MESSAGE = 'erasure request not found';
    END IF;
    IF {{schema}}.lock_run_tree(target_tenant, target_id) IS DISTINCT FROM saved THEN
        RAISE EXCEPTION USING ERRCODE = 'RT003', MESSAGE = 'Run erasure targets changed';
    END IF;
    RETURN QUERY SELECT jsonb_build_object(
          'handle', r.handle, 'erasure', r.erasure, 'terminal', r.state ? 'Terminal',
          'lease_until', r.lease_until, 'stop', r.stop, 'cleanup', r.cleanup, 'settlement', r.settlement,
          'retained_effects', (r.stop <> '"Confirmed"' OR r.cleanup <> '"Confirmed"')
              AND {{schema}}.run_has_retained_effects(r.tenant, r.id, false),
          'principal', r.principal, 'account', r.account, 'request_key', r.request_key,
          'session', r.session_id, 'parent', r.spec->'parent'
      ) FROM jsonb_array_elements(saved) WITH ORDINALITY AS items(handle, ordinal)
      JOIN {{schema}}.runs r ON (r.tenant,r.id) = (items.handle->>'tenant',items.handle->>'id')
      ORDER BY ordinal;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.lock_erasure_targets(text, text) FROM PUBLIC;

CREATE FUNCTION {{schema}}.erased_run_spec_is_scrubbed(spec jsonb)
RETURNS boolean LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT COALESCE({{schema}}.service_run_spec_valid(spec)
        AND spec - ARRAY['tenant','principal','request_key','account','session','parent'] =
        '{
            "input":"","images":[],"config_version":"","purpose":"","validator":"","validator_version":"",
            "context_revision":0,"basis_revision":0,"deadline":null,"trigger":"Api","budget":"EndAccount",
            "scheduling":{"priority":0,"weight":2},
            "continuation":{"instruction":"","max_continuations":null},
            "compaction":null,
            "completion":{"mode":"final_submission","validation_tool":null,"output_schema":null,"provider_format":false},
            "transcript":"retain","max_repeated_reads":null
        }'::jsonb, false)
$$;
REVOKE ALL ON FUNCTION {{schema}}.erased_run_spec_is_scrubbed(jsonb) FROM PUBLIC;

CREATE FUNCTION {{schema}}.stage_run_erasure(target_tenant text, target_id text, scrubbed_spec jsonb)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE {{schema}}.runs r SET erasure = 'pending', spec = scrubbed_spec,
        request_spec = scrubbed_spec, owner = NULL, state = '{"Terminal":{"Cancelled":"erased"}}',
        checkpoint = NULL, transcript_purge = NULL, phase = NULL, cancel = NULL,
        delivery = '"None"', output = NULL, receipt = NULL, completion = NULL, settlement_retry = NULL
    WHERE (r.tenant, r.id) = (target_tenant, target_id)
        AND r.erasure IS NULL AND r.state ? 'Terminal'
        AND r.stop IN ('"NotRequired"', '"Confirmed"')
        AND r.cleanup IN ('"NotRequired"', '"Confirmed"')
        AND r.settlement IN ('"NotRequired"', '"Confirmed"')
        AND ((r.stop, r.cleanup) = ('"Confirmed"', '"Confirmed"')
             OR NOT {{schema}}.run_has_retained_effects(r.tenant, r.id))
        AND {{schema}}.erased_run_spec_is_scrubbed(scrubbed_spec)
        AND (scrubbed_spec->>'tenant', scrubbed_spec->>'principal', scrubbed_spec->>'request_key',
             scrubbed_spec->>'account') = (r.spec->>'tenant', r.principal, r.request_key, r.account)
        AND NULLIF(scrubbed_spec->'parent', 'null') IS NOT DISTINCT FROM NULLIF(r.spec->'parent', 'null')
        AND NULLIF(scrubbed_spec->'session', 'null') IS NOT DISTINCT FROM NULLIF(r.spec->'session', 'null')
        AND EXISTS (SELECT FROM {{schema}}.run_erasure_requests e WHERE e.targets @> jsonb_build_array(r.handle));
    IF NOT FOUND THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'invalid Run erasure stage';
    END IF;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.stage_run_erasure(text, text, jsonb) FROM PUBLIC;

CREATE FUNCTION {{schema}}.ready_erasure_targets(target_tenant text, target_id text) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    saved jsonb;
    has_pending boolean;
    has_unstaged boolean;
BEGIN
    SELECT targets INTO saved FROM {{schema}}.run_erasure_requests e
    WHERE (e.tenant,e.run_id) = (target_tenant,target_id);
    IF NOT FOUND THEN
        RAISE EXCEPTION USING ERRCODE = 'RT002', MESSAGE = 'erasure request not found';
    END IF;
    SELECT bool_or(r.erasure = 'pending'), bool_or(r.erasure IS NULL)
    INTO has_pending, has_unstaged
    FROM jsonb_array_elements(saved) item
    JOIN {{schema}}.runs r ON (r.tenant,r.id) = (item->>'tenant',item->>'id');
    IF has_unstaged THEN
        RAISE EXCEPTION USING ERRCODE = 'RT003', MESSAGE = 'Run erasure has not been staged';
    END IF;
    RETURN CASE WHEN has_pending THEN saved END;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.ready_erasure_targets(text, text) FROM PUBLIC;

-- Keep the typed accounting counters and prices. Raw response fields and
-- provider receipt identities do not belong to an erased attempt.
CREATE FUNCTION {{schema}}.erased_usage_is_scrubbed(usage jsonb)
RETURNS boolean LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT COALESCE(
        usage - ARRAY['input','output','cached','reasoning','image_input','image_output',
                      'cached_image_input','quantities','micro_usd','model','svg_usage',
                      'price_evidence','unknown_reason','non_billable','issue','resource_expires_at_ms'] = '{}'
        AND (NOT usage ? 'svg_usage' OR (
            (usage->'svg_usage') - ARRAY['model','input','output','reasoning','total','reported',
                                       'micro_usd','price','unknown_reason'] = '{}'
            AND usage#>'{svg_usage,reported}' IS NOT DISTINCT FROM
                {{schema}}.erase_svg_reported(usage->'svg_usage')
        )), false)
$$;
REVOKE ALL ON FUNCTION {{schema}}.erased_usage_is_scrubbed(jsonb) FROM PUBLIC;

CREATE FUNCTION {{schema}}.erased_attempt_is_scrubbed(a {{schema}}.attempts)
RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT COALESCE(
        -- Removing the classified columns also makes any new column fail
        -- closed until its retention rule is part of this definition.
        to_jsonb(a) - ARRAY['id','run','tenant','run_id','request','operation_key','attempt','state',
            'result','external_id','settled','unknown_usage','retired','send_generation','send_count',
            'replay_proof_generation','created_at','finished_at','usage_observations','unsettled_result',
            'lookup_failure','recovery','body_admission','releases','approvals','superseded_by_outcome_retry',
            'accepted_external_id','control_result','usage_receipt','send_worker'] = '{}'
        AND a.settled
        AND a.request - ARRAY['key','kind','reserve','quantities','price','pricing','attempt',
                              'outcome_retry','timeout'] =
            '{"target":"","version":"","account_binding":"","recovery_proof":null,"scope":null,"recovery_until":null}'::jsonb
            || CASE WHEN a.request->>'kind' IN ('Model','Compaction') THEN '{"model_input_json":"null"}'::jsonb
                    ELSE '{"input":null}'::jsonb END
        AND a.unsettled_result IS NULL AND a.control_result IS NULL AND a.usage_receipt IS NULL
        AND a.lookup_failure IS NULL AND a.body_admission IS NULL AND a.send_worker IS NULL
        AND a.accepted_external_id IS NULL
        AND CASE
            WHEN a.result IS NULL THEN true
            WHEN a.result ? 'Applied' THEN a.result = jsonb_build_object('Applied',
                jsonb_build_object('output', NULL, 'physical_evidence', NULL, 'external_id', NULL,
                                   'usage', a.result#>'{Applied,usage}'))
                AND {{schema}}.erased_usage_is_scrubbed(a.result#>'{Applied,usage}')
            WHEN a.result ? 'Failed' THEN a.result = jsonb_build_object('Failed',
                jsonb_build_object('code', 'erased', 'physical_evidence', NULL, 'repair_hint', NULL,
                                   'retry_after', NULL,
                                   'usage', a.result#>'{Failed,usage}'))
                AND {{schema}}.erased_usage_is_scrubbed(a.result#>'{Failed,usage}')
            WHEN a.result ? 'Accepted' THEN a.result = '{"Accepted":{"external_id":""}}'
            WHEN a.result ? 'Ambiguous' THEN
                a.result - 'Ambiguous' = '{}'
                AND (a.result->'Ambiguous') - ARRAY['reason','evidence'] = '{}'
                AND a.result#>>'{Ambiguous,reason}' IN (
                    'InteractiveInputRequired','TransportAfterPossibleWrite','ResponseLost','ResponseDecode',
                    'ResponseByteLimit','ResponseIdentityUnverified','InvocationInterrupted',
                    'ReceiptCommitUnconfirmed','RecoveryUnconfirmed')
                AND (a.result#>'{Ambiguous,evidence}' IN (
                    '"ProviderDiagnosticErased"','"InvocationStarted"','"DispatchRecorded"',
                    '"ReceiptWriteAttempted"','"ReceiptObserved"')
                    OR ((a.result#>'{Ambiguous,evidence}') - 'OperationBoundary' = '{}'
                        AND (a.result#>'{Ambiguous,evidence,OperationBoundary}') - ARRAY['operation','attempt','boundary'] = '{}'
                        AND a.result#>>'{Ambiguous,evidence,OperationBoundary,operation}' = a.id
                        AND a.result#>'{Ambiguous,evidence,OperationBoundary,attempt}' = to_jsonb(a.attempt)
                        AND a.result#>>'{Ambiguous,evidence,OperationBoundary,boundary}' IN (
                            'CommitReplyLost','ReceiptUnverified','DispatchInterrupted')))
            ELSE false
        END
        AND jsonb_typeof(a.usage_observations) = 'array'
        AND NOT EXISTS (
            SELECT FROM jsonb_array_elements(a.usage_observations) u
            WHERE NOT {{schema}}.erased_usage_is_scrubbed(u)
        )
        AND (a.recovery IS NULL OR (
            a.recovery - ARRAY['price','previous','settled','amount','at'] = '{"basis":""}'
            AND {{schema}}.erased_usage_is_scrubbed(a.recovery->'previous')
            AND {{schema}}.erased_usage_is_scrubbed(a.recovery->'settled')
        ))
        AND jsonb_typeof(a.approvals) = 'array'
        AND NOT EXISTS (
            SELECT FROM jsonb_array_elements(a.approvals) AS entries(entry)
            WHERE (entry - ARRAY['request','decision','invalidated'] = '{}'
                AND (entry->'request') - ARRAY['run','operation','generation','send_count','route_index'] =
                    '{"id":"","target":"","input_digest":"","principal":"","catalog_revision":"",
                      "route":{"name":"","timeout_ms":0,"escalate_on_timeout":false},"has_next":false,"deadline":0}'
                AND entry->'decision' IN ('null','"AllowOnce"','"Deny"','{"Escalate":{"reason":""}}',
                    '"Expired"','"Disconnected"','"Cancelled"','"Superseded"')) IS NOT TRUE
        ), false)
$$;
REVOKE ALL ON FUNCTION {{schema}}.erased_attempt_is_scrubbed({{schema}}.attempts) FROM PUBLIC;

CREATE FUNCTION {{schema}}.run_erasure_copies_absent(target_tenant text, target_id text)
RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT FROM {{schema}}.runs r
        WHERE (r.tenant, r.id) = (target_tenant, target_id)
          AND to_jsonb(r) - ARRAY['handle','tenant','id','spec','request_spec','request_fingerprint',
              'service_root','principal','request_key','account','session_id','parent_tenant','parent_id',
              'schema','revision','sequence','generation','owner','owner_worker','owner_generation',
              'lease_until','state','checkpoint','phase','cancel','stop','cleanup','settlement',
              'settlement_retry','delivery','output','receipt','completion','erasure','transcript_purge'] = '{}'
          AND r.owner IS NULL
          AND r.state = '{"Terminal":{"Cancelled":"erased"}}'
          AND r.stop IN ('"NotRequired"','"Confirmed"')
          AND r.cleanup IN ('"NotRequired"','"Confirmed"')
          AND r.settlement IN ('"NotRequired"','"Confirmed"')
          AND r.delivery = '"None"'
          AND {{schema}}.erased_run_spec_is_scrubbed(r.spec)
          AND r.request_spec = r.spec
          AND r.checkpoint IS NULL AND r.phase IS NULL AND r.output IS NULL AND r.receipt IS NULL
          AND r.cancel IS NULL AND r.completion IS NULL AND r.transcript_purge IS NULL
          AND r.settlement_retry IS NULL
    ) AND NOT EXISTS (
        SELECT FROM {{schema}}.executions e WHERE (e.tenant, e.run_id) = (target_tenant, target_id)
    ) AND NOT EXISTS (
        SELECT FROM {{schema}}.attempts a
        WHERE (a.tenant, a.run_id) = (target_tenant, target_id)
          AND (NOT {{schema}}.erased_attempt_is_scrubbed(a)
               OR EXISTS (SELECT FROM {{schema}}.late_results l WHERE l.operation = a.id))
    ) AND NOT EXISTS (
        SELECT FROM {{schema}}.owner_receipts o
        WHERE (o.receipt#>>'{run,tenant}', o.receipt#>>'{run,id}') = (target_tenant, target_id)
          AND o.receipt <> {{schema}}.erase_receipt_payload(o.receipt)
    )
$$;
REVOKE ALL ON FUNCTION {{schema}}.run_erasure_copies_absent(text, text) FROM PUBLIC;

CREATE FUNCTION {{schema}}.finish_run_erasure(target_tenant text, target_id text, erased_targets jsonb)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    saved jsonb;
BEGIN
    SELECT targets INTO saved FROM {{schema}}.run_erasure_requests e
    WHERE (e.tenant,e.run_id) = (target_tenant,target_id);
    IF saved IS NULL OR saved IS DISTINCT FROM erased_targets THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'erasure targets do not match';
    END IF;
    IF {{schema}}.lock_run_tree(target_tenant, target_id) IS DISTINCT FROM saved OR EXISTS (
        SELECT FROM jsonb_array_elements(saved) item
        JOIN {{schema}}.runs r ON (r.tenant,r.id) = (item->>'tenant',item->>'id')
        WHERE r.erasure IS NULL OR NOT {{schema}}.run_erasure_copies_absent(r.tenant, r.id)
    ) THEN
        RAISE EXCEPTION USING ERRCODE = 'RT003', MESSAGE = 'Run erasure still has stored copies';
    END IF;
    UPDATE {{schema}}.runs r SET erasure = 'done'
    FROM jsonb_array_elements(saved) item
    WHERE (r.tenant,r.id) = (item->>'tenant',item->>'id') AND r.erasure = 'pending';
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.finish_run_erasure(text, text, jsonb) FROM PUBLIC;

-- Persisted evidence that requires reconciliation before inferring cleanup.
-- A usage charge by itself says nothing about reclamation. This helper uses
-- the caller's table privileges, including when called by a cancellation role.
CREATE FUNCTION {{schema}}.run_has_retained_effects(
    target_tenant text, target_id text, include_execution_inventory boolean DEFAULT true
)
RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT (include_execution_inventory AND EXISTS (
        SELECT FROM {{schema}}.executions e
        WHERE (e.tenant, e.run_id) = (target_tenant, target_id) AND NOT e.reclaimed
    )) OR EXISTS (
        SELECT FROM {{schema}}.attempts a
        WHERE (a.tenant, a.run_id) = (target_tenant, target_id)
        AND (a.accepted_external_id IS NOT NULL
            OR (a.send_count > 0 AND a.request ? 'extension')
            OR (a.send_count > 0 AND a.state = '"Unknown"'
                AND a.request->>'kind' NOT IN ('Model','Compaction'))
            OR EXISTS (
                SELECT FROM {{schema}}.late_results l
                WHERE l.operation = a.id AND NOT l.rejected
                  AND (NOT a.settled OR l.result ? 'Accepted'
                       OR l.result#>>'{Applied,usage,resource_expires_at_ms}' IS NOT NULL
                       OR l.result#>>'{Failed,usage,resource_expires_at_ms}' IS NOT NULL)
            )
            OR EXISTS (
                SELECT FROM jsonb_array_elements(
                    a.usage_observations || jsonb_build_array(
                        a.usage_receipt, a.result#>'{Applied,usage}', a.result#>'{Failed,usage}',
                        a.control_result#>'{Applied,usage}', a.control_result#>'{Failed,usage}',
                        a.unsettled_result#>'{Applied,usage}', a.unsettled_result#>'{Failed,usage}'
                    )
                ) AS observations(usage)
                WHERE usage->>'resource_expires_at_ms' IS NOT NULL
            ))
    ) OR EXISTS (
        SELECT FROM {{schema}}.slots s
        WHERE (s.tenant, s.run) = (target_tenant, target_id)
          AND (s.kind <> '"Run"' OR s.key <> 'active:' || s.tenant || ':' || s.run)
          AND NOT EXISTS (
              SELECT FROM {{schema}}.attempts a
              WHERE a.id = s.key AND (a.tenant, a.run_id) = (s.tenant, s.run)
                AND to_jsonb(a.request->>'kind') = s.kind
                AND (NOT a.settled OR s.kind = '"ChildRun"')
          )
    )
$$;

-- A restore must reconcile in-flight work and unfinished external effects.
-- Read the same persisted copies used by the erasure finalizer.
CREATE FUNCTION {{schema}}.unresolved_restore_runs()
RETURNS TABLE(tenant text, run_id text)
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT r.tenant, r.id FROM {{schema}}.runs r
    WHERE NOT (r.state ? 'Terminal')
       OR r.state->'Terminal' ? 'OutcomeUnknown'
       OR r.stop NOT IN ('"NotRequired"', '"Confirmed"')
       OR r.cleanup NOT IN ('"NotRequired"', '"Confirmed"')
       OR r.settlement NOT IN ('"NotRequired"', '"Confirmed"')
       OR r.delivery = '"Unknown"'
       OR r.delivery ? 'Accepted'
       OR ((r.stop <> '"Confirmed"' OR r.cleanup <> '"Confirmed"')
           AND {{schema}}.run_has_retained_effects(r.tenant, r.id))
       OR EXISTS (
           SELECT FROM {{schema}}.executions e
           WHERE (e.tenant, e.run_id) = (r.tenant, r.id) AND NOT e.reclaimed
       )
       OR EXISTS (
           SELECT FROM {{schema}}.attempts a
           WHERE (a.tenant, a.run_id) = (r.tenant, r.id) AND NOT a.settled
       )
       OR (r.erasure = 'done' AND NOT {{schema}}.run_erasure_copies_absent(r.tenant, r.id))
    UNION
    SELECT item->>'tenant', item->>'id'
    FROM {{schema}}.run_erasure_requests e
    CROSS JOIN LATERAL jsonb_array_elements(e.targets) item
    LEFT JOIN {{schema}}.runs r ON (r.tenant, r.id) = (item->>'tenant', item->>'id')
    WHERE r.erasure IS DISTINCT FROM 'done'
    UNION
    SELECT r.tenant, r.id FROM {{schema}}.runs r WHERE r.erasure = 'pending'
$$;
REVOKE ALL ON FUNCTION {{schema}}.unresolved_restore_runs() FROM PUBLIC;

-- Copy writers and the erasure finalizer serialize on the owning Run.
CREATE FUNCTION {{schema}}.guard_erased_run_write() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    binding jsonb;
    target_tenant text;
    target_id text;
    marker text;
BEGIN
    CASE TG_TABLE_NAME
    WHEN 'runs' THEN
        IF TG_OP = 'UPDATE' THEN
            IF OLD.erasure = 'done' THEN
                RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Run erasure is complete';
            END IF;
            IF NEW.spec->'parent' IS NOT DISTINCT FROM OLD.spec->'parent' THEN
                RETURN NEW;
            END IF;
        END IF;
        binding := NEW.spec->'parent';
    WHEN 'attempts' THEN
        IF TG_OP = 'UPDATE' AND NEW.run IS DISTINCT FROM OLD.run THEN
            RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Attempt owner is immutable';
        END IF;
        binding := NEW.run;
    WHEN 'executions' THEN
        IF TG_OP = 'UPDATE' AND NEW.owner IS DISTINCT FROM OLD.owner THEN
            RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Execution owner is immutable';
        END IF;
        binding := NEW.owner;
    WHEN 'late_results' THEN
        IF TG_OP = 'UPDATE' AND NEW.operation IS DISTINCT FROM OLD.operation THEN
            RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Late result owner is immutable';
        END IF;
        SELECT a.run INTO binding FROM {{schema}}.attempts a WHERE a.id = NEW.operation;
    WHEN 'owner_receipts' THEN
        binding := NEW.receipt->'run';
    WHEN 'slots' THEN
        IF TG_OP = 'UPDATE' AND (NEW.tenant, NEW.run) IS DISTINCT FROM (OLD.tenant, OLD.run) THEN
            RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Permit owner is immutable';
        END IF;
        target_tenant := NEW.tenant;
        target_id := NEW.run;
    WHEN 'service_runs' THEN
        IF TG_OP = 'UPDATE' AND (NEW.tenant, NEW.run_id) IS DISTINCT FROM (OLD.tenant, OLD.run_id) THEN
            RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Dispatch owner is immutable';
        END IF;
        target_tenant := NEW.tenant;
        target_id := NEW.run_id;
    WHEN 'queue_entries' THEN
        IF TG_OP = 'UPDATE' AND (NEW.tenant, NEW.key) IS DISTINCT FROM (OLD.tenant, OLD.key) THEN
            RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Queue owner is immutable';
        END IF;
        target_tenant := NEW.tenant;
        target_id := substr(NEW.key, length(NEW.tenant) + 2);
    END CASE;
    SELECT r.erasure INTO marker FROM {{schema}}.runs r
    WHERE (r.tenant, r.id) = (coalesce(target_tenant, binding->>'tenant'), coalesce(target_id, binding->>'id'))
    FOR NO KEY UPDATE;
    IF marker = 'done' OR (TG_TABLE_NAME = 'runs' AND marker = 'pending') THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Run is fenced for erasure';
    END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.guard_erased_run_write() FROM PUBLIC;

CREATE TRIGGER guard_erased_run_write BEFORE INSERT OR UPDATE ON {{schema}}.runs
FOR EACH ROW EXECUTE FUNCTION {{schema}}.guard_erased_run_write();
CREATE TRIGGER guard_erased_run_write BEFORE INSERT OR UPDATE ON {{schema}}.attempts
FOR EACH ROW EXECUTE FUNCTION {{schema}}.guard_erased_run_write();
CREATE TRIGGER guard_erased_run_write BEFORE INSERT OR UPDATE ON {{schema}}.executions
FOR EACH ROW EXECUTE FUNCTION {{schema}}.guard_erased_run_write();
CREATE TRIGGER guard_erased_run_write BEFORE INSERT OR UPDATE ON {{schema}}.late_results
FOR EACH ROW EXECUTE FUNCTION {{schema}}.guard_erased_run_write();
CREATE TRIGGER guard_erased_run_write BEFORE INSERT ON {{schema}}.owner_receipts
FOR EACH ROW EXECUTE FUNCTION {{schema}}.guard_erased_run_write();
CREATE TRIGGER guard_erased_run_write BEFORE INSERT OR UPDATE ON {{schema}}.slots
FOR EACH ROW EXECUTE FUNCTION {{schema}}.guard_erased_run_write();
CREATE TRIGGER guard_erased_run_write BEFORE INSERT OR UPDATE ON {{schema}}.service_runs
FOR EACH ROW EXECUTE FUNCTION {{schema}}.guard_erased_run_write();
CREATE TRIGGER guard_erased_run_write BEFORE INSERT OR UPDATE ON {{schema}}.queue_entries
FOR EACH ROW EXECUTE FUNCTION {{schema}}.guard_erased_run_write();

-- The worker cannot replace a stored dispatch request. These transitions
-- allow preparation, re-admission of an unsent attempt, and redaction.
CREATE FUNCTION {{schema}}.update_attempt_request(attempt_id text, revised jsonb) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    a {{schema}}.attempts%ROWTYPE;
    r {{schema}}.runs%ROWTYPE;
    body_free jsonb;
    transcript_free jsonb;
    model boolean;
    released boolean;
    metadata text[] := ARRAY['recovery_proof','recovery_until'];
    request_before jsonb;
    request_after jsonb;
BEGIN
    SELECT runs.* INTO STRICT r FROM {{schema}}.runs runs
    JOIN {{schema}}.attempts stored ON (stored.tenant, stored.run_id) = (runs.tenant, runs.id)
    WHERE stored.id = attempt_id FOR NO KEY UPDATE OF runs;
    SELECT * INTO STRICT a FROM {{schema}}.attempts WHERE id = attempt_id FOR UPDATE;
    model := a.request->>'kind' IN ('Model','Compaction');
    body_free := CASE WHEN model THEN '{"model_input_json":"null"}'::jsonb
                      ELSE '{"input":null}'::jsonb END;
    transcript_free := a.request || '{"recovery_proof":null}'::jsonb
        || CASE WHEN a.request->>'kind' = 'ChildRun' THEN '{}'::jsonb ELSE body_free END;
    released := a.settled AND coalesce(a.control_result, a.result)#>>'{Failed,usage,non_billable}' = 'WorkerReleased';
    IF r.erasure = 'pending' AND a.settled THEN
        request_before := a.request - ARRAY['extension','provider_quota_group','shared_budget_accounts']
            || body_free || '{"target":"","version":"","account_binding":"","scope":null,
                              "recovery_proof":null,"recovery_until":null}'::jsonb;
        request_after := revised;
    ELSIF r.erasure IS NULL AND revised::text = transcript_free::text
          AND ((r.state ? 'Terminal' AND r.transcript_purge IS NOT NULL)
               OR (a.settled AND (a.retired OR r.phase->'seals'->-1->'purged_at' IS NOT NULL))) THEN
        -- Terminal purging may close an unsent attempt and scrub it in the same transaction.
        request_before := transcript_free;
        request_after := revised;
    ELSIF r.erasure IS NULL AND NOT (r.state ? 'Terminal') AND r.transcript_purge IS NULL
          AND NOT a.retired AND (released OR
              (model AND a.state = '"Intent"' AND NOT a.settled AND a.send_count = 0
               AND a.send_generation IS NULL AND a.replay_proof_generation IS NULL
               AND a.result IS NULL AND a.unsettled_result IS NULL AND a.usage_observations = '[]'
               AND NOT a.unknown_usage AND a.request->'recovery_proof' = 'null')) THEN
        IF released THEN
            metadata := metadata || 'shared_budget_accounts'::text;
        END IF;
        IF released AND model AND r.spec->'budget' ? 'Shrink' THEN
            -- Re-quoting a released model may change its cap and reservation.
            metadata := metadata || ARRAY['reserve','model_input_json'];
            IF (a.request->>'model_input_json')::jsonb - 'max_output' IS DISTINCT FROM
               (revised->>'model_input_json')::jsonb - 'max_output' THEN
                RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Invalid attempt request transition';
            END IF;
        END IF;
        request_before := a.request - metadata;
        request_after := revised - metadata;
    END IF;
    IF request_before IS NULL OR request_before::text IS DISTINCT FROM request_after::text THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'Invalid attempt request transition';
    END IF;
    UPDATE {{schema}}.attempts SET request = revised WHERE id = attempt_id;
END
$$;
REVOKE ALL ON FUNCTION {{schema}}.update_attempt_request(text, jsonb) FROM PUBLIC;
