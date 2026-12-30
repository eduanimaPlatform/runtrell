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
           WHERE c.relnamespace = n.oid AND c.relname IN ('runs', 'service_events', 'service_admissions')
             AND (pg_catalog.pg_has_role(r.oid, c.relowner, 'USAGE')
               OR pg_catalog.has_table_privilege(r.oid, c.oid, 'DELETE, TRUNCATE, TRIGGER')
               OR (c.relname <> 'service_admissions' AND pg_catalog.has_any_column_privilege(r.oid, c.oid, 'INSERT'))
               OR EXISTS (
                   SELECT FROM pg_catalog.pg_attribute a
                   WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
                     -- PostgreSQL requires UPDATE on one column for SELECT FOR UPDATE.
                     -- The generated Run ID cannot be assigned a value.
                     AND (c.relname <> 'runs' OR a.attname <> 'id' OR a.attgenerated = '')
                     AND pg_catalog.has_column_privilege(r.oid, c.oid, a.attnum, 'UPDATE')
               )
             )
       )
       OR EXISTS (
           SELECT FROM pg_catalog.pg_proc p
           WHERE p.pronamespace = n.oid AND p.prosecdef
             AND (pg_catalog.pg_has_role(r.oid, p.proowner, 'USAGE')
               OR (p.proname NOT IN ('admit_run', 'cancel_run', 'erase_run')
                 AND pg_catalog.has_function_privilege(r.oid, p.oid, 'EXECUTE')))
       )
)
