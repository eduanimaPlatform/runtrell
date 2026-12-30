-- SPDX-License-Identifier: Apache-2.0
ALTER FUNCTION {{schema}}.service_snapshot(jsonb, text, jsonb, jsonb, jsonb)
    SET search_path = pg_catalog, pg_temp;
ALTER FUNCTION {{schema}}.service_record_event() SET search_path = pg_catalog, pg_temp;
