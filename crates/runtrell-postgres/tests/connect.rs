// SPDX-License-Identifier: Apache-2.0
//! `PgStore::connect` against real PostgreSQL: an owner role initializes the
//! runtime, then a dedicated LOGIN role with no CREATE/ALTER/ownership attaches.
#[allow(dead_code)]
mod support;
use runtrell::*;
use runtrell_postgres::PgStore;
use serde_json::Value;
use sqlx::{PgPool, postgres::PgConnectOptions};

const SNAPSHOT: &str = "SELECT jsonb_build_object(\
    'config', (SELECT jsonb_agg(to_jsonb(c)) FROM {s}.schema_config c),\
    'config_xmin', (SELECT string_agg(xmin::text, ',') FROM {s}.schema_config),\
    'slots', (SELECT md5(string_agg(scope||':'||ordinal||':'||coalesce(holder,''), ',' ORDER BY scope, ordinal)) FROM {s}.capacity_slots),\
    'slot_count', (SELECT count(*) FROM {s}.capacity_slots),\
    'slot_xmin', (SELECT max(xmin::text::bigint) FROM {s}.capacity_slots),\
    'objects', (SELECT jsonb_agg(c.relname ORDER BY c.relname) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='{n}'),\
    'columns', (SELECT count(*) FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='{n}' AND a.attnum>0 AND NOT a.attisdropped),\
    'schema_acl', (SELECT nspacl::text FROM pg_namespace WHERE nspname='{n}'))";

struct Env {
    admin: PgPool,
    options: PgConnectOptions,
    schema: String,
    /// Prefix of every role this test creates; cleanup drops them by prefix.
    role_prefix: String,
}
impl Env {
    async fn new() -> Self {
        let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
        let options: PgConnectOptions = url.parse().unwrap();
        let admin = runtrell_postgres::pool_options()
            .max_connections(4)
            .connect_with(options.clone())
            .await
            .unwrap();
        Self {
            admin,
            options,
            schema: format!("connect_{}", uuid::Uuid::new_v4().simple()),
            role_prefix: format!(
                "rt_conn_{}_",
                &uuid::Uuid::new_v4().simple().to_string()[..12]
            ),
        }
    }
    async fn sql(&self, sql: &str) {
        sqlx::query(sql).execute(&self.admin).await.unwrap();
    }
    /// Role with LOGIN only: no CREATE on the schema or database, owns nothing.
    async fn login_role(&mut self) -> (String, PgPool) {
        let name = format!(
            "{}{}",
            self.role_prefix,
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        );
        let password = uuid::Uuid::new_v4().simple().to_string();
        self.sql(&format!(
            "CREATE ROLE {name} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT PASSWORD '{password}'"
        ))
        .await;
        let pool = runtrell_postgres::pool_options()
            .max_connections(2)
            .connect_with(self.options.clone().username(&name).password(&password))
            .await
            .unwrap();
        (name, pool)
    }
    async fn snapshot(&self) -> Value {
        let sql = SNAPSHOT
            .replace("{s}", &format!("\"{}\"", self.schema))
            .replace("{n}", &self.schema);
        sqlx::query_scalar(&sql)
            .fetch_one(&self.admin)
            .await
            .unwrap()
    }
    async fn cleanup(&self) {
        let _ = sqlx::query(&format!(
            "DROP SCHEMA IF EXISTS {}_host CASCADE",
            self.schema
        ))
        .execute(&self.admin)
        .await;
        let _ = sqlx::query(&format!(
            "DROP SCHEMA IF EXISTS \"{}\" CASCADE",
            self.schema
        ))
        .execute(&self.admin)
        .await;
        let roles: Vec<String> = sqlx::query_scalar(
            "SELECT rolname::text FROM pg_roles WHERE starts_with(rolname::text, $1)",
        )
        .bind(&self.role_prefix)
        .fetch_all(&self.admin)
        .await
        .unwrap_or_default();
        for role in &roles {
            let _ = sqlx::query(&format!("DROP OWNED BY {role}"))
                .execute(&self.admin)
                .await;
            let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {role}"))
                .execute(&self.admin)
                .await;
        }
    }
}
fn capacity(queue: usize) -> Capacity {
    Capacity {
        queue,
        ..Capacity::default()
    }
}
/// Runs `body`, always removes the schema and roles, then re-raises a failure.
fn run<F, Fut>(body: F)
where
    F: FnOnce(Env) -> Fut,
    Fut: std::future::Future<Output = Env> + 'static,
{
    support::block_on(async move {
        let env = Env::new().await;
        let (admin, options, schema, role_prefix) = (
            env.admin.clone(),
            env.options.clone(),
            env.schema.clone(),
            env.role_prefix.clone(),
        );
        let local = tokio::task::LocalSet::new();
        let outcome = local.run_until(local.spawn_local(body(env))).await;
        let cleaner = Env {
            admin,
            options,
            schema,
            role_prefix,
        };
        cleaner.cleanup().await;
        outcome.unwrap();
    });
}

