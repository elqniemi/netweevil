//! `GET /v1/stream/routes`: barebones routes over one persistent
//! connection with fixed-size binary frames.
//!
//! The client asks for an HTTP upgrade to `netweevil-routes/1`. After the
//! `101` answer both directions carry little-endian frames (layouts in
//! `netweevil_columnar::frames`). Requests are pipelined: the client may
//! send any number before reading, and answers come back as they finish, in
//! any order, matched by `id`. Each route is the
//! `execute_barebones_route` of `POST /v1/route/barebones`.
//!
//! Back-pressure: at most `max_in_flight` requests are read ahead of their
//! written answers; beyond that the server stops reading the socket.
//! Cancellation: a cancel frame, or closing the connection, drops requests
//! that have not started.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use netweevil_columnar::frames::{
    OP_CANCEL, OP_ROUTE, REQUEST_FRAME_LEN, ROUTE_STREAM_PROTOCOL, RouteRequestFrame,
    RouteResponseFrame, STATUS_CANCELLED, STATUS_ERROR, STATUS_NO_ROUTE, STATUS_NO_SNAP, STATUS_OK,
};
use netweevil_query::{
    BarebonesGeometry, BarebonesRouteRequest, BarebonesStatus, EngineMode, PreparedRoutingEngine,
    SnapOptions,
};
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tracing::{info, warn};

use crate::error::ApiError;
use crate::state::{ApiState, resolve_profile};

const MAX_IN_FLIGHT_LIMIT: usize = 65_536;

/// Session options, fixed for the life of the connection.
#[derive(Debug, Deserialize)]
pub(crate) struct RouteStreamQuery {
    profile_id: Option<String>,
    #[serde(default)]
    engine_mode: EngineMode,
    snap_max_distance_m: Option<f64>,
    /// `none` (default), `polyline5` or `polyline6`.
    #[serde(default)]
    geometry: BarebonesGeometry,
    /// Requests read ahead of their written answers.
    max_in_flight: Option<usize>,
}

struct Session {
    engine: Arc<PreparedRoutingEngine>,
    mode: EngineMode,
    snap_max_distance_m: f64,
    geometry: BarebonesGeometry,
    closed: AtomicBool,
    /// Cancel flags of the requests that have not been answered.
    pending: Mutex<HashMap<u32, Arc<AtomicBool>>>,
}

pub(crate) async fn route_stream_handler(
    State(state): State<ApiState>,
    Query(query): Query<RouteStreamQuery>,
    mut request: Request,
) -> Result<Response, ApiError> {
    let wants_protocol = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case(ROUTE_STREAM_PROTOCOL));
    if !wants_protocol {
        return Ok((
            StatusCode::UPGRADE_REQUIRED,
            [
                (header::UPGRADE, ROUTE_STREAM_PROTOCOL),
                (header::CONNECTION, "Upgrade"),
            ],
            format!("this endpoint speaks {ROUTE_STREAM_PROTOCOL}; send an Upgrade header"),
        )
            .into_response());
    }
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), query.profile_id.as_deref())?;
    let snap_max_distance_m = query
        .snap_max_distance_m
        .unwrap_or_else(|| SnapOptions::default().max_distance_m);
    if !snap_max_distance_m.is_finite() || snap_max_distance_m < 0.0 {
        return Err(ApiError::bad_request(
            "snap_max_distance_m must be a finite non-negative value",
        ));
    }
    let workers = std::thread::available_parallelism().map_or(1, |count| count.get());
    let max_in_flight = query
        .max_in_flight
        .unwrap_or(workers * 8)
        .clamp(1, MAX_IN_FLIGHT_LIMIT);
    let session = Arc::new(Session {
        engine: Arc::clone(&profile.engine),
        mode: query.engine_mode,
        snap_max_distance_m,
        geometry: query.geometry,
        closed: AtomicBool::new(false),
        pending: Mutex::new(HashMap::new()),
    });
    let on_upgrade = request
        .extensions_mut()
        .remove::<OnUpgrade>()
        .ok_or_else(|| ApiError::bad_request("this connection cannot be upgraded"))?;
    info!(
        endpoint = "route_stream",
        profile_id = %profile.document.profile.id,
        max_in_flight,
        "session"
    );
    tokio::spawn(async move {
        match on_upgrade.await {
            Ok(upgraded) => {
                if let Err(error) = serve(TokioIo::new(upgraded), session, max_in_flight).await {
                    warn!(endpoint = "route_stream", %error, "session ended with an error");
                }
            }
            Err(error) => warn!(endpoint = "route_stream", %error, "upgrade failed"),
        }
    });
    Ok(Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, ROUTE_STREAM_PROTOCOL)
        .body(Body::empty())
        .expect("static upgrade response"))
}

