-- SPDX-License-Identifier: Apache-2.0
WITH RECURSIVE reachable(oid) AS (
    SELECT oid FROM pg_catalog.pg_roles
    WHERE rolname = current_user OR pg_catalog.pg_has_role(session_user, oid, 'SET')
    UNION
    SELECT m.roleid
    FROM reachable r JOIN pg_catalog.pg_auth_members m ON m.member = r.oid
    WHERE m.admin_option OR m.set_option
), runtime AS (
    SELECT oid, nspowner FROM pg_catalog.pg_namespace WHERE nspname = $1
), protected(oid) AS (
    -- $2 names the runtime's and service's own relations. A view or rule
    -- anywhere that uses one of them reaches it with its owner's rights.
    SELECT c.oid FROM pg_catalog.pg_class c JOIN runtime n ON c.relnamespace = n.oid
    WHERE c.relname = ANY($2)
    UNION
    SELECT w.ev_class
    FROM protected p
    JOIN pg_catalog.pg_depend d ON d.refclassid = 'pg_catalog.pg_class'::regclass
        AND d.refobjid = p.oid AND d.classid = 'pg_catalog.pg_rewrite'::regclass
    JOIN pg_catalog.pg_rewrite w ON w.oid = d.objid
)
SELECT EXISTS (
    SELECT FROM reachable r
    JOIN pg_catalog.pg_roles role ON role.oid = r.oid
    CROSS JOIN runtime n
    WHERE role.rolsuper OR role.rolcreaterole OR role.rolreplication OR role.rolbypassrls
       OR pg_catalog.pg_has_role(r.oid, n.nspowner, 'USAGE')
       OR pg_catalog.has_schema_privilege(r.oid, n.oid, 'CREATE')
       OR EXISTS (
           SELECT FROM pg_catalog.pg_roles elevated
           WHERE elevated.rolname IN ('pg_execute_server_program', 'pg_read_server_files', 'pg_write_server_files')
             AND pg_catalog.pg_has_role(r.oid, elevated.oid, 'USAGE')
       )
       OR EXISTS (
           SELECT FROM pg_catalog.pg_class c
           WHERE c.relnamespace = n.oid AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
             AND pg_catalog.pg_has_role(r.oid, c.relowner, 'USAGE')
       )
       OR EXISTS (
           SELECT FROM protected p JOIN pg_catalog.pg_class c ON c.oid = p.oid
           WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
             AND (pg_catalog.has_table_privilege(r.oid, c.oid, 'DELETE, TRUNCATE, TRIGGER')
               OR pg_catalog.has_any_column_privilege(r.oid, c.oid, 'INSERT, UPDATE, REFERENCES')
               OR EXISTS (
                   SELECT FROM pg_catalog.pg_attribute a
                   WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
                     AND NOT (
                         c.relnamespace = n.oid AND (
                             c.relname IN ('schema_config', 'service_events')
                             OR (c.relname = 'runs' AND a.attname IN (
                                 'tenant', 'id', 'state', 'cancel', 'stop', 'cleanup', 'settlement', 'completion'
                             ))
                         )
                     )
                     AND pg_catalog.has_column_privilege(r.oid, c.oid, a.attnum, 'SELECT')
               ))
       )
       OR EXISTS (
           SELECT FROM pg_catalog.pg_class c
           WHERE c.relnamespace = n.oid AND c.relname = ANY($2)
             AND CASE WHEN c.relkind = 'S' THEN
                 pg_catalog.has_sequence_privilege(r.oid, c.oid, 'USAGE, UPDATE')
             ELSE false END
       )
       OR EXISTS (
           SELECT FROM pg_catalog.pg_proc p
           WHERE p.pronamespace = n.oid
             AND (pg_catalog.pg_has_role(r.oid, p.proowner, 'USAGE')
               OR (p.proname || '(' || pg_catalog.pg_get_function_identity_arguments(p.oid) || ')'
                     = ANY($3)
                 AND p.proname NOT IN ('admit_run', 'cancel_run', 'request_service_erasure',
                    'owned_service_admission', 'owned_service_result_run',
                    'service_snapshot', 'erase_svg_reported', 'erase_receipt_payload', 'immutable_owner_receipt')
                 AND pg_catalog.has_function_privilege(r.oid, p.oid, 'EXECUTE')))
       )
)