#[test]
fn least_privilege_role_connects_without_changing_the_runtime() {
    run(|mut env| async move {
        let _outcomes = runtrell::test_outcomes::guard();
        // Owner role initializes: creates the schema, runs DDL, seeds config and permits.
        let owner = PgStore::initialize(env.admin.clone(), &env.schema, capacity(7))
            .await
            .unwrap();
        let account = owner
            .create_account("t", Amount::new(1_000, 1_000), None)
            .await
            .unwrap();
        let run = owner
            .start(RunSpec::new("t", "existing", account, "judge"))
            .await
            .unwrap();
        // Make the seed state observable: remove one scope's permits. Initialization
        // would restore them; connecting must not.
        env.sql(&format!(
            "DELETE FROM \"{}\".capacity_slots WHERE scope='q:global'",
            env.schema
        ))
        .await;

        // The least-privilege role: LOGIN, USAGE on the schema, SELECT on schema_config
        // and runs. Nothing else - no CREATE, no ALTER, no ownership, no write.
        let (role, pool) = env.login_role().await;
        let schema = env.schema.clone();
        env.sql(&format!("GRANT USAGE ON SCHEMA \"{schema}\" TO {role}"))
            .await;
        env.sql(&format!(
            "GRANT SELECT ON \"{schema}\".schema_config, \"{schema}\".runs TO {role}"
        ))
        .await;
        let (create, owns, superuser): (bool, bool, bool) = sqlx::query_as(
            "SELECT has_schema_privilege($1, $2, 'CREATE'), \
             (SELECT nspowner = r.oid FROM pg_namespace WHERE nspname = $2), r.rolsuper \
             FROM pg_roles r WHERE r.rolname = $1",
        )
        .bind(&role)
        .bind(&schema)
        .fetch_one(&env.admin)
        .await
        .unwrap();
        assert!(!create && !owns && !superuser);
        // The role really cannot do DDL or write config/capacity itself.
        for sql in [
            format!("CREATE TABLE \"{schema}\".extra(x int)"),
            format!("ALTER TABLE \"{schema}\".runs ADD COLUMN x int"),
            format!("UPDATE \"{schema}\".schema_config SET version = version"),
            format!(
                "INSERT INTO \"{schema}\".capacity_slots(scope, ordinal) VALUES ('q:global', 1)"
            ),
            format!("DELETE FROM \"{schema}\".capacity_slots"),
        ] {
            let error = sqlx::query(&sql).execute(&pool).await.unwrap_err();
            assert_eq!(
                error.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("42501"),
                "{sql}"
            );
        }

        let before = env.snapshot().await;
        let queue_permits: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM \"{}\".capacity_slots WHERE scope='q:global'",
            env.schema
        ))
        .fetch_one(&env.admin)
        .await
        .unwrap();
        assert_eq!(
            queue_permits, 0,
            "the removed permits are the observable seed state"
        );
        assert!(before["slot_count"].as_i64().unwrap() > 0);
        let store = PgStore::connect(pool.clone(), &env.schema, capacity(7))
            .await
            .unwrap();
        assert_eq!(
            env.snapshot().await,
            before,
            "connect changed schema_config, capacity or DDL"
        );
        // The connected store reads the existing runtime (SELECT on runs is granted).
        let record = store.get(&run).await.unwrap();
        assert_eq!(record.handle, run);

        // Contrast: the explicit initializer restores the removed permits.
        PgStore::initialize(env.admin.clone(), &env.schema, capacity(7))
            .await
            .unwrap();
        assert_ne!(env.snapshot().await, before);
        env
    });
}

