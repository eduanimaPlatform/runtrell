// SPDX-License-Identifier: Apache-2.0
//! Trusted host DDL installed in one definition with the runtime and the service.
use super::{admission_pool, grant_admission};
use runtrell::{Capacity, Error};
use runtrell_postgres::PgStore;
use runtrell_service::{Kind, Store};
use sqlx::PgPool;

const HOST: &str = "
CREATE TABLE {{schema}}.host_notes (
    tenant text NOT NULL,
    run_id text NOT NULL,
    body text NOT NULL,
    FOREIGN KEY (tenant, run_id) REFERENCES {{schema}}.runs (tenant, id)
);
CREATE FUNCTION {{schema}}.host_touch() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER host_touch BEFORE UPDATE ON {{schema}}.runs
    FOR EACH ROW EXECUTE FUNCTION {{schema}}.host_touch();
";

const PUBLIC_DEFINER: &str = "
CREATE FUNCTION {{schema}}.host_definer() RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS 'SELECT';
";

async fn pool() -> PgPool {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL")
        .expect("use the disposable PostgreSQL test runner");
    runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap()
}

async fn execute(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sql).execute(pool).await.unwrap();
}

async fn refused(pool: &PgPool, schema: &str, host: &str) {
    let capacity = Capacity::default;
    assert_eq!(
        Store::verify_schema(pool.clone(), schema, host).await,
        Err(Error::Unsupported("postgres schema".into()))
    );
    for failure in [
        Store::initialize_with_schema(pool.clone(), schema, capacity(), host)
            .await
            .err(),
        Store::connect_with_schema(pool.clone(), schema, capacity(), host)
            .await
            .err(),
        Store::connect_trusted_with_schema(pool.clone(), schema, capacity(), host)
            .await
            .err(),
    ] {
        assert!(failure.is_some(), "accepted {schema}");
    }
}

#[tokio::test]
async fn host_ddl_is_part_of_the_installed_definition() {
    let pool = pool().await;
    let schema = "host_definition";
    let capacity = Capacity::default;
    Store::initialize_with_schema(pool.clone(), schema, capacity(), HOST)
        .await
        .unwrap();

    // Reopening with the same host DDL succeeds; a runtime-only process attaches too.
    Store::initialize_with_schema(pool.clone(), schema, capacity(), HOST)
        .await
        .unwrap();
    Store::connect_trusted_with_schema(pool.clone(), schema, capacity(), HOST)
        .await
        .unwrap();
    Store::verify_schema(pool.clone(), schema, HOST)
        .await
        .unwrap();
    PgStore::connect(pool.clone(), schema, capacity())
        .await
        .unwrap();

    // Another host DDL, and none at all, are different definitions.
    refused(&pool, schema, &format!("{HOST}\n-- another revision")).await;
    refused(&pool, schema, "").await;
    assert!(
        Store::initialize(pool.clone(), schema, capacity())
            .await
            .is_err()
    );
    assert!(
        Store::connect(pool.clone(), schema, capacity())
            .await
            .is_err()
    );

    // Drift of host objects.
    for (apply, revert) in [
        (
            "ALTER TABLE host_definition.host_notes ADD COLUMN extra text",
            "ALTER TABLE host_definition.host_notes DROP COLUMN extra",
        ),
        (
            "ALTER TABLE host_definition.runs DISABLE TRIGGER host_touch",
            "ALTER TABLE host_definition.runs ENABLE TRIGGER host_touch",
        ),
    ] {
        execute(&pool, apply).await;
        assert!(
            Store::verify_schema(pool.clone(), schema, HOST)
                .await
                .is_err(),
            "{apply}"
        );
        assert!(
            PgStore::connect(pool.clone(), schema, capacity())
                .await
                .is_err(),
            "{apply}"
        );
        execute(&pool, revert).await;
        Store::verify_schema(pool.clone(), schema, HOST)
            .await
            .unwrap();
    }
    execute(&pool, "DROP SCHEMA host_definition CASCADE").await;

    Store::initialize_with_schema(pool.clone(), schema, capacity(), HOST)
        .await
        .unwrap();
    execute(&pool, &PUBLIC_DEFINER.replace("{{schema}}", schema)).await;
    refused(&pool, schema, HOST).await;
    execute(&pool, "DROP SCHEMA host_definition CASCADE").await;
}

#[tokio::test]
async fn public_definer_host_function_is_not_installed() {
    let pool = pool().await;
    let schema = "host_public_definer";
    let failure =
        Store::initialize_with_schema(pool.clone(), schema, Capacity::default(), PUBLIC_DEFINER)
            .await
            .unwrap_err();
    assert!(matches!(failure.kind, Kind::Unavailable));
    let exists: bool = sqlx::query_scalar("SELECT to_regnamespace($1) IS NOT NULL")
        .bind(schema)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!exists, "a refused installation must roll back");
}

