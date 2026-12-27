-- SPDX-License-Identifier: Apache-2.0
CREATE OR REPLACE FUNCTION {{schema}}.service_snapshot(
    state jsonb, cancel text, stop jsonb, cleanup jsonb, settlement jsonb
) RETURNS jsonb LANGUAGE sql IMMUTABLE AS $$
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