#[test]
fn mismatch_and_missing_runtime_are_refused_without_writes() {
    run(|mut env| async move {
        let schema = env.schema.clone();
        let (role, pool) = env.login_role().await;
        let (blind_role, blind_pool) = env.login_role().await;

        // 1. Schema does not exist: NotFound, and nothing is created.
        assert_eq!(
            PgStore::connect(pool.clone(), &schema, capacity(7))
                .await
                .err(),
            Some(Error::NotFound)
        );
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname = $1)")
                .bind(&schema)
                .fetch_one(&env.admin)
                .await
                .unwrap();
        assert!(!exists, "connect must not create the schema");

        // 2. Schema exists but was never initialized: NotFound (no schema_config).
        env.sql(&format!("CREATE SCHEMA \"{schema}\"")).await;
        env.sql(&format!("GRANT USAGE ON SCHEMA \"{schema}\" TO {role}"))
            .await;
        assert_eq!(
            PgStore::connect(pool.clone(), &schema, capacity(7))
                .await
                .err(),
            Some(Error::NotFound)
        );
        let tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname = $1",
        )
        .bind(&schema)
        .fetch_one(&env.admin)
        .await
        .unwrap();
        assert_eq!(tables, 0, "connect must not run the migration");
        env.sql(&format!("DROP SCHEMA \"{schema}\"")).await;

        // 3. Initialized runtime; every refusal below leaves the snapshot untouched.
        PgStore::initialize(env.admin.clone(), &schema, capacity(7))
            .await
            .unwrap();
        env.sql(&format!("GRANT USAGE ON SCHEMA \"{schema}\" TO {role}"))
            .await;
        env.sql(&format!(
            "GRANT SELECT ON \"{schema}\".schema_config TO {role}"
        ))
        .await;
        let baseline = env.snapshot().await;

        // Different Capacity configuration.
        assert_eq!(
            PgStore::connect(pool.clone(), &schema, capacity(9))
                .await
                .err(),
            Some(Error::Conflict)
        );
        // Invalid identifier is rejected before any SQL.
        assert!(matches!(
            PgStore::connect(pool.clone(), "pg_catalog", capacity(7))
                .await
                .err(),
            Some(Error::Invalid(_))
        ));
        // No privileges on the schema at all.
        assert_eq!(
            PgStore::connect(blind_pool.clone(), &schema, capacity(7))
                .await
                .err(),
            Some(Error::PermissionDenied)
        );
        let _ = blind_role;
        assert_eq!(env.snapshot().await, baseline);

        // 4. Another schema version (the CHECK is dropped so a mismatch can exist).
        env.sql(&format!(
            "ALTER TABLE \"{schema}\".schema_config DROP CONSTRAINT schema_config_version_check"
        ))
        .await;
        env.sql(&format!(
            "UPDATE \"{schema}\".schema_config SET version = 10"
        ))
        .await;
        let versioned = env.snapshot().await;
        assert_eq!(
            PgStore::connect(pool.clone(), &schema, capacity(7))
                .await
                .err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        assert_eq!(env.snapshot().await, versioned);
        env.sql(&format!(
            "ALTER TABLE \"{schema}\".runs RENAME COLUMN service_root TO missing_service_root"
        ))
        .await;
        let old_schema = env.snapshot().await;
        assert_eq!(
            PgStore::initialize(env.admin.clone(), &schema, capacity(7))
                .await
                .err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        assert_eq!(env.snapshot().await, old_schema);
        env.sql(&format!(
            "UPDATE \"{schema}\".schema_config SET version = 13"
        ))
        .await;

        env.sql(&format!(
            "ALTER TABLE \"{schema}\".runs RENAME COLUMN missing_service_root TO service_root"
        ))
        .await;
        env.sql(&format!(
            "ALTER TABLE \"{schema}\".schema_config ADD CONSTRAINT schema_config_version_check CHECK (version = 13)"
        ))
        .await;

        // 5. A required column is absent.
        env.sql(&format!(
            "ALTER TABLE \"{schema}\".service_runs RENAME COLUMN capacity_scopes TO missing_capacity_scopes"
        ))
        .await;
        let partial = env.snapshot().await;
        assert_eq!(
            PgStore::connect(pool.clone(), &schema, capacity(7))
                .await
                .err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        assert_eq!(env.snapshot().await, partial);
        env.sql(&format!(
            "ALTER TABLE \"{schema}\".service_runs RENAME COLUMN missing_capacity_scopes TO capacity_scopes"
        ))
        .await;

        // 6. A required table is absent.
        env.sql(&format!("DROP TABLE \"{schema}\".executions"))
            .await;
        let partial = env.snapshot().await;
        assert_eq!(
            PgStore::connect(pool.clone(), &schema, capacity(7))
                .await
                .err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        assert_eq!(env.snapshot().await, partial);

        // 7. The config row is absent in an otherwise valid installation.
        env.sql(&format!("DROP SCHEMA \"{schema}\" CASCADE")).await;
        PgStore::initialize(env.admin.clone(), &schema, capacity(7))
            .await
            .unwrap();
        env.sql(&format!("GRANT USAGE ON SCHEMA \"{schema}\" TO {role}"))
            .await;
        env.sql(&format!(
            "GRANT SELECT ON \"{schema}\".schema_config TO {role}"
        ))
        .await;
        env.sql(&format!("DELETE FROM \"{schema}\".schema_config"))
            .await;
        let empty = env.snapshot().await;
        assert_eq!(
            PgStore::connect(pool.clone(), &schema, capacity(7))
                .await
                .err(),
            Some(Error::NotFound)
        );
        assert_eq!(env.snapshot().await, empty);
        env
    });
}

#[test]
fn incompatible_runtime_startup_preserves_the_queued_run() {
    run(|env| async move {
        let schema = &env.schema;
        let store = PgStore::initialize(env.admin.clone(), schema, capacity(7))
            .await
            .unwrap();
        let mut tx = env.admin.begin().await.unwrap();
        let account = store
            .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
            .await
            .unwrap();
        let handle = store
            .start_service_in(
                &mut tx,
                RunSpec::new("tenant", "request", account, "input"),
                "source",
                1,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let queued = store.get(&handle).await.unwrap();
        drop(store);

        env.sql(&format!(
            "ALTER TABLE \"{schema}\".schema_config DROP CONSTRAINT schema_config_version_check"
        ))
        .await;
        env.sql(&format!(
            "UPDATE \"{schema}\".schema_config SET version = 10"
        ))
        .await;
        assert_eq!(
            PgStore::initialize(env.admin.clone(), schema, capacity(7))
                .await
                .err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        assert_eq!(
            PgStore::connect(env.admin.clone(), schema, capacity(7))
                .await
                .err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        env.sql(&format!(
            "UPDATE \"{schema}\".schema_config SET version = 13"
        ))
        .await;
        env.sql(&format!(
            "ALTER TABLE \"{schema}\".schema_config ADD CONSTRAINT schema_config_version_check CHECK (version = 13)"
        ))
        .await;
        let restored = PgStore::connect(env.admin.clone(), schema, capacity(7))
            .await
            .unwrap();
        assert_eq!(restored.get(&handle).await.unwrap(), queued);
        assert_eq!(
            restored
                .claim_next("worker", 2, 10)
                .await
                .unwrap()
                .unwrap()
                .run,
            handle
        );
        env
    });
}

#[test]
fn connect_requires_storage_control_columns() {
    run(|env| async move {
        PgStore::initialize(env.admin.clone(), &env.schema, capacity(7))
            .await
            .unwrap();
        for (table, column) in [
            ("runs", "transcript_purge"),
            ("attempts", "control_result"),
            ("attempts", "usage_receipt"),
        ] {
            env.sql(&format!(
                "ALTER TABLE {}.{table} RENAME COLUMN {column} TO before_migration",
                env.schema
            ))
            .await;
            assert!(
                matches!(
                    PgStore::connect(env.admin.clone(), &env.schema, capacity(7)).await,
                    Err(Error::Unsupported(_))
                ),
                "connect accepted a schema without {table}.{column}"
            );
            env.sql(&format!(
                "ALTER TABLE {}.{table} RENAME COLUMN before_migration TO {column}",
                env.schema
            ))
            .await;
        }
        PgStore::connect(env.admin.clone(), &env.schema, capacity(7))
            .await
            .unwrap();
        env
    });
}

#[test]
fn api_cancels_service_run_without_wait_column_update_privileges() {
    run(|mut env| async move {
        let settings = Capacity::default();
        let owner = PgStore::initialize(env.admin.clone(), &env.schema, settings.clone())
            .await
            .unwrap();
        let schema = format!("\"{}\"", env.schema);
        let (role, pool) = env.login_role().await;
        env.sql(&format!("GRANT USAGE ON SCHEMA {schema} TO {role}"))
            .await;
        env.sql(&format!(
            "GRANT SELECT ON ALL TABLES IN SCHEMA {schema} TO {role}"
        ))
        .await;
        env.sql(&format!(
            "GRANT UPDATE (cancel, state, revision, stop, cleanup) ON {schema}.runs TO {role}"
        ))
        .await;
        env.sql(&format!(
            "GRANT DELETE ON {schema}.queue_entries, {schema}.slots TO {role}"
        ))
        .await;
        env.sql(&format!(
            "GRANT UPDATE (holder) ON {schema}.capacity_slots TO {role}"
        ))
        .await;
        let api = PgStore::connect(pool.clone(), &env.schema, settings)
            .await
            .unwrap();
        let mut tx = env.admin.begin().await.unwrap();
        let account = owner
            .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
            .await
            .unwrap();
        let run = owner
            .start_service_in(
                &mut tx,
                RunSpec::new("tenant", "parked", account, "input"),
                "source",
                1,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        env.sql(&format!("UPDATE {schema}.service_runs SET capacity_scopes='{{\"model\":1}}', capacity_deadline=20")).await;
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT has_column_privilege($1, 'capacity_deadline', 'UPDATE')"
            )
            .bind(format!("{schema}.service_runs"))
            .fetch_one(&pool)
            .await
            .unwrap()
        );

        let signature = format!(
            "{schema}.set_service_capacity_wait(text,text,text,numeric,numeric,jsonb,numeric)"
        );
        assert!(
            !sqlx::query_scalar::<_, bool>("SELECT has_function_privilege($1, 'EXECUTE')")
                .bind(&signature)
                .fetch_one(&pool)
                .await
                .unwrap()
        );
        assert!(
            !sqlx::query_scalar::<_, bool>("SELECT has_function_privilege($1, 'EXECUTE')")
                .bind(format!("{schema}.clear_terminal_service_wait()"))
                .fetch_one(&pool)
                .await
                .unwrap()
        );

        api.cancel(&run, "requested").await.unwrap();
        assert!(matches!(
            api.get(&run).await.unwrap().state,
            RunState::Terminal(Terminal::Cancelled(_))
        ));
        assert!(sqlx::query_scalar::<_, bool>(&format!(
            "SELECT capacity_scopes IS NULL AND capacity_deadline IS NULL FROM {schema}.service_runs"
        )).fetch_one(&pool).await.unwrap());
        pool.close().await;
        env
    });
}

#[test]
fn wait_changes_require_the_current_service_claim() {
    run(|mut env| async move {
        let store = PgStore::initialize(env.admin.clone(), &env.schema, Capacity::default())
            .await
            .unwrap();
        let schema = format!("\"{}\"", env.schema);
        let (role, pool) = env.login_role().await;
        env.sql(&format!("GRANT USAGE ON SCHEMA {schema} TO {role}"))
            .await;
        env.sql(&format!(
            "GRANT EXECUTE ON FUNCTION {schema}.set_service_capacity_wait(text,text,text,numeric,numeric,jsonb,numeric) TO {role}"
        )).await;
        let mut tx = env.admin.begin().await.unwrap();
        let account = store
            .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new("tenant", "parked", account, "input");
        spec.deadline = Some(15);
        let run = store
            .start_service_in(&mut tx, spec, "source", 1)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let first = store.claim_next("first", 1, 4).await.unwrap().unwrap();

        let park = |claim: Claim, now: u64, deadline: Option<u64>| {
            let namespace = schema.clone();
            let pool = pool.clone();
            async move {
                sqlx::query(&format!(
                    "SELECT {namespace}.set_service_capacity_wait($1,$2,$3,$4::text::numeric,$5::text::numeric,$6,$7::text::numeric)"
                ))
                .bind(&claim.run.tenant).bind(&claim.run.id).bind(&claim.worker)
                .bind(claim.generation.to_string()).bind(now.to_string())
                .bind(deadline.map(|_| serde_json::json!({"model":1})))
                .bind(deadline.map(|at| at.to_string()))
                .execute(&pool).await.unwrap();
            }
        };
        let deadline = || async {
            sqlx::query_scalar::<_, Option<String>>(&format!(
                "SELECT capacity_deadline::text FROM {schema}.service_runs"
            ))
            .fetch_one(&env.admin)
            .await
            .unwrap()
        };
        park(first.clone(), 1, Some(20)).await;
        assert_eq!(deadline().await.as_deref(), Some("20"));
        park(first.clone(), 5, None).await;
        assert_eq!(deadline().await.as_deref(), Some("20"));

        let next = store.claim_next("next", 5, 20).await.unwrap().unwrap();
        assert_eq!(next.run, run);
        park(first, 5, None).await;
        let mut wrong_tenant = next.clone();
        wrong_tenant.run.tenant = "other".into();
        park(wrong_tenant, 5, None).await;
        assert_eq!(deadline().await.as_deref(), Some("20"));
        park(next.clone(), 6, Some(25)).await;
        assert_eq!(deadline().await.as_deref(), Some("25"));

        store
            .terminate(&next, Terminal::DeadlineReached, 15)
            .await
            .unwrap();
        assert_eq!(deadline().await, None);
        park(next, 16, Some(25)).await;
        assert_eq!(deadline().await, None);
        pool.close().await;
        env
    });
}

#[test]
fn schema_definition_drift_is_refused() {
    for change in [
        "DROP TRIGGER clear_terminal_service_wait ON {schema}.runs",
        "DROP TABLE {schema}.executions",
        "ALTER TABLE {schema}.runs ALTER COLUMN service_root SET DEFAULT false",
        "CREATE OR REPLACE FUNCTION {schema}.clear_terminal_service_wait()
         RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
         AS $$ BEGIN RETURN NEW; END $$",
    ] {
        run(|env| async move {
            let schema = &env.schema;
            PgStore::initialize(env.admin.clone(), schema, capacity(7))
                .await
                .unwrap();
            env.sql(&change.replace("{schema}", schema)).await;
            let before = env.snapshot().await;
            assert_eq!(
                PgStore::initialize(env.admin.clone(), schema, capacity(9))
                    .await
                    .err(),
                Some(Error::Unsupported("postgres schema".into())),
                "initialize accepted: {change}"
            );
            assert_eq!(
                PgStore::connect(env.admin.clone(), schema, capacity(7))
                    .await
                    .err(),
                Some(Error::Unsupported("postgres schema".into())),
                "connect accepted: {change}"
            );
            assert_eq!(env.snapshot().await, before);
            env
        });
    }
}

#[test]
fn initialize_refuses_untracked_column_and_expression_dependencies() {
    for definition in [
        "value {host}.positive",
        "value {host}.positive[]",
        "value int DEFAULT {host}.constant()",
        "value int CHECK (value <= {host}.constant())",
        "value int CHECK (value <= (1::{host}.positive)::int)",
    ] {
        run(|env| async move {
            let host = format!("{}_host", env.schema);
            sqlx::raw_sql(&format!(
                "CREATE SCHEMA {host};
                 CREATE DOMAIN {host}.positive AS int CHECK (VALUE > 0);
                 CREATE FUNCTION {host}.constant() RETURNS int LANGUAGE sql AS 'SELECT 1';"
            ))
            .execute(&env.admin)
            .await
            .unwrap();
            let extension = format!(
                "CREATE TABLE {{{{schema}}}}.extension_table ({})",
                definition.replace("{host}", &host)
            );
            assert_eq!(
                PgStore::initialize_with_migrations(
                    env.admin.clone(),
                    &env.schema,
                    capacity(7),
                    &[&extension],
                )
                .await
                .err(),
                Some(Error::Unsupported(
                    "postgres schema: user-defined column type or expression dependency".into()
                )),
                "{definition}"
            );
            env
        });
    }
}

#[test]
fn initialize_refuses_aggregates_with_a_schema_error() {
    run(|env| async move {
        let result = PgStore::initialize_with_migrations(
            env.admin.clone(),
            &env.schema,
            capacity(7),
            &["CREATE AGGREGATE {{schema}}.total(int) (
                   SFUNC = pg_catalog.int4pl, STYPE = int, INITCOND = '0'
               )"],
        )
        .await;
        assert_eq!(
            result.err(),
            Some(Error::Unsupported(
                "postgres schema: aggregate routines are unsupported".into()
            ))
        );
        env
    });
}

#[test]
fn initialize_refuses_inbound_foreign_keys_in_extension_ddl() {
    run(|env| async move {
        let host = format!("{}_host", env.schema);
        env.sql(&format!("CREATE SCHEMA {host}")).await;
        let extension = format!(
            "CREATE TABLE {host}.references_run (
                 tenant text, run_id text,
                 FOREIGN KEY (tenant, run_id) REFERENCES {{{{schema}}}}.runs (tenant, id)
             )"
        );
        assert_eq!(
            PgStore::initialize_with_migrations(
                env.admin.clone(),
                &env.schema,
                capacity(7),
                &[&extension],
            )
            .await
            .err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        env
    });
}

#[test]
fn schema_definition_refuses_an_inbound_foreign_key() {
    run(|env| async move {
        let schema = &env.schema;
        PgStore::initialize(env.admin.clone(), schema, capacity(7))
            .await
            .unwrap();
        let host = format!("{schema}_host");
        env.sql(&format!("CREATE SCHEMA {host}")).await;
        env.sql(&format!(
            "CREATE TABLE {host}.results (operation text, generation text, worker text, digest text)"
        ))
        .await;
        PgStore::connect(env.admin.clone(), schema, capacity(7))
            .await
            .unwrap();
        env.sql(&format!(
            "ALTER TABLE {host}.results ADD CONSTRAINT result_reference
             FOREIGN KEY (operation, generation, worker, digest)
             REFERENCES {schema}.late_results (operation, generation, worker, digest)"
        ))
        .await;
        let (initialize, connect) = tokio::join!(
            PgStore::initialize(env.admin.clone(), schema, capacity(7)),
            PgStore::connect(env.admin.clone(), schema, capacity(7)),
        );
        assert_eq!(
            initialize.err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        assert_eq!(
            connect.err(),
            Some(Error::Unsupported("postgres schema".into()))
        );
        env.sql(&format!(
            "ALTER TABLE {host}.results DROP CONSTRAINT result_reference"
        ))
        .await;
        PgStore::connect(env.admin.clone(), schema, capacity(7))
            .await
            .unwrap();
        env
    });
}

#[test]
fn schema_definition_refuses_public_security_definer_execution() {
    for routine in [
        "set_service_capacity_wait(text,text,text,numeric,numeric,jsonb,numeric)",
        "clear_terminal_service_wait()",
    ] {
        run(|mut env| async move {
            let (role, pool) = env.login_role().await;
            let schema = &env.schema;
            PgStore::initialize(env.admin.clone(), schema, capacity(7))
                .await
                .unwrap();
            env.sql(&format!("GRANT USAGE ON SCHEMA {schema} TO {role}"))
                .await;
            env.sql(&format!("GRANT SELECT ON {schema}.schema_config TO {role}"))
                .await;
            env.sql(&format!(
                "GRANT EXECUTE ON FUNCTION {schema}.{routine} TO {role}"
            ))
            .await;
            PgStore::connect(pool.clone(), schema, capacity(7))
                .await
                .unwrap();
            env.sql(&format!(
                "GRANT EXECUTE ON FUNCTION {schema}.{routine} TO PUBLIC"
            ))
            .await;
            assert_eq!(
                PgStore::connect(pool.clone(), schema, capacity(7))
                    .await
                    .err(),
                Some(Error::Unsupported("postgres schema".into())),
                "connect accepted PUBLIC execution of {routine}"
            );
            assert_eq!(
                PgStore::initialize(env.admin.clone(), schema, capacity(7))
                    .await
                    .err(),
                Some(Error::Unsupported("postgres schema".into())),
                "initialize accepted PUBLIC execution of {routine}"
            );
            pool.close().await;
            env
        });
    }
}

#[test]
fn initialize_requires_the_schema_owner_even_for_a_superuser() {
    run(|mut env| async move {
        let (role, pool) = env.login_role().await;
        let schema = &env.schema;
        env.sql(&format!("CREATE SCHEMA {schema} AUTHORIZATION {role}"))
            .await;
        assert_eq!(
            PgStore::initialize(env.admin.clone(), schema, capacity(7))
                .await
                .err(),
            Some(Error::PermissionDenied)
        );
        let tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_class WHERE relnamespace = to_regnamespace($1)",
        )
        .bind(schema)
        .fetch_one(&env.admin)
        .await
        .unwrap();
        assert_eq!(tables, 0);

        PgStore::initialize(pool.clone(), schema, capacity(7))
            .await
            .unwrap();
        assert_eq!(
            PgStore::initialize(env.admin.clone(), schema, capacity(7))
                .await
                .err(),
            Some(Error::PermissionDenied)
        );
        pool.close().await;
        env
    });
}

#[test]
fn concurrent_initializers_share_one_schema() {
    run(|env| async move {
        let (first, second) = tokio::join!(
            PgStore::initialize(env.admin.clone(), &env.schema, capacity(7)),
            PgStore::initialize(env.admin.clone(), &env.schema, capacity(7)),
        );
        first.unwrap();
        second.unwrap();
        PgStore::connect(env.admin.clone(), &env.schema, capacity(7))
            .await
            .unwrap();
        env
    });
}
