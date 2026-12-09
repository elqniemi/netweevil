//! `netweevil._netweevil`: the routing engine and its API client as a Python
//! extension module.
//!
//! A [`Session`] is either a workspace loaded into this process
//! (`netweevil_api::embed::Service`) or a connection to a running API
//! server (`netweevil_client::Client`). Both answer the same methods with
//! the same results. Every call releases the GIL while the engine or the
//! network works; bulk results are Arrow record batches ([`Table`]) or flat
//! `f64` arrays ([`Matrix`]) that NumPy views without copying.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use arrow_array::cast::AsArray;
use arrow_array::ffi_stream::FFI_ArrowArrayStream;
use arrow_array::types::{
    Float32Type, Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type,
    UInt32Type, UInt64Type,
};
use arrow_array::{Array, ArrayRef, RecordBatch, RecordBatchIterator};
use arrow_schema::ffi::FFI_ArrowSchema;
use arrow_schema::{DataType, SchemaRef};
use netweevil_api::embed::{Service, ServiceError, ServiceOptions, plan_error};
use netweevil_client::{Client, ClientError};
use netweevil_columnar::{
    MatrixMetric, MatrixTable, MatrixTableRequest, RouteTableGeometry, decode_ipc_stream,
    encode_ipc_stream, write_table_file,
};
use netweevil_query::{
    BarebonesBatchRequest, BarebonesGeometry, BarebonesRouteRequest, BarebonesStatus, EngineMode,
};
use numpy::ndarray::ArrayView2;
use numpy::{PyArray1, PyArray2, PyArrayMethods, PyReadonlyArray2, PyUntypedArrayMethods};
use pyo3::exceptions::{PyKeyError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyCapsule, PyDict, PyList};

pyo3::create_exception!(
    _netweevil,
    NetweevilError,
    pyo3::exceptions::PyException,
    "A request that the engine or the server did not answer. `status` is the HTTP status of the answer (None when there was none) and `diagnostics` the diagnostics of the API."
);
pyo3::create_exception!(
    _netweevil,
    RequestError,
    NetweevilError,
    "The request was refused: bad input, an unknown profile, a limit (HTTP 4xx)."
);
pyo3::create_exception!(
    _netweevil,
    NotReadyError,
    NetweevilError,
    "No dataset is loaded (HTTP 503)."
);
pyo3::create_exception!(
    _netweevil,
    TransportError,
    NetweevilError,
    "The server could not be reached or the connection broke."
);

/// Builds the Python exception of a failed request.
fn raise(
    py: Python<'_>,
    status: Option<u16>,
    message: &str,
    diagnostics: &serde_json::Value,
    transport: bool,
) -> PyErr {
    let error = match status {
        None if transport => TransportError::new_err(message.to_string()),
        None => NetweevilError::new_err(message.to_string()),
        Some(503) => NotReadyError::new_err(message.to_string()),
        Some(status) if (400..500).contains(&status) => RequestError::new_err(message.to_string()),
        Some(_) => NetweevilError::new_err(message.to_string()),
    };
    let value = error.value(py);
    let _ = value.setattr("status", status);
    let diagnostics = py
        .import("json")
        .and_then(|json| json.call_method1("loads", (diagnostics.to_string(),)))
        .map(Bound::unbind)
        .unwrap_or_else(|_| py.None());
    let _ = value.setattr("diagnostics", diagnostics);
    error
}

/// An error carried out of a section that runs without the GIL.
enum Failure {
    Api {
        status: Option<u16>,
        message: String,
        diagnostics: serde_json::Value,
        /// The request did not reach the server or its answer was lost.
        transport: bool,
    },
    /// A Python exception that is already set (a signal handler raised).
    Python(PyErr),
}

impl Failure {
    fn message(message: impl std::fmt::Display) -> Self {
        Self::Api {
            status: None,
            message: message.to_string(),
            diagnostics: serde_json::Value::Null,
            transport: false,
        }
    }

    fn bad_request(message: impl std::fmt::Display) -> Self {
        Self::Api {
            status: Some(400),
            message: message.to_string(),
            diagnostics: serde_json::Value::Null,
            transport: false,
        }
    }

    fn into_py(self, py: Python<'_>) -> PyErr {
        match self {
            Self::Api {
                status,
                message,
                diagnostics,
                transport,
            } => raise(py, status, &message, &diagnostics, transport),
            Self::Python(error) => error,
        }
    }
}

