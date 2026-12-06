// SPDX-License-Identifier: Apache-2.0
use runtrell::Error;
use std::{error::Error as StdError, io::ErrorKind};

/// Record a storage failure without exposing an error's message or its inputs.
/// `operation` must be a static adapter operation name, never a caller value.
/// The generated correlation ID identifies this diagnostic event. Hosts that
/// need request-wide correlation supply a safe field on the active tracing span.
pub fn storage_error<E: StdError + 'static>(operation: &'static str, error: E) -> Error {
    let error = &error as &dyn StdError;
    let sqlx = error.downcast_ref::<sqlx::Error>();
    let (class, state) = if let Some(sqlx) = sqlx {
        classify_sqlx(sqlx)
    } else if error.is::<serde_json::Error>() {
        ("serialization", None)
    } else {
        ("conversion", None)
    };
    let sqlstate = state.unwrap_or_default();
    let correlation_id = uuid::Uuid::new_v4();
    tracing::error!(target: "runtrell_postgres::storage", operation, sqlstate, class, %correlation_id, "storage failure");
    if is_transient(sqlx, &sqlstate) {
        Error::TransientStorage
    } else {
        Error::Storage
    }
}

fn is_transient(error: Option<&sqlx::Error>, sqlstate: &str) -> bool {
    match error {
        Some(sqlx::Error::Database(_)) => matches!(
            sqlstate,
            "08000"
                | "08001"
                | "08003"
                | "08006"
                | "40001"
                | "40P01"
                | "55P03"
                | "57P01"
                | "57P02"
                | "57P03"
        ),
        Some(sqlx::Error::PoolTimedOut) => true,
        Some(sqlx::Error::Io(error)) => matches!(
            error.kind(),
            ErrorKind::BrokenPipe
                | ErrorKind::ConnectionAborted
                | ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionReset
                | ErrorKind::NetworkUnreachable
                | ErrorKind::NotConnected
                | ErrorKind::TimedOut
                | ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

fn classify_sqlx(error: &sqlx::Error) -> (&'static str, Option<String>) {
    match error {
        sqlx::Error::Database(db) => {
            let state = db.code();
            let state = state.as_deref().filter(|s| {
                s.len() == 5
                    && s.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            });
            let class = match state.map(|s| &s[..2]) {
                Some("23") => "constraint",
                Some("22") => "data_exception",
                Some("40") => "transaction",
                Some("08") => "connection",
                _ => "database",
            };
            (class, state.map(str::to_owned))
        }
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => ("pool", None),
        sqlx::Error::Configuration(_) => ("configuration", None),
        sqlx::Error::Io(_) | sqlx::Error::Tls(_) => ("connection", None),
        sqlx::Error::Decode(_) | sqlx::Error::ColumnDecode { .. } => ("decode", None),
        _ => ("database", None),
    }
}
