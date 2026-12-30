// SPDX-License-Identifier: Apache-2.0
use crate::{MIGRATIONS, storage};
use runtrell::{Error, Result, digest};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;

#[derive(Deserialize, Serialize)]
struct Definition {
    source: String,
    extension: String,
    relations: Vec<String>,
    fingerprint: String,
}

fn incompatible() -> Error {
    Error::Unsupported("postgres schema".into())
}

pub(super) async fn prepare(
    conn: &mut PgConnection,
    schema: &str,
    quoted: &str,
    migrations: &[&str],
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
            verify(conn, schema, migrations, "PgStore::initialize").await?;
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

    for migration in MIGRATIONS.iter().chain(migrations) {
        sqlx::raw_sql(&migration.replace("{{schema}}", quoted))
            .execute(&mut *conn)
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
    }

    // The comment is written by the schema owner in the same transaction as
    // the DDL. DML grants on schema_config do not confer permission to set it.
    let (relations, fingerprint) = catalog(conn, schema, None, "PgStore::initialize").await?;
    let definition = Definition {
        source: digest(&json!(MIGRATIONS)),
        extension: digest(&json!(migrations)),
        relations,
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

pub(super) async fn verify(
    conn: &mut PgConnection,
    schema: &str,
    migrations: &[&str],
    operation: &'static str,
) -> Result<()> {
    let config: Option<(bool, bool, Option<String>)> = sqlx::query_as(
        "SELECT has_schema_privilege(n.oid, 'USAGE'),
                has_table_privilege(c.oid, 'SELECT'),
                obj_description(c.oid, 'pg_class')
         FROM pg_namespace n JOIN pg_class c ON c.relnamespace = n.oid
         WHERE n.nspname = $1 AND c.relname = 'schema_config'",
    )
    .bind(schema)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| storage(operation, e))?;
    let (usage, select, recorded) = config.ok_or(Error::NotFound)?;
    if !usage || !select {
        return Err(Error::PermissionDenied);
    }
    let definition: Definition =
        serde_json::from_str(&recorded.ok_or_else(incompatible)?).map_err(|_| incompatible())?;
    if definition.source != digest(&json!(MIGRATIONS))
        || (!migrations.is_empty() && definition.extension != digest(&json!(migrations)))
    {
        return Err(incompatible());
    }
    // Inspect only installed relations and their attached objects. Hosts may
    // add independent tables for their own state in the same schema.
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
    let (relations, fingerprint, public_security_definer_execute) =
        sqlx::query_as::<_, (Vec<String>, String, bool)>(include_str!("schema_definition.sql"))
            .bind(schema)
            .bind(relations)
            .fetch_one(conn)
            .await
            .map_err(|e| storage(operation, e))?;
    if public_security_definer_execute {
        return Err(incompatible());
    }
    Ok((relations, fingerprint))
}