impl From<ServiceError> for Failure {
    fn from(error: ServiceError) -> Self {
        Self::Api {
            status: Some(error.status),
            message: error.message,
            diagnostics: error.diagnostics,
            transport: false,
        }
    }
}

impl From<ClientError> for Failure {
    fn from(error: ClientError) -> Self {
        Self::Api {
            transport: error.status.is_none(),
            status: error.status,
            message: error.message,
            diagnostics: error.diagnostics,
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::message(format!("{error:#}"))
    }
}

/// The error of a non-2xx JSON answer.
fn reply_failure(status: u16, body: &[u8]) -> Failure {
    let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            let text = String::from_utf8_lossy(body);
            if text.trim().is_empty() {
                format!("HTTP {status}")
            } else {
                text.trim().to_string()
            }
        });
    Failure::Api {
        status: Some(status),
        message,
        diagnostics: parsed
            .and_then(|mut value| value.get_mut("diagnostics").map(serde_json::Value::take))
            .unwrap_or_default(),
        transport: false,
    }
}

/// Runs pending Python signal handlers from a section without the GIL.
/// `Err` when one raised (Ctrl-C raises `KeyboardInterrupt`).
fn check_signals() -> Result<(), Failure> {
    Python::attach(|py| py.check_signals()).map_err(Failure::Python)
}

fn engine_mode(name: &str) -> PyResult<EngineMode> {
    serde_json::from_value(serde_json::Value::String(name.to_string()))
        .map_err(|_| PyValueError::new_err(format!("unknown engine mode '{name}'")))
}

fn table_geometry(name: &str) -> PyResult<RouteTableGeometry> {
    RouteTableGeometry::parse(name).map_err(|error| PyValueError::new_err(error.to_string()))
}

fn polyline_geometry(name: &str) -> PyResult<BarebonesGeometry> {
    match name {
        "none" => Ok(BarebonesGeometry::None),
        "polyline5" => Ok(BarebonesGeometry::Polyline5),
        "polyline6" => Ok(BarebonesGeometry::Polyline6),
        other => Err(PyValueError::new_err(format!(
            "geometry must be none, polyline5 or polyline6, not '{other}'"
        ))),
    }
}

/// Rows of a C-contiguous or strided `(n, N)` float64 array.
fn rows_of<const N: usize>(
    name: &str,
    array: &PyReadonlyArray2<'_, f64>,
) -> PyResult<Vec<[f64; N]>> {
    let view = array.as_array();
    if view.ncols() != N {
        return Err(PyValueError::new_err(format!(
            "{name} must have shape (n, {N}), not ({}, {})",
            view.nrows(),
            view.ncols()
        )));
    }
    Ok(match view.as_slice() {
        Some(flat) => flat.as_chunks::<N>().0.to_vec(),
        None => view
            .rows()
            .into_iter()
            .map(|row| std::array::from_fn(|index| row[index]))
            .collect(),
    })
}

enum Backend {
    Local(Service),
    Remote(Client),
}

/// A loaded workspace or a connection to an API server.
#[pyclass(frozen, module = "netweevil._netweevil")]
struct Session {
    backend: Arc<Backend>,
}

#[pymethods]
impl Session {
    /// Opens the workspace under `root` in this process. With a dataset and
    /// a default profile these are loaded; without them the saved selection
    /// of the workspace is loaded when `use_saved_selection` is set.
    #[staticmethod]
    #[pyo3(signature = (root, dataset_id=None, default_profile=None, profiles=Vec::new(), transit_feeds=Vec::new(), traffic=None, use_saved_selection=true))]
    #[allow(clippy::too_many_arguments)]
    fn open(
        py: Python<'_>,
        root: PathBuf,
        dataset_id: Option<String>,
        default_profile: Option<PathBuf>,
        profiles: Vec<PathBuf>,
        transit_feeds: Vec<String>,
        traffic: Option<String>,
        use_saved_selection: bool,
    ) -> PyResult<Self> {
        let options = ServiceOptions {
            root,
            dataset_id,
            default_profile,
            profiles,
            transit_feeds,
            traffic,
            use_saved_selection,
        };
        let service = py
            .detach(|| Service::open(&options).map_err(Failure::from))
            .map_err(|failure| failure.into_py(py))?;
        Ok(Self {
            backend: Arc::new(Backend::Local(service)),
        })
    }

