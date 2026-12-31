// SPDX-License-Identifier: Apache-2.0
use crate::storage;
use runtrell::{Error, Result, digest};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;

const SCHEMA: &str = include_str!("schema.sql");

#[derive(Deserialize, Serialize)]
struct Definition {
    source: String,
    extension: String,
    host: String,
    relations: Vec<String>,
    /// The relations and routines of the runtime and service definitions,
    /// without those of the host.
    own_relations: Vec<String>,
    own_routines: Vec<String>,
    fingerprint: String,
}

const OWN_OBJECTS: &str = "
SELECT ARRAY(SELECT relname::text FROM pg_class WHERE relnamespace = n.oid),
       ARRAY(SELECT proname || '(' || pg_get_function_identity_arguments(oid) || ')'
             FROM pg_proc WHERE pronamespace = n.oid)
FROM pg_namespace n WHERE n.nspname = $1";

fn incompatible() -> Error {
    Error::Unsupported("postgres schema".into())
}

pub(super) async fn prepare(
    conn: &mut PgConnection,
    schema: &str,
    quoted: &str,
    extension_sql: &str,
    host_sql: &str,
) -> Result<bool> {
    let state: Option<(bool, bool)> = sqlx::query_as(
        "SELECT n.nspowner = (SELECT oid FROM pg_roles WHERE rolname = current_user),
                EXISTS (SELECT FROM pg_depend WHERE refclassid = 'pg_namespace'::regclass
                        AND refobjid = n.oid)
         FROM pg_namespace n WHERE n.nspname = $1",
    )
    .bind(schema)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| storage("PgStore::initialize", e))?;
    match state {
        Some((false, _)) => return Err(Error::PermissionDenied),
        Some((true, true)) => {
            verify(conn, schema, extension_sql, host_sql, "PgStore::initialize").await?;
            return Ok(false);
        }
        Some((true, false)) => {}
        None => {
            sqlx::raw_sql(&format!("CREATE SCHEMA {quoted}"))
                .execute(&mut *conn)
                .await
                .map_err(|e| storage("PgStore::initialize", e))?;
        }
    }

    install(conn, quoted, SCHEMA).await?;
    install(conn, quoted, extension_sql).await?;
    let (own_relations, own_routines): (Vec<String>, Vec<String>) = sqlx::query_as(OWN_OBJECTS)
        .bind(schema)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
    install(conn, quoted, host_sql).await?;

    // The comment is written by the schema owner in the same transaction as
    // the DDL. DML grants on schema_config do not confer permission to set it.
    let (relations, fingerprint) = catalog(conn, schema, None, "PgStore::initialize").await?;
    let definition = Definition {
        source: digest(&json!(SCHEMA)),
        extension: digest(&json!(extension_sql)),
        host: digest(&json!(host_sql)),
        relations,
        own_relations,
        own_routines,
        fingerprint,
    };
    let comment: String = sqlx::query_scalar(
        "SELECT format('COMMENT ON TABLE %I.schema_config IS %L', $1::text, $2::text)",
    )
    .bind(schema)
    .bind(serde_json::to_string(&definition).map_err(|_| Error::Storage)?)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| storage("PgStore::initialize", e))?;
    sqlx::raw_sql(&comment)
        .execute(conn)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
    Ok(true)
}

async fn install(conn: &mut PgConnection, quoted: &str, ddl: &str) -> Result<()> {
    if !ddl.is_empty() {
        sqlx::raw_sql(&ddl.replace("{{schema}}", quoted))
            .execute(conn)
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
    }
    Ok(())
}

async fn recorded(
    conn: &mut PgConnection,
    schema: &str,
    operation: &'static str,
) -> Result<Definition> {
    let config: Option<(bool, bool, Option<String>)> = sqlx::query_as(
        "SELECT has_schema_privilege(n.oid, 'USAGE'),
                has_table_privilege(c.oid, 'SELECT'),
                obj_description(c.oid, 'pg_class')
         FROM pg_namespace n JOIN pg_class c ON c.relnamespace = n.oid
         WHERE n.nspname = $1 AND c.relname = 'schema_config'",
    )
    .bind(schema)
    .fetch_optional(conn)
    .await
    .map_err(|e| storage(operation, e))?;
    let (usage, select, recorded) = config.ok_or(Error::NotFound)?;
    if !usage || !select {
        return Err(Error::PermissionDenied);
    }
    serde_json::from_str(&recorded.ok_or_else(incompatible)?).map_err(|_| incompatible())
}

/// The runtime's and service's own relations and routines, as installed.
pub(super) async fn own_objects(
    conn: &mut PgConnection,
    schema: &str,
    operation: &'static str,
) -> Result<(Vec<String>, Vec<String>)> {
    let definition = recorded(conn, schema, operation).await?;
    Ok((definition.own_relations, definition.own_routines))
}

/// Empty `extension_sql` and `host_sql` attach to the runtime of any
/// installation. Otherwise both must be what the installation recorded.
pub(super) async fn verify(
    conn: &mut PgConnection,
    schema: &str,
    extension_sql: &str,
    host_sql: &str,
    operation: &'static str,
) -> Result<()> {
    let definition = recorded(conn, schema, operation).await?;
    if definition.source != digest(&json!(SCHEMA))
        || (!(extension_sql.is_empty() && host_sql.is_empty())
            && (definition.extension != digest(&json!(extension_sql))
                || definition.host != digest(&json!(host_sql))))
    {
        return Err(incompatible());
    }
    // Inspect only installed relations and their attached objects. Independent
    // tables added after installation stay outside the definition.
    let (_, actual) = catalog(conn, schema, Some(&definition.relations), operation).await?;
    if actual != definition.fingerprint {
        return Err(incompatible());
    }
    Ok(())
}

async fn catalog(
    conn: &mut PgConnection,
    schema: &str,
    relations: Option<&[String]>,
    operation: &'static str,
) -> Result<(Vec<String>, String)> {
    let (relations, fingerprint, rejection) = sqlx::query_as::<
        _,
        (Vec<String>, String, Option<String>),
    >(include_str!("schema_definition.sql"))
    .bind(schema)
    .bind(relations)
    .fetch_one(conn)
    .await
    .map_err(|e| storage(operation, e))?;
    if let Some(reason) = rejection {
        return Err(Error::Unsupported(reason));
    }
    Ok((relations, fingerprint))
}
