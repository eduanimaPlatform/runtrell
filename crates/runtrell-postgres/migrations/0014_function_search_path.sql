-- SPDX-License-Identifier: Apache-2.0
ALTER FUNCTION {{schema}}.erase_svg_reported(jsonb) SET search_path = pg_catalog, pg_temp;
ALTER FUNCTION {{schema}}.erase_receipt_payload(jsonb) SET search_path = pg_catalog, pg_temp;
ALTER FUNCTION {{schema}}.immutable_owner_receipt() SET search_path = pg_catalog, pg_temp;