    /// Connects to an API server, for example `http://127.0.0.1:8080`.
    /// Nothing is sent until the first request.
    #[staticmethod]
    #[pyo3(signature = (url, timeout_s=None))]
    fn connect(py: Python<'_>, url: &str, timeout_s: Option<f64>) -> PyResult<Self> {
        let timeout = match timeout_s {
            Some(seconds) if seconds.is_finite() && seconds > 0.0 => {
                Some(Duration::from_secs_f64(seconds))
            }
            Some(_) => return Err(PyValueError::new_err("timeout_s must be positive")),
            None => None,
        };
        let client = Client::new(url, timeout).map_err(|error| Failure::from(error).into_py(py))?;
        Ok(Self {
            backend: Arc::new(Backend::Remote(client)),
        })
    }

    /// Whether the engine runs in this process.
    #[getter]
    fn is_local(&self) -> bool {
        matches!(*self.backend, Backend::Local(_))
    }

    /// One API request: `(status, content_type, body)`, whatever the status.
    #[pyo3(signature = (method, path, body=None, content_type=None))]
    fn request<'py>(
        &self,
        py: Python<'py>,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        content_type: Option<&str>,
    ) -> PyResult<(u16, Option<String>, Bound<'py, PyBytes>)> {
        let (status, content_type, body) = py
            .detach(|| self.send(method, path, body, content_type))
            .map_err(|failure| failure.into_py(py))?;
        Ok((status, content_type, PyBytes::new(py, &body)))
    }

    /// One API request with a JSON body; the body of the answer. A status
    /// outside 2xx raises.
    #[pyo3(signature = (method, path, body=None))]
    fn call<'py>(
        &self,
        py: Python<'py>,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let body = py
            .detach(|| {
                let content_type = body.as_ref().map(|_| "application/json");
                let (status, _, body) = self.send(method, path, body, content_type)?;
                if (200..300).contains(&status) {
                    Ok(body)
                } else {
                    Err(reply_failure(status, &body))
                }
            })
            .map_err(|failure: Failure| failure.into_py(py))?;
        Ok(PyBytes::new(py, &body))
    }

    /// One route without the report: `(status, travel_time_s, distance_m,
    /// generalized_cost, geometry)`. The numbers are None unless the status
    /// is `ok`.
    #[pyo3(signature = (origin, destination, profile_id=None, engine_mode="auto", snap_max_distance_m=500.0, geometry="none"))]
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    fn route_barebones(
        &self,
        py: Python<'_>,
        origin: [f64; 2],
        destination: [f64; 2],
        profile_id: Option<&str>,
        engine_mode: &str,
        snap_max_distance_m: f64,
        geometry: &str,
    ) -> PyResult<(
        &'static str,
        Option<f64>,
        Option<u64>,
        Option<f64>,
        Option<String>,
    )> {
        let mode = self::engine_mode(engine_mode)?;
        let request = BarebonesRouteRequest {
            origin,
            destination,
            snap_max_distance_m,
            geometry: polyline_geometry(geometry)?,
        };
        let route = py
            .detach(|| match &*self.backend {
                Backend::Local(service) => {
                    let (engine, _) = service.engine(profile_id)?;
                    engine
                        .execute_barebones_route(&request, mode)
                        .map_err(|error| Failure::from(plan_error(error)))
                }
                Backend::Remote(client) => {
                    let body = serde_json::json!({
                        "profile_id": profile_id,
                        "engine_mode": mode,
                        "request": request,
                    });
                    let reply = client.request(
                        "POST",
                        "/v1/route/barebones",
                        Some("application/json"),
                        body.to_string().as_bytes(),
                    )?;
                    if !(200..300).contains(&reply.status) {
                        return Err(reply_failure(reply.status, &reply.body));
                    }
                    serde_json::from_slice(&reply.body).map_err(Failure::message)
                }
            })
            .map_err(|failure| failure.into_py(py))?;
        let status = match route.status {
            BarebonesStatus::Ok => "ok",
            BarebonesStatus::NoRoute => "no_route",
            BarebonesStatus::NoSnap => "no_snap",
        };
        Ok((
            status,
            route.travel_time_s,
            route.distance_m,
            route.generalized_cost,
            route.geometry,
        ))
    }

    /// Routes for an `(n, 4)` array of `[origin_lon, origin_lat,
    /// destination_lon, destination_lat]` rows, as a table with one row per
    /// pair in input order.
    #[pyo3(signature = (pairs, profile_id=None, engine_mode="auto", snap_max_distance_m=500.0, geometry="none", block_size=None))]
    #[allow(clippy::too_many_arguments)]
    fn routes(
        &self,
        py: Python<'_>,
        pairs: PyReadonlyArray2<'_, f64>,
        profile_id: Option<&str>,
        engine_mode: &str,
        snap_max_distance_m: f64,
        geometry: &str,
        block_size: Option<usize>,
    ) -> PyResult<Table> {
        let pairs = rows_of::<4>("pairs", &pairs)?;
        let mode = self::engine_mode(engine_mode)?;
        let geometry = table_geometry(geometry)?;
        let (schema, batches) = py
            .detach(|| match &*self.backend {
                Backend::Local(service) => {
                    let request = BarebonesBatchRequest {
                        pairs,
                        snap_max_distance_m,
                        geometry: geometry.engine_geometry(),
                    };
                    let (mut plan, schema) =
                        service.routes(profile_id, mode, request, geometry, block_size)?;
                    let mut batches = Vec::new();
                    while let Some(batch) = plan.next_batch() {
                        batches.push(batch.map_err(plan_error)?);
                        check_signals()?;
                    }
                    Ok((schema, batches))
                }
                Backend::Remote(client) => {
                    let mut interrupted = None;
                    let result = client.routes(
                        profile_id,
                        mode,
                        &pairs,
                        snap_max_distance_m,
                        geometry,
                        block_size,
                        |_, _| match check_signals() {
                            Ok(()) => true,
                            Err(failure) => {
                                interrupted = Some(failure);
                                false
                            }
                        },
                    );
                    match (interrupted, result) {
                        (Some(failure), _) => Err(failure),
                        (None, result) => Ok(result?),
                    }
                }
            })
            .map_err(|failure: Failure| failure.into_py(py))?;
        Ok(Table::new(schema, batches))
    }

    /// The many-to-many matrix between `(n, 2)` arrays of `[lon, lat]`
    /// points. `cost_model` is the JSON of a cost model, or None.
    #[pyo3(signature = (origins, destinations, metrics=None, profile_id=None, snap_max_distance_m=500.0, cost_model=None, block_size=None))]
    #[allow(clippy::too_many_arguments)]
    fn matrix(
        &self,
        py: Python<'_>,
        origins: PyReadonlyArray2<'_, f64>,
        destinations: PyReadonlyArray2<'_, f64>,
        metrics: Option<Vec<String>>,
        profile_id: Option<&str>,
        snap_max_distance_m: f64,
        cost_model: Option<&str>,
        block_size: Option<usize>,
    ) -> PyResult<Matrix> {
        let mut request = MatrixTableRequest::new(
            rows_of::<2>("origins", &origins)?,
            rows_of::<2>("destinations", &destinations)?,
        );
        request.snap_max_distance_m = snap_max_distance_m;
        if let Some(metrics) = metrics {
            request.metrics = metrics
                .iter()
                .map(|name| {
                    MatrixMetric::from_name(name)
                        .ok_or_else(|| PyValueError::new_err(format!("unknown metric '{name}'")))
                })
                .collect::<PyResult<_>>()?;
        }
        if let Some(cost_model) = cost_model {
            request.cost_model = Some(serde_json::from_str(cost_model).map_err(|error| {
                PyValueError::new_err(format!("cost_model is not a cost model: {error}"))
            })?);
        }
        let table = py
            .detach(|| match &*self.backend {
                Backend::Local(service) => {
                    let (mut plan, _, _) = service.matrix(profile_id, request, block_size)?;
                    let mut table = MatrixTable::empty(
                        plan.origin_count(),
                        plan.destination_count(),
                        plan.metrics(),
                    );
                    while let Some(block) = plan.next_block() {
                        table.set_block(&block.map_err(plan_error)?)?;
                        check_signals()?;
                    }
                    Ok(table)
                }
                Backend::Remote(client) => {
                    let mut interrupted = None;
                    let result =
                        client.matrix(
                            profile_id,
                            &request,
                            block_size,
                            |_, _| match check_signals() {
                                Ok(()) => true,
                                Err(failure) => {
                                    interrupted = Some(failure);
                                    false
                                }
                            },
                        );
                    match (interrupted, result) {
                        (Some(failure), _) => Err(failure),
                        (None, result) => Ok(result?),
                    }
                }
            })
            .map_err(|failure: Failure| failure.into_py(py))?;
        Ok(Matrix { table })
    }

    /// A table endpoint that takes a JSON body. `kind` is `od`,
    /// `service-area`, `accessibility` or `snap`.
    fn table(&self, py: Python<'_>, kind: &str, body: Vec<u8>) -> PyResult<Table> {
        let (schema, batches) = py
            .detach(|| match &*self.backend {
                Backend::Local(service) => Ok(match kind {
                    "od" => service.od_table(&body)?,
                    "service-area" => service.service_area_table(&body)?,
                    "accessibility" => service.accessibility_table(&body)?,
                    "snap" => service.snap_table(&body)?,
                    other => return Err(unknown_table(other)),
                }),
                Backend::Remote(client) => {
                    if !matches!(kind, "od" | "service-area" | "accessibility" | "snap") {
                        return Err(unknown_table(kind));
                    }
                    Ok(client.table(&format!("/v1/arrow/{kind}"), &body)?)
                }
            })
            .map_err(|failure: Failure| failure.into_py(py))?;
        Ok(Table::new(schema, batches))
    }
}