#[tokio::test]
async fn admission_check_protects_runtime_objects_and_leaves_host_objects_to_the_host() {
    let pool = pool().await;
    let schema = "host_admission";
    let host = "
CREATE TABLE {{schema}}.host_notes (body text);
CREATE TABLE {{schema}}.host_log (body text);
CREATE SEQUENCE {{schema}}.host_counter;
CREATE FUNCTION {{schema}}.host_read() RETURNS bigint LANGUAGE sql
    SET search_path = pg_catalog AS 'SELECT 1::bigint';
CREATE VIEW {{schema}}.host_runs AS SELECT * FROM {{schema}}.runs;
CREATE VIEW {{schema}}.host_runs_again AS SELECT * FROM {{schema}}.host_runs;
CREATE RULE host_log_cancel AS ON INSERT TO {{schema}}.host_log
    DO ALSO UPDATE {{schema}}.runs SET cancel = NEW.body;
";
    let capacity = Capacity::default;
    Store::initialize_with_schema(pool.clone(), schema, capacity(), host)
        .await
        .unwrap();
    execute(&pool, "CREATE ROLE host_reception LOGIN").await;
    grant_admission(&pool, schema, "host_reception").await;
    let login = admission_pool(&pool, "host_reception").await;
    let open = || Store::connect_with_schema(login.clone(), schema, capacity(), host);
    execute(
        &pool,
        "GRANT SELECT, INSERT, UPDATE, DELETE, TRUNCATE ON host_admission.host_notes TO host_reception;
         GRANT USAGE ON SEQUENCE host_admission.host_counter TO host_reception;
         GRANT SELECT ON host_admission.host_runs TO host_reception",
    )
    .await;
    open().await.unwrap_or_else(|error| panic!("{error:?}"));

    for (privilege, object) in [
        ("INSERT", "TABLE host_admission.sessions"),
        ("UPDATE (cancel)", "TABLE host_admission.runs"),
        ("DELETE", "TABLE host_admission.service_events"),
        (
            "USAGE",
            "SEQUENCE host_admission.queue_entries_position_seq",
        ),
        (
            "EXECUTE",
            "FUNCTION host_admission.lock_run_tree(text, text)",
        ),
        // Views and rules over a runtime table write it with their owner's rights.
        ("UPDATE", "TABLE host_admission.host_runs"),
        ("DELETE", "TABLE host_admission.host_runs_again"),
        ("INSERT", "TABLE host_admission.host_log"),
        ("CREATE", "SCHEMA host_admission"),
    ] {
        execute(
            &pool,
            &format!("GRANT {privilege} ON {object} TO host_reception"),
        )
        .await;
        assert!(
            matches!(open().await.err(), Some(failure) if matches!(failure.kind, Kind::Denied)),
            "{privilege} ON {object}"
        );
        // A host that trusts this process with runtime writes opens it anyway.
        Store::connect_trusted_with_schema(login.clone(), schema, capacity(), host)
            .await
            .unwrap_or_else(|error| panic!("{privilege} ON {object}: {error:?}"));
        execute(
            &pool,
            &format!("REVOKE {privilege} ON {object} FROM host_reception"),
        )
        .await;
        open().await.unwrap_or_else(|error| panic!("{error:?}"));
    }
    // The host keeps no right to own anything in the schema.
    execute(
        &pool,
        "ALTER TABLE host_admission.host_notes OWNER TO host_reception",
    )
    .await;
    assert!(open().await.is_err());
    login.close().await;
    execute(
        &pool,
        "DROP SCHEMA host_admission CASCADE; DROP OWNED BY host_reception; DROP ROLE host_reception",
    )
    .await;
}

#[tokio::test]
async fn refused_check_leaves_no_open_transaction() {
    let observer = pool().await;
    let schema = "host_refused_check";
    Store::initialize_with_schema(observer.clone(), schema, Capacity::default(), HOST)
        .await
        .unwrap();

    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").unwrap();
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let refused_pool = runtrell_postgres::pool_options()
        .connect_with(options.application_name(schema))
        .await
        .unwrap();
    assert!(
        Store::verify_schema(refused_pool.clone(), schema, "")
            .await
            .is_err()
    );
    assert!(
        Store::connect_with_schema(refused_pool.clone(), schema, Capacity::default(), "")
            .await
            .is_err()
    );
    assert!(
        Store::initialize_with_schema(refused_pool.clone(), schema, Capacity::default(), "")
            .await
            .is_err()
    );
    // Observe from another runtime while this one is blocked, so nothing can
    // finish the refused transactions after the calls have returned.
    let open = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE application_name = $1 AND state <> 'idle'",
                )
                .bind(schema)
                .fetch_one(&pool().await)
                .await
                .unwrap()
            })
    })
    .join()
    .unwrap();
    assert_eq!(open, 0);
}
