// SPDX-License-Identifier: Apache-2.0
use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use futures_util::StreamExt;
use http::StatusCode;
use prost::Message;
use std::convert::Infallible;
use tonic::{Code, Request, Response as GrpcResponse, Status};
use wire::execution_service_server::{ExecutionService, ExecutionServiceServer};

impl Failure {
    fn grpc(self) -> Status {
        let code = match self.kind {
            Kind::Invalid => Code::InvalidArgument,
            Kind::Unauthenticated => Code::Unauthenticated,
            Kind::Denied => Code::PermissionDenied,
            Kind::NotFound => Code::NotFound,
            Kind::Conflict => Code::AlreadyExists,
            Kind::Pending | Kind::Cursor => Code::FailedPrecondition,
            Kind::Full | Kind::StorageByteLimit => Code::ResourceExhausted,
            Kind::Unavailable => Code::Unavailable,
            Kind::StorageFailure => Code::Internal,
        };
        let detail = self.detail();
        let mut status = Status::new(code, detail.reason.clone());
        status.metadata_mut().insert_bin(
            "runtrell-error-bin",
            tonic::metadata::MetadataValue::from_bytes(&detail.encode_to_vec()),
        );
        status
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let code = match self.kind {
            Kind::Invalid => StatusCode::BAD_REQUEST,
            Kind::Unauthenticated => StatusCode::UNAUTHORIZED,
            Kind::Denied => StatusCode::FORBIDDEN,
            Kind::NotFound => StatusCode::NOT_FOUND,
            Kind::Conflict | Kind::Pending | Kind::Cursor => StatusCode::CONFLICT,
            Kind::Full => StatusCode::TOO_MANY_REQUESTS,
            Kind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            Kind::StorageFailure => StatusCode::INTERNAL_SERVER_ERROR,
            Kind::StorageByteLimit => StatusCode::INSUFFICIENT_STORAGE,
        };
        let detail = self.detail();
        let retry = detail.retry_after.is_some();
        let mut response = (code, Json(detail)).into_response();
        if retry {
            response.headers_mut().insert(
                http::header::RETRY_AFTER,
                http::HeaderValue::from_static("1"),
            );
        }
        response
    }
}

impl<P: Policy> Service<P> {
    pub fn grpc(self) -> ExecutionServiceServer<Self> {
        ExecutionServiceServer::new(self).max_decoding_message_size(MAX_SUBMIT_ENVELOPE_BYTES)
    }

    pub fn http(self) -> Router {
        Router::new()
            .route(
                "/v1/runs",
                post(submit::<P>).layer(DefaultBodyLimit::max(MAX_SUBMIT_ENVELOPE_BYTES)),
            )
            .route("/v1/runs/{id}", get(status::<P>).post(cancel::<P>))
            .route("/v1/runs/{id}/result", get(result::<P>))
            .route("/v1/runs/{id}/events", get(watch::<P>))
            .with_state(self)
    }
}

#[tonic::async_trait]
impl<P: Policy> ExecutionService for Service<P> {
    async fn submit(
        &self,
        request: Request<SubmitRequest>,
    ) -> Result<GrpcResponse<RunRef>, Status> {
        let (metadata, _, message) = request.into_parts();
        self.submit(&metadata.into_headers(), message)
            .await
            .map(GrpcResponse::new)
            .map_err(Failure::grpc)
    }

    async fn get_status(
        &self,
        request: Request<RunRef>,
    ) -> Result<GrpcResponse<RunStatus>, Status> {
        let (metadata, _, message) = request.into_parts();
        self.status(&metadata.into_headers(), message)
            .await
            .map(GrpcResponse::new)
            .map_err(Failure::grpc)
    }

    async fn cancel(&self, request: Request<RunRef>) -> Result<GrpcResponse<RunStatus>, Status> {
        let (metadata, _, message) = request.into_parts();
        self.cancel(&metadata.into_headers(), message)
            .await
            .map(GrpcResponse::new)
            .map_err(Failure::grpc)
    }