fn unknown_table(kind: &str) -> Failure {
    Failure::bad_request(format!(
        "unknown table '{kind}'; use od, service-area, accessibility or snap"
    ))
}

impl Session {
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        content_type: Option<&str>,
    ) -> Result<(u16, Option<String>, Vec<u8>), Failure> {
        match &*self.backend {
            Backend::Local(service) => {
                let reply =
                    service.request(method, path, content_type, body.unwrap_or_default())?;
                Ok((reply.status, reply.content_type, reply.body))
            }
            Backend::Remote(client) => {
                let reply =
                    client.request(method, path, content_type, body.as_deref().unwrap_or(&[]))?;
                Ok((reply.status, reply.content_type, reply.body))
            }
        }
    }
}

/// Arrow record batches with one schema. Exports the Arrow PyCapsule
/// interface, so `pyarrow.table(t)`, `polars.from_arrow(t)` and
/// `geopandas.GeoDataFrame.from_arrow(t)` take it without copying.
#[pyclass(frozen, module = "netweevil._netweevil")]
struct Table {
    schema: SchemaRef,
    batches: Vec<RecordBatch>,
}

impl Table {
    fn new(schema: SchemaRef, batches: Vec<RecordBatch>) -> Self {
        Self { schema, batches }
    }

    /// The index of column `name` when it is dictionary-encoded.
    fn dictionary_index(&self, name: &str) -> PyResult<Option<usize>> {
        let index = self
            .schema
            .index_of(name)
            .map_err(|_| PyKeyError::new_err(name.to_string()))?;
        Ok(matches!(
            self.schema.field(index).data_type(),
            DataType::Dictionary(_, _)
        )
        .then_some(index))
    }