/// Runs one session until the client closes its sending side and every
/// accepted request has been answered.
async fn serve<S>(io: S, session: Arc<Session>, max_in_flight: usize) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(io);
    let in_flight = Arc::new(Semaphore::new(max_in_flight));
    // A permit travels with its answer and is released once the answer is
    // written, so the channel never holds more than `max_in_flight` frames.
    let (answers, mut outbox) = mpsc::unbounded_channel::<(Vec<u8>, OwnedSemaphorePermit)>();

    let writing = tokio::spawn(async move {
        let mut buffer = Vec::with_capacity(64 * 1024);
        let mut permits = Vec::new();
        while let Some((frame, permit)) = outbox.recv().await {
            buffer.clear();
            buffer.extend_from_slice(&frame);
            permits.push(permit);
            // Answers that are already waiting share one write.
            while buffer.len() < 64 * 1024 {
                match outbox.try_recv() {
                    Ok((frame, permit)) => {
                        buffer.extend_from_slice(&frame);
                        permits.push(permit);
                    }
                    Err(_) => break,
                }
            }
            writer.write_all(&buffer).await?;
            writer.flush().await?;
            permits.clear();
        }
        writer.shutdown().await
    });

    let mut bytes = [0_u8; REQUEST_FRAME_LEN];
    let read_result = loop {
        match reader.read_exact(&mut bytes).await {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break Ok(()),
            Err(error) => break Err(error),
        }
        let frame = RouteRequestFrame::decode(&bytes);
        match frame.op {
            OP_ROUTE => {
                let Ok(permit) = Arc::clone(&in_flight).acquire_owned().await else {
                    break Ok(());
                };
                let cancelled = Arc::new(AtomicBool::new(false));
                session
                    .pending
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(frame.id, Arc::clone(&cancelled));
                let (session, answers) = (Arc::clone(&session), answers.clone());
                rayon::spawn(move || {
                    let answer = session.answer(&frame, &cancelled);
                    session
                        .pending
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .remove(&frame.id);
                    let _ = answers.send((answer, permit));
                });
            }
            OP_CANCEL => {
                if let Some(cancelled) = session
                    .pending
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(&frame.id)
                {
                    cancelled.store(true, Ordering::Relaxed);
                }
            }
            other => {
                let Ok(permit) = Arc::clone(&in_flight).acquire_owned().await else {
                    break Ok(());
                };
                let _ = answers.send((
                    RouteResponseFrame::failure(
                        frame.id,
                        STATUS_ERROR,
                        &format!("unknown frame op {other}"),
                    ),
                    permit,
                ));
            }
        }
    };
    // Requests that have not started are dropped when the read side failed;
    // after a clean end of input they are all answered.
    if read_result.is_err() {
        session.closed.store(true, Ordering::Relaxed);
    }
    drop(answers);
    let write_result = writing.await.unwrap_or(Ok(()));
    if write_result.is_err() {
        session.closed.store(true, Ordering::Relaxed);
    }
    read_result.and(write_result)
}

impl Session {
    fn answer(&self, frame: &RouteRequestFrame, cancelled: &AtomicBool) -> Vec<u8> {
        if cancelled.load(Ordering::Relaxed) || self.closed.load(Ordering::Relaxed) {
            return RouteResponseFrame::failure(frame.id, STATUS_CANCELLED, "");
        }
        let request = BarebonesRouteRequest {
            origin: [frame.origin_lon, frame.origin_lat],
            destination: [frame.destination_lon, frame.destination_lat],
            snap_max_distance_m: self.snap_max_distance_m,
            geometry: self.geometry,
        };
        let route = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.engine.execute_barebones_route(&request, self.mode)
        }));
        match route {
            Ok(Ok(route)) => {
                let status = match route.status {
                    BarebonesStatus::Ok => STATUS_OK,
                    BarebonesStatus::NoRoute => STATUS_NO_ROUTE,
                    BarebonesStatus::NoSnap => STATUS_NO_SNAP,
                };
                RouteResponseFrame {
                    id: frame.id,
                    status,
                    travel_time_s: route.travel_time_s.unwrap_or(f64::NAN),
                    distance_m: route.distance_m.unwrap_or(0),
                    generalized_cost: route.generalized_cost.unwrap_or(f64::NAN),
                    extra: route.geometry.unwrap_or_default().into_bytes(),
                }
                .encode()
            }
            Ok(Err(error)) => {
                RouteResponseFrame::failure(frame.id, STATUS_ERROR, &format!("{error:#}"))
            }
            Err(_) => {
                RouteResponseFrame::failure(frame.id, STATUS_ERROR, "routing worker panicked")
            }
        }
    }
}

#[cfg(test)]
mod tests;
