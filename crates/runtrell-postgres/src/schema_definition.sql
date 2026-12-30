-- SPDX-License-Identifier: Apache-2.0
-- Compare definitions, independent of catalog OIDs, row data, statistics and
-- host-specific grants. Keep NOT NULL in the column entry: PostgreSQL 18 also exposes
-- it as a constraint, unlike earlier releases.
WITH relations AS (
    SELECT c.*, n.nspowner
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = $1 AND ($2::text[] IS NULL OR c.relname = ANY($2))
), incoming_keys AS (
    SELECT k.* FROM pg_constraint k JOIN relations c ON c.oid = k.confrelid
    WHERE k.contype = 'f'
      AND NOT EXISTS (SELECT FROM relations source WHERE source.oid = k.conrelid)
), routines AS (
    SELECT p.*, n.nspowner
    FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
    WHERE n.nspname = $1
), column_and_expression_objects AS (
    SELECT 'pg_class'::regclass AS classid, c.oid AS objid, a.attnum::int AS objsubid
    FROM relations c JOIN pg_attribute a ON a.attrelid = c.oid
    WHERE a.attnum > 0 AND NOT a.attisdropped
    UNION ALL
    SELECT 'pg_attrdef'::regclass, d.oid, 0
    FROM relations c JOIN pg_attrdef d ON d.adrelid = c.oid
    UNION ALL
    SELECT 'pg_constraint'::regclass, k.oid, 0
    FROM relations c JOIN pg_constraint k ON k.conrelid = c.oid
    WHERE k.contype = 'c'
), definitions AS (
    SELECT jsonb_build_array('relation', c.relname, c.relkind, c.relpersistence,
        c.relowner = c.nspowner, c.relrowsecurity, c.relforcerowsecurity,
        c.relispartition, am.amname, c.reloptions) AS entry
    FROM relations c LEFT JOIN pg_am am ON am.oid = c.relam
    UNION ALL
    SELECT jsonb_build_array('column', c.relname, a.attnum, a.attname,
        format_type(a.atttypid, a.atttypmod), co.collname, ns.nspname,
        a.attnotnull, a.attidentity, a.attgenerated, pg_get_expr(d.adbin, c.oid, true))
    FROM relations c JOIN pg_attribute a ON a.attrelid = c.oid
    LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
    LEFT JOIN pg_collation co ON co.oid = a.attcollation
    LEFT JOIN pg_namespace ns ON ns.oid = co.collnamespace
    WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind NOT IN ('i', 'I')
    UNION ALL
    SELECT jsonb_build_array('constraint', c.relname, k.conname,
        pg_get_constraintdef(k.oid, true), k.convalidated, k.connoinherit)
    FROM relations c JOIN pg_constraint k ON k.conrelid = c.oid
    WHERE k.contype <> 'n'
    UNION ALL
    SELECT jsonb_build_array('index', c.relname, pg_get_indexdef(i.indexrelid),
        i.indisvalid, i.indisready, i.indislive, i.indisreplident)
    FROM relations c JOIN pg_index i ON i.indrelid = c.oid
    UNION ALL
    SELECT jsonb_build_array('rule', c.relname, pg_get_ruledef(r.oid, true), r.ev_enabled)
    FROM relations c JOIN pg_rewrite r ON r.ev_class = c.oid
    UNION ALL
    SELECT jsonb_build_array('routine', pg_get_functiondef(p.oid), p.proowner = p.nspowner)
    FROM routines p
    WHERE p.prokind <> 'a'
    UNION ALL
    SELECT jsonb_build_array('trigger', c.relname, pg_get_triggerdef(t.oid, true), t.tgenabled)
    FROM relations c JOIN pg_trigger t ON t.tgrelid = c.oid
    WHERE NOT t.tgisinternal
    UNION ALL
    -- Internal constraint triggers are described by their constraint. Their
    -- generated names contain OIDs, but disabling them is still drift.
    SELECT jsonb_build_array('internal trigger state', c.relname, t.tgenabled)
    FROM relations c JOIN pg_trigger t ON t.tgrelid = c.oid
    WHERE t.tgisinternal AND t.tgenabled <> 'O'
    UNION ALL
    SELECT jsonb_build_array('inheritance', i.inhrelid::regclass::text, i.inhparent::regclass::text)
    FROM pg_inherits i
    WHERE i.inhrelid IN (SELECT oid FROM relations) OR i.inhparent IN (SELECT oid FROM relations)
    UNION ALL
    SELECT jsonb_build_array('policy', c.relname, p.polname, p.polcmd, p.polpermissive,
        pg_get_expr(p.polqual, c.oid, true), pg_get_expr(p.polwithcheck, c.oid, true))
    FROM relations c JOIN pg_policy p ON p.polrelid = c.oid
)
SELECT ARRAY(SELECT relname::text FROM relations ORDER BY relname COLLATE "C"),
       encode(sha256(convert_to(
    jsonb_agg(entry ORDER BY entry::text COLLATE "C")::text, 'UTF8'
)), 'hex'),
       CASE
           WHEN EXISTS (SELECT FROM routines WHERE prokind = 'a')
               THEN 'postgres schema: aggregate routines are unsupported'
           -- PostgreSQL omits dependencies on pinned built-ins from pg_depend.
           -- Reject dependencies on other types and routines, including same-schema
           -- functions whose bodies can call objects outside the fingerprint.
           WHEN EXISTS (
               SELECT FROM column_and_expression_objects
               JOIN pg_depend d USING (classid, objid, objsubid)
               WHERE d.refclassid IN ('pg_type'::regclass, 'pg_proc'::regclass, 'pg_operator'::regclass)
           ) THEN 'postgres schema: user-defined column type or expression dependency'
           WHEN EXISTS (SELECT FROM incoming_keys) OR EXISTS (
               SELECT FROM routines p
               CROSS JOIN LATERAL aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) acl
               WHERE p.prosecdef AND acl.grantee = 0 AND acl.privilege_type = 'EXECUTE'
           ) THEN 'postgres schema'
       END AS rejection
FROM definitions