    fn column_array(&self, name: &str) -> PyResult<ArrayRef> {
        let index = self
            .schema
            .index_of(name)
            .map_err(|_| PyKeyError::new_err(name.to_string()))?;
        let arrays: Vec<&dyn Array> = self
            .batches
            .iter()
            .map(|batch| batch.column(index).as_ref())
            .collect();
        if arrays.is_empty() {
            return Ok(arrow_array::new_empty_array(
                self.schema.field(index).data_type(),
            ));
        }
        arrow_select::concat::concat(&arrays)
            .map_err(|error| PyValueError::new_err(error.to_string()))
    }
}

/// A primitive Arrow array as a NumPy array of the same type. Floats hold
/// NaN where the array is null; integers with nulls become float64.
macro_rules! primitive_to_numpy {
    ($py:expr, $array:expr, $($arrow:ty),+) => {{
        let array: &ArrayRef = $array;
        $(
            if let Some(values) = array.as_primitive_opt::<$arrow>() {
                return Ok(if values.null_count() == 0 {
                    PyArray1::from_slice($py, values.values()).into_any()
                } else {
                    let floats: Vec<f64> = values
                        .iter()
                        .map(|value| value.map_or(f64::NAN, |value| value as f64))
                        .collect();
                    PyArray1::from_vec($py, floats).into_any()
                });
            }
        )+
    }};
}