    async fn get_result(
        &self,
        request: Request<RunRef>,
    ) -> Result<GrpcResponse<RunResult>, Status> {
        let (metadata, _, message) = request.into_parts();
        self.result(&metadata.into_headers(), message)
            .await
            .map(GrpcResponse::new)
            .map_err(Failure::grpc)
    }

    type WatchStream = Pin<Box<dyn Stream<Item = Result<RunEvent, Status>> + Send>>;

    async fn watch(
        &self,
        request: Request<WatchRequest>,
    ) -> Result<GrpcResponse<Self::WatchStream>, Status> {
        let (metadata, _, message) = request.into_parts();
        let stream = self
            .watch(metadata.into_headers(), message)
            .await
            .map_err(Failure::grpc)?;
        Ok(GrpcResponse::new(Box::pin(
            stream.map(|event| event.map_err(Failure::grpc)),
        )))
    }
}

async fn submit<P: Policy>(
    State(service): State<Service<P>>,
    headers: HeaderMap,
    body: Result<Json<SubmitRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<RunRef>), Failure> {
    let Json(body) = body.map_err(|_| Kind::Invalid)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(service.submit(&headers, body).await?),
    ))
}

async fn status<P: Policy>(
    State(service): State<Service<P>>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<RunStatus>, Failure> {
    service.status(&headers, RunRef { run_id }).await.map(Json)
}

async fn cancel<P: Policy>(
    State(service): State<Service<P>>,
    Path(action): Path<String>,
    headers: HeaderMap,
) -> Result<Json<RunStatus>, Failure> {
    let run_id = action.strip_suffix(":cancel").ok_or(Kind::NotFound)?.into();
    service.cancel(&headers, RunRef { run_id }).await.map(Json)
}

async fn result<P: Policy>(
    State(service): State<Service<P>>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<RunResult>, Failure> {
    service.result(&headers, RunRef { run_id }).await.map(Json)
}

async fn watch<P: Policy>(
    State(service): State<Service<P>>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Failure> {
    let after_sequence = headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .ok()
                .filter(|value| {
                    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
                })
                .and_then(|value| value.parse().ok())
                .ok_or(Kind::Invalid)
        })
        .transpose()?
        .unwrap_or_default();
    let mut source = service
        .watch(
            headers,
            WatchRequest {
                run_id,
                after_sequence,
            },
        )
        .await?;
    let stream = async_stream::stream! {
        while let Some(item) = source.next().await {
            let (event, terminal) = match item {
                Ok(event) => (Event::default().id(event.sequence.to_string()).json_data(event), false),
                Err(error) => (Event::default().event("error").json_data(error.detail()), true),
            };
            match event {
                Ok(event) => yield Ok::<_, Infallible>(event),
                Err(_) => break,
            }
            if terminal {
                break;
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn storage_failure_status_and_retry_hint_follow_error_class() {
        for (failure, transient) in [
            (Failure::from(sqlx::Error::PoolClosed), false),
            (Failure::from(runtrell::Error::Storage), false),
            (Failure::from(sqlx::Error::PoolTimedOut), true),
            (Failure::from(runtrell::Error::TransientStorage), true),
        ] {
            let (grpc_code, http_status, reason) = if transient {
                (
                    Code::Unavailable,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "store_unavailable",
                )
            } else {
                (
                    Code::Internal,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "storage_failure",
                )
            };
            let grpc = failure.clone().grpc();
            assert_eq!(grpc.code(), grpc_code);
            let detail = ErrorDetail::decode(
                grpc.metadata()
                    .get_bin("runtrell-error-bin")
                    .unwrap()
                    .to_bytes()
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(detail.reason, reason);
            assert_eq!(
                detail.retry_after,
                transient.then_some(RetryDuration {
                    seconds: 1,
                    nanos: 0
                })
            );

            let http = failure.into_response();
            assert_eq!(http.status(), http_status);
            assert_eq!(
                http.headers().get(http::header::RETRY_AFTER),
                transient.then_some(&http::HeaderValue::from_static("1"))
            );
            let body = axum::body::to_bytes(http.into_body(), 4096).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<ErrorDetail>(&body).unwrap(),
                detail
            );
        }
    }
}