fn array_to_python<'py>(py: Python<'py>, array: &ArrayRef) -> PyResult<Bound<'py, PyAny>> {
    primitive_to_numpy!(
        py,
        array,
        Float64Type,
        Float32Type,
        Int8Type,
        Int16Type,
        Int32Type,
        Int64Type,
        UInt8Type,
        UInt16Type,
        UInt32Type,
        UInt64Type
    );
    match array.data_type() {
        DataType::Boolean => {
            let values: Vec<bool> = array
                .as_boolean()
                .iter()
                .map(|value| value.unwrap_or(false))
                .collect();
            Ok(PyArray1::from_vec(py, values).into_any())
        }
        DataType::Utf8 => Ok(PyList::new(py, array.as_string::<i32>().iter())?.into_any()),
        DataType::LargeUtf8 => Ok(PyList::new(py, array.as_string::<i64>().iter())?.into_any()),
        DataType::Binary => Ok(PyList::new(
            py,
            array
                .as_binary::<i32>()
                .iter()
                .map(|value| value.map(|bytes| PyBytes::new(py, bytes))),
        )?
        .into_any()),
        DataType::LargeBinary => Ok(PyList::new(
            py,
            array
                .as_binary::<i64>()
                .iter()
                .map(|value| value.map(|bytes| PyBytes::new(py, bytes))),
        )?
        .into_any()),
        DataType::FixedSizeList(_, width) => {
            let list = array.as_fixed_size_list();
            let values = list
                .values()
                .as_primitive_opt::<Float64Type>()
                .ok_or_else(|| PyTypeError::new_err("unsupported list value type"))?;
            let flat = PyArray1::from_slice(py, values.values());
            Ok(flat.reshape([list.len(), *width as usize])?.into_any())
        }
        other => Err(PyTypeError::new_err(format!(
            "column type {other} has no NumPy form; read the table with pyarrow"
        ))),
    }
}

#[pymethods]
impl Table {
    /// Reads an Arrow IPC stream.
    #[staticmethod]
    fn from_ipc(py: Python<'_>, data: &[u8]) -> PyResult<Self> {
        let (schema, batches) =
            decode_ipc_stream(data).map_err(|error| Failure::from(error).into_py(py))?;
        Ok(Self::new(schema, batches))
    }

    #[getter]
    fn num_rows(&self) -> usize {
        self.batches.iter().map(RecordBatch::num_rows).sum()
    }

    #[getter]
    fn num_columns(&self) -> usize {
        self.schema.fields().len()
    }

    #[getter]
    fn column_names(&self) -> Vec<String> {
        self.schema
            .fields()
            .iter()
            .map(|field| field.name().clone())
            .collect()
    }

    /// The key-value metadata of the schema.
    #[getter]
    fn metadata<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let metadata = PyDict::new(py);
        for (key, value) in self.schema.metadata() {
            metadata.set_item(key, value)?;
        }
        Ok(metadata)
    }

    fn __len__(&self) -> usize {
        self.num_rows()
    }

    fn __repr__(&self) -> String {
        format!(
            "<netweevil.Table {} rows: {}>",
            self.num_rows(),
            self.column_names().join(", ")
        )
    }

    /// One column. Numbers come as a NumPy array (NaN where null), status
    /// columns as int8 codes into `labels(name)` (-1 where null), strings
    /// and WKB as a list, fixed-size lists as a 2-D array.
    fn column<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
        if let Some(index) = self.dictionary_index(name)? {
            // Every batch carries the same labels in the same order, so the
            // codes are joined as they are; concatenating the arrays would
            // renumber them.
            let mut codes = Vec::with_capacity(self.num_rows());
            for batch in &self.batches {
                let keys = batch
                    .column(index)
                    .as_dictionary_opt::<Int8Type>()
                    .ok_or_else(|| PyTypeError::new_err("unsupported dictionary key type"))?
                    .keys();
                codes.extend(keys.iter().map(|key| key.unwrap_or(-1)));
            }
            return Ok(PyArray1::from_vec(py, codes).into_any());
        }
        array_to_python(py, &self.column_array(name)?)
    }

    /// The labels of a dictionary-encoded column, by code.
    fn labels(&self, name: &str) -> PyResult<Vec<Option<String>>> {
        let index = self
            .dictionary_index(name)?
            .ok_or_else(|| PyTypeError::new_err(format!("column '{name}' is not a dictionary")))?;
        let Some(batch) = self.batches.first() else {
            return Ok(Vec::new());
        };
        let dictionary = batch
            .column(index)
            .as_dictionary_opt::<Int8Type>()
            .ok_or_else(|| PyTypeError::new_err("unsupported dictionary key type"))?;
        let values = dictionary
            .values()
            .as_string_opt::<i32>()
            .ok_or_else(|| PyTypeError::new_err("dictionary values are not strings"))?;
        Ok(values
            .iter()
            .map(|value| value.map(str::to_string))
            .collect())
    }

    /// The table as an Arrow IPC stream.
    fn to_ipc<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let bytes = py
            .detach(|| encode_ipc_stream(&self.schema, &self.batches).map_err(Failure::from))
            .map_err(|failure| failure.into_py(py))?;
        Ok(PyBytes::new(py, &bytes))
    }

    /// Writes the table; the format follows the extension: `.parquet`,
    /// `.csv`, or `.arrow`/`.arrows` (IPC stream).
    fn write(&self, py: Python<'_>, path: PathBuf) -> PyResult<()> {
        py.detach(|| write_table_file(&path, &self.schema, &self.batches).map_err(Failure::from))
            .map_err(|failure| failure.into_py(py))
    }

    fn __arrow_c_schema__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyCapsule>> {
        let schema = FFI_ArrowSchema::try_from(self.schema.as_ref())
            .map_err(|error| PyValueError::new_err(error.to_string()))?;
        PyCapsule::new_with_value(py, schema, c"arrow_schema")
    }

    #[pyo3(signature = (requested_schema=None))]
    fn __arrow_c_stream__<'py>(
        &self,
        py: Python<'py>,
        requested_schema: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyCapsule>> {
        // The protocol allows ignoring a requested schema.
        let _ = requested_schema;
        let reader = RecordBatchIterator::new(
            self.batches.clone().into_iter().map(Ok),
            Arc::clone(&self.schema),
        );
        let stream = FFI_ArrowArrayStream::new(Box::new(reader));
        PyCapsule::new_with_value(py, stream, c"arrow_array_stream")
    }
}

/// A dense matrix: one row-major `rows x columns` float64 array per metric,
/// infinite where a pair has no path.
#[pyclass(frozen, module = "netweevil._netweevil")]
struct Matrix {
    table: MatrixTable,
}

impl Matrix {
    fn block_rows(&self) -> usize {
        (4_000_000 / self.table.columns.max(1)).max(1)
    }

    fn batches(&self, layout: &str) -> Result<(SchemaRef, Vec<RecordBatch>), Failure> {
        Ok(match layout {
            "dense" => self.table.batches(self.block_rows())?,
            "long" => self.table.long_batches(self.block_rows())?,
            other => {
                return Err(Failure::bad_request(format!(
                    "layout must be dense or long, not '{other}'"
                )));
            }
        })
    }
}

#[pymethods]
impl Matrix {
    /// `(origins, destinations)`.
    #[getter]
    fn shape(&self) -> (usize, usize) {
        (self.table.rows, self.table.columns)
    }

    #[getter]
    fn metrics(&self) -> Vec<&'static str> {
        self.table
            .metrics()
            .into_iter()
            .map(MatrixMetric::name)
            .collect()
    }

    fn __repr__(&self) -> String {
        format!(
            "<netweevil.Matrix {}x{}: {}>",
            self.table.rows,
            self.table.columns,
            self.metrics().join(", ")
        )
    }

    /// The values of one metric as a read-only `(origins, destinations)`
    /// float64 array. The array is a view of this matrix, not a copy.
    fn values<'py>(slf: Bound<'py, Self>, metric: &str) -> PyResult<Bound<'py, PyArray2<f64>>> {
        let this = slf.get();
        let values = MatrixMetric::from_name(metric)
            .and_then(|metric| this.table.values(metric))
            .ok_or_else(|| PyKeyError::new_err(metric.to_string()))?;
        let view = ArrayView2::from_shape((this.table.rows, this.table.columns), values)
            .map_err(|error| PyValueError::new_err(error.to_string()))?;
        // SAFETY: the array borrows the values of `slf`, which the array
        // keeps alive as its base object; the class is frozen and the array
        // is made read-only, so nothing writes the values while it lives.
        let array = unsafe { PyArray2::borrow_from_array(&view, slf.clone().into_any()) };
        unsafe {
            (*array.as_array_ptr()).fields.flags &= !numpy::npyffi::NPY_ARRAY_WRITEABLE;
        }
        Ok(array)
    }

    /// The matrix as a table. `dense` has one row per origin and a
    /// fixed-size list column per metric; `long` has one row per pair.
    #[pyo3(signature = (layout="dense"))]
    fn to_table(&self, py: Python<'_>, layout: &str) -> PyResult<Table> {
        let (schema, batches) = py
            .detach(|| self.batches(layout))
            .map_err(|failure| failure.into_py(py))?;
        Ok(Table::new(schema, batches))
    }

    /// Writes the matrix as `.parquet`, `.csv` or `.arrow`. CSV is always
    /// written in the long layout.
    #[pyo3(signature = (path, layout="dense"))]
    fn write(&self, py: Python<'_>, path: PathBuf, layout: &str) -> PyResult<()> {
        let is_csv = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"));
        py.detach(|| {
            let (schema, batches) = self.batches(if is_csv { "long" } else { layout })?;
            write_table_file(&path, &schema, &batches).map_err(Failure::from)
        })
        .map_err(|failure| failure.into_py(py))
    }
}

/// Solves a vehicle routing problem. `problem` and `options` are the JSON
/// of a `VrpProblem` and of `SolveOptions`; the answer is the JSON of the
/// solution.
#[pyfunction]
#[pyo3(signature = (problem, options=None))]
fn vrp_solve(py: Python<'_>, problem: &str, options: Option<&str>) -> PyResult<String> {
    let problem: netweevil_vrp::VrpProblem = serde_json::from_str(problem)
        .map_err(|error| PyValueError::new_err(format!("not a VRP problem: {error}")))?;
    let options: netweevil_vrp::SolveOptions = serde_json::from_str(options.unwrap_or("{}"))
        .map_err(|error| PyValueError::new_err(format!("not VRP solve options: {error}")))?;
    py.detach(|| {
        let solution = netweevil_vrp::solve(&problem, &options)
            .map_err(|error| Failure::bad_request(format!("{error:#}")))?;
        serde_json::to_string(&solution).map_err(Failure::message)
    })
    .map_err(|failure| failure.into_py(py))
}

/// Parses a CVRPLIB (VRPLIB) or Solomon instance into the JSON of a
/// `VrpProblem`. `rounding` is `exact`, `nearest`, `truncate_one_decimal`
/// or `three_decimals`.
#[pyfunction]
#[pyo3(signature = (text, rounding="exact"))]
fn vrp_parse_instance(py: Python<'_>, text: &str, rounding: &str) -> PyResult<String> {
    use netweevil_vrp::io::Rounding;
    let rounding = match rounding {
        "exact" => Rounding::Exact,
        "nearest" => Rounding::Nearest,
        "truncate_one_decimal" => Rounding::TruncateOneDecimal,
        "three_decimals" => Rounding::ThreeDecimals,
        other => {
            return Err(PyValueError::new_err(format!("unknown rounding '{other}'")));
        }
    };
    py.detach(|| {
        let instance = netweevil_vrp::io::parse_instance(text, rounding)
            .map_err(|error| Failure::bad_request(format!("{error:#}")))?;
        serde_json::to_string(&instance.problem).map_err(Failure::message)
    })
    .map_err(|failure| failure.into_py(py))
}

#[pymodule(gil_used = false)]
fn _netweevil(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    module.add_class::<Session>()?;
    module.add_class::<Table>()?;
    module.add_class::<Matrix>()?;
    module.add_function(wrap_pyfunction!(vrp_solve, module)?)?;
    module.add_function(wrap_pyfunction!(vrp_parse_instance, module)?)?;
    module.add("NetweevilError", py.get_type::<NetweevilError>())?;
    module.add("RequestError", py.get_type::<RequestError>())?;
    module.add("NotReadyError", py.get_type::<NotReadyError>())?;
    module.add("TransportError", py.get_type::<TransportError>())?;
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
