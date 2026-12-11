//! OpenTelemetry logs, metrics, and traces initialization from standard
//! `OTEL_EXPORTER_OTLP_*` environment variables paired with `tracing` structured
//! logging and an optional loopback Prometheus scrape listener.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use metrics::{
    Counter, CounterFn, Gauge, GaugeFn, Histogram, HistogramFn, Key, KeyName, Metadata, Recorder,
    SharedString, Unit,
};
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusRecorder};
use opentelemetry::KeyValue;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_otlp::{
    LogExporter, MetricExporter, SpanExporter, WithExportConfig, WithHttpConfig, WithTonicConfig,
};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{LogBatch, LogExporter as SdkLogExporterTrait, SdkLoggerProvider};
use opentelemetry_sdk::metrics::data::ResourceMetrics;
use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider, Temporality};
use opentelemetry_sdk::trace::{SdkTracerProvider, SpanData, SpanExporter as SdkSpanExporterTrait};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Default loopback port for the optional Prometheus `/metrics` scrape endpoint.
pub const DEFAULT_METRICS_PORT: u16 = 9090;

/// Per-export network timeout ensuring a dead collector cannot stall flushing.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);

/// Wall-clock budget for explicit telemetry shutdown flushing.
pub const OTEL_SHUTDOWN_BUDGET: Duration = Duration::from_secs(5);

/// Output destination for the local `tracing_subscriber::fmt` layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogOutput {
    /// Emit structured JSON logs to `stderr` (safe for MCP stdio servers).
    #[default]
    Stderr,
    /// Emit structured JSON logs to `stdout`.
    Stdout,
    /// Disable local fmt output (useful when another layer handles stdout/stderr).
    None,
}

/// Wire protocol selected via `OTEL_EXPORTER_OTLP_PROTOCOL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OtelProtocol {
    /// OTLP/gRPC via `tonic` (`grpc`, default per OTel specification).
    #[default]
    Grpc,
    /// OTLP/HTTP protobuf via async `reqwest` (`http/protobuf`).
    HttpProtobuf,
}

impl OtelProtocol {
    /// Parses `OTEL_EXPORTER_OTLP_PROTOCOL`, defaulting unknown or unset values to `Grpc`.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("http/protobuf") => Self::HttpProtobuf,
            _ => Self::Grpc,
        }
    }
}

/// Parsed OpenTelemetry configuration sourced from standard `OTEL_*` environment variables.
#[derive(Clone)]
pub struct OtelConfig {
    /// `OTEL_EXPORTER_OTLP_ENDPOINT` (base OTLP endpoint).
    pub endpoint: Option<String>,
    /// `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` signal-specific override.
    pub traces_endpoint: Option<String>,
    /// `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` signal-specific override.
    pub logs_endpoint: Option<String>,
    /// `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` signal-specific override.
    pub metrics_endpoint: Option<String>,
    /// True when any signal-specific `OTEL_EXPORTER_OTLP_*_ENDPOINT` env var is non-empty.
    pub has_signal_endpoint: bool,
    /// `OTEL_EXPORTER_OTLP_PROTOCOL`.
    pub protocol: OtelProtocol,
    /// `OTEL_EXPORTER_OTLP_HEADERS` (redacted from `Debug` output).
    pub headers: HashMap<String, String>,
    /// `OTEL_SERVICE_NAME` or fallback service identifier.
    pub service_name: String,
    /// `OTEL_RESOURCE_ATTRIBUTES`.
    pub resource_attributes: Vec<(String, String)>,
}

impl std::fmt::Debug for OtelConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OtelConfig")
            .field("endpoint", &self.endpoint)
            .field("traces_endpoint", &self.traces_endpoint)
            .field("logs_endpoint", &self.logs_endpoint)
            .field("metrics_endpoint", &self.metrics_endpoint)
            .field("has_signal_endpoint", &self.has_signal_endpoint)
            .field("protocol", &self.protocol)
            .field("headers", &format!("<{} redacted>", self.headers.len()))
            .field("service_name", &self.service_name)
            .field("resource_attributes", &self.resource_attributes)
            .finish()
    }
}

impl OtelConfig {
    /// Builds [`OtelConfig`] from standard `OTEL_*` process environment variables.
    pub fn from_env(default_service_name: &str) -> Self {
        let env_map: HashMap<String, String> = std::env::vars().collect();
        Self::from_map(&env_map, default_service_name)
    }

    /// Builds [`OtelConfig`] from an explicit map, enabling isolated unit tests
    /// without mutating process environment variables.
    pub fn from_map(env_vars: &HashMap<String, String>, default_service_name: &str) -> Self {
        let endpoint = non_empty(env_vars, "OTEL_EXPORTER_OTLP_ENDPOINT");
        let traces_endpoint = non_empty(env_vars, "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT");
        let logs_endpoint = non_empty(env_vars, "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT");
        let metrics_endpoint = non_empty(env_vars, "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT");
        let has_signal_endpoint =
            traces_endpoint.is_some() || metrics_endpoint.is_some() || logs_endpoint.is_some();
        let protocol = OtelProtocol::parse(
            env_vars
                .get("OTEL_EXPORTER_OTLP_PROTOCOL")
                .map(String::as_str),
        );
        let headers = parse_kv_list(non_empty(env_vars, "OTEL_EXPORTER_OTLP_HEADERS").as_deref());
        let service_name = non_empty(env_vars, "OTEL_SERVICE_NAME")
            .unwrap_or_else(|| default_service_name.to_string());
        let resource_attributes =
            parse_kv_list(non_empty(env_vars, "OTEL_RESOURCE_ATTRIBUTES").as_deref())
                .into_iter()
                .collect();

        Self {
            endpoint,
            traces_endpoint,
            logs_endpoint,
            metrics_endpoint,
            has_signal_endpoint,
            protocol,
            headers,
            service_name,
            resource_attributes,
        }
    }

    /// Returns `true` when an OTLP collector endpoint is configured via env vars.
    pub fn is_configured(&self) -> bool {
        self.endpoint.is_some() || self.has_signal_endpoint
    }
}

/// Resolves the HTTP/protobuf OTLP endpoint for one signal (`/v1/traces`,
/// `/v1/logs`, or `/v1/metrics`), honoring explicit signal overrides or appending
/// `signal_suffix` to `base_endpoint` when not already present.
pub fn resolve_http_signal_endpoint(
    signal_endpoint: Option<&str>,
    base_endpoint: Option<&str>,
    signal_suffix: &str,
) -> Option<String> {
    if let Some(explicit) = signal_endpoint.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(explicit.to_string());
    }
    let base = base_endpoint.map(str::trim).filter(|s| !s.is_empty())?;
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with(signal_suffix) {
        Some(trimmed.to_string())
    } else {
        Some(format!("{trimmed}{signal_suffix}"))
    }
}

fn resolve_grpc_signal_endpoint(
    signal_endpoint: Option<&str>,
    base_endpoint: Option<&str>,
) -> Option<String> {
    signal_endpoint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| base_endpoint.map(str::trim).filter(|s| !s.is_empty()))
        .map(ToString::to_string)
}

/// Startup options for [`init_telemetry`].
#[derive(Debug, Clone)]
pub struct TelemetryOptions {
    /// Default `service.name` used when `OTEL_SERVICE_NAME` is unset.
    pub service_name: String,
    /// Whether to bind the loopback Prometheus `/metrics` HTTP endpoint.
    /// Set to `false` in CLI and MCP stdio modes.
    pub enable_metrics_http: bool,
    /// Port for `127.0.0.1:<port>` Prometheus listener (defaults to `AA_METRICS_PORT` or `9090`).
    pub metrics_port: u16,
    /// Local structured JSON log destination.
    pub log_output: LogOutput,
    /// Optional explicit OTel configuration override (defaults to `OtelConfig::from_env`).
    pub otel_override: Option<OtelConfig>,
}

impl TelemetryOptions {
    /// Creates server-mode options with Prometheus listener enabled on
    /// `127.0.0.1:${AA_METRICS_PORT:-9090}` and JSON logs to stderr.
    pub fn server(service_name: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
            enable_metrics_http: true,
            metrics_port: metrics_port_from_env(),
            log_output: LogOutput::Stderr,
            otel_override: None,
        }
    }

    /// Creates CLI/MCP-mode options with Prometheus HTTP listener disabled so
    /// multiple concurrent wrapper processes never contend on `:9090`.
    pub fn cli(service_name: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
            enable_metrics_http: false,
            metrics_port: metrics_port_from_env(),
            log_output: LogOutput::Stderr,
            otel_override: None,
        }
    }
}

/// Reads `AA_METRICS_PORT` from the environment, falling back to `9090`.
pub fn metrics_port_from_env() -> u16 {
    std::env::var("AA_METRICS_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .filter(|port| *port > 0)
        .unwrap_or(DEFAULT_METRICS_PORT)
}

/// Lifecycle guard owning initialized OpenTelemetry providers and any fallback
/// background Tokio runtime created for synchronous CLI entrypoints.
pub struct TelemetryGuard {
    providers: Mutex<Option<OtelProviders>>,
    metrics_http_active: bool,
    otlp_active: bool,
}

impl std::fmt::Debug for TelemetryGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelemetryGuard")
            .field("metrics_http_active", &self.metrics_http_active)
            .field("otlp_active", &self.otlp_active)
            .finish()
    }
}

struct OtelProviders {
    tracer_provider: SdkTracerProvider,
    logger_provider: SdkLoggerProvider,
    meter_provider: SdkMeterProvider,
    owned_runtime: Option<tokio::runtime::Runtime>,
}

impl TelemetryGuard {
    /// Returns `true` when the loopback Prometheus HTTP endpoint bound successfully.
    pub const fn metrics_http_active(&self) -> bool {
        self.metrics_http_active
    }

    /// Returns `true` when OTLP logs, metrics, and traces pipelines were initialized.
    pub const fn otlp_active(&self) -> bool {
        self.otlp_active
    }

    /// Explicitly flushes and shuts down all OpenTelemetry providers without panicking.
    /// Idempotent across repeated calls and subsequent `Drop`.
    pub fn shutdown(&self) {
        let taken = {
            let mut guard = self
                .providers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        };
        let Some(providers) = taken else {
            return;
        };

        let _rt_guard = providers
            .owned_runtime
            .as_ref()
            .map(tokio::runtime::Runtime::enter);

        if let Err(err) = providers.tracer_provider.shutdown() {
            tracing::warn!(error = %err, "OTel tracer provider shutdown degraded");
        }
        if let Err(err) = providers.logger_provider.shutdown() {
            tracing::warn!(error = %err, "OTel logger provider shutdown degraded");
        }
        if let Err(err) = providers.meter_provider.shutdown() {
            tracing::warn!(error = %err, "OTel meter provider shutdown degraded");
        }

        if let Some(runtime) = providers.owned_runtime {
            runtime.shutdown_timeout(OTEL_SHUTDOWN_BUDGET);
        }
    }
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Initializes `tracing` + `metrics` (with optional Prometheus loopback listener)
/// and OpenTelemetry OTLP pipelines (logs, metrics, traces). Never fails fatally
/// when the OTLP collector is unreachable or the metrics port is already in use.
pub fn init_telemetry(options: &TelemetryOptions) -> TelemetryGuard {
    ensure_rustls_provider();

    let otel_config = options
        .otel_override
        .clone()
        .unwrap_or_else(|| OtelConfig::from_env(&options.service_name));

    let otel_build = if otel_config.is_configured() {
        match build_otel_providers(&otel_config) {
            Ok(providers) => Some(providers),
            Err(err) => {
                // Non-fatal: collector configuration issues must never block startup.
                eprintln!("warning: OTel OTLP setup degraded (continuing without OTLP): {err}");
                None
            }
        }
    } else {
        None
    };

    let otlp_active = otel_build.is_some();

    let trace_layer = otel_build.as_ref().map(|p| {
        let tracer = p.tracer_provider.tracer(otel_config.service_name.clone());
        tracing_opentelemetry::layer().with_tracer(tracer)
    });
    let log_layer = otel_build
        .as_ref()
        .map(|p| OpenTelemetryTracingBridge::new(&p.logger_provider));

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    let fmt_stderr = (options.log_output == LogOutput::Stderr).then(|| {
        tracing_subscriber::fmt::layer()
            .json()
            .with_writer(std::io::stderr)
    });
    let fmt_stdout = (options.log_output == LogOutput::Stdout).then(|| {
        tracing_subscriber::fmt::layer()
            .json()
            .with_writer(std::io::stdout)
    });

    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(fmt_stderr)
        .with(fmt_stdout)
        .with(trace_layer)
        .with(log_layer)
        .try_init();

    if let Some(ref providers) = otel_build {
        opentelemetry::global::set_tracer_provider(providers.tracer_provider.clone());
        opentelemetry::global::set_meter_provider(providers.meter_provider.clone());
    }

    let otlp_recorder = otel_build.as_ref().map(|providers| OtlpRecorder {
        meter: providers.meter_provider.meter("aa-protocol"),
        counters: Mutex::new(HashMap::new()),
        gauges: Mutex::new(HashMap::new()),
        histograms: Mutex::new(HashMap::new()),
    });

    let metrics_http_active = install_metrics_stack(options, otlp_recorder);

    TelemetryGuard {
        providers: Mutex::new(otel_build),
        metrics_http_active,
        otlp_active,
    }
}

fn ensure_rustls_provider() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

fn install_metrics_stack(options: &TelemetryOptions, otlp_recorder: Option<OtlpRecorder>) -> bool {
    let mut http_active = false;
    let prom_recorder = if options.enable_metrics_http {
        let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, options.metrics_port));
        match try_start_prometheus_listener(addr) {
            Ok(recorder) => {
                http_active = true;
                recorder
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    listen_addr = %addr,
                    "Prometheus HTTP metrics listener unavailable; degrading to in-memory metrics"
                );
                PrometheusBuilder::new().build_recorder()
            }
        }
    } else {
        PrometheusBuilder::new().build_recorder()
    };

    let install_result = match otlp_recorder {
        Some(otlp) => metrics::set_global_recorder(FanoutRecorder {
            prometheus: prom_recorder,
            otlp,
        })
        .map_err(|err| err.to_string()),
        None => metrics::set_global_recorder(prom_recorder).map_err(|err| err.to_string()),
    };

    if let Err(err) = install_result {
        tracing::debug!(error = %err, "global metrics recorder already installed; keeping existing");
    }

    http_active
}

fn try_start_prometheus_listener(addr: SocketAddr) -> Result<PrometheusRecorder, String> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let (recorder, exporter_future) = {
            let _guard = handle.enter();
            PrometheusBuilder::new()
                .with_http_listener(addr)
                .build()
                .map_err(|err| err.to_string())?
        };
        handle.spawn(async move {
            if let Err(err) = exporter_future.await {
                tracing::warn!(error = ?err, "Prometheus HTTP listener exited");
            }
        });
        Ok(recorder)
    } else {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("prometheus fallback runtime error: {err}"))?;
        let (recorder, exporter_future) = {
            let _guard = runtime.enter();
            PrometheusBuilder::new()
                .with_http_listener(addr)
                .build()
                .map_err(|err| err.to_string())?
        };
        std::thread::Builder::new()
            .name("aa-prometheus-http".to_string())
            .spawn(move || {
                if let Err(err) = runtime.block_on(exporter_future) {
                    tracing::warn!(error = ?err, "Prometheus HTTP listener exited");
                }
            })
            .map_err(|err| format!("spawn prometheus thread: {err}"))?;
        Ok(recorder)
    }
}

fn build_otel_providers(config: &OtelConfig) -> Result<OtelProviders, String> {
    let (handle, owned_runtime) = match tokio::runtime::Handle::try_current() {
        Ok(existing) => (existing, None),
        Err(_) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .map_err(|err| format!("build otel tokio runtime: {err}"))?;
            let h = rt.handle().clone();
            (h, Some(rt))
        }
    };

    let _rt_guard = handle.enter();
    let resource = build_resource(config);

    let (span_exporter, log_exporter, metric_exporter) = match config.protocol {
        OtelProtocol::Grpc => {
            let metadata = build_tonic_metadata(&config.headers);

            let mut span_builder = SpanExporter::builder()
                .with_tonic()
                .with_timeout(EXPORT_TIMEOUT)
                .with_metadata(metadata.clone());
            if let Some(ep) = resolve_grpc_signal_endpoint(
                config.traces_endpoint.as_deref(),
                config.endpoint.as_deref(),
            ) {
                span_builder = span_builder.with_endpoint(ep);
            }
            let span = span_builder
                .build()
                .map_err(|err| format!("otlp/grpc span exporter: {err}"))?;

            let mut log_builder = LogExporter::builder()
                .with_tonic()
                .with_timeout(EXPORT_TIMEOUT)
                .with_metadata(metadata.clone());
            if let Some(ep) = resolve_grpc_signal_endpoint(
                config.logs_endpoint.as_deref(),
                config.endpoint.as_deref(),
            ) {
                log_builder = log_builder.with_endpoint(ep);
            }
            let log = log_builder
                .build()
                .map_err(|err| format!("otlp/grpc log exporter: {err}"))?;

            let mut metric_builder = MetricExporter::builder()
                .with_tonic()
                .with_timeout(EXPORT_TIMEOUT)
                .with_metadata(metadata);
            if let Some(ep) = resolve_grpc_signal_endpoint(
                config.metrics_endpoint.as_deref(),
                config.endpoint.as_deref(),
            ) {
                metric_builder = metric_builder.with_endpoint(ep);
            }
            let metric = metric_builder
                .build()
                .map_err(|err| format!("otlp/grpc metric exporter: {err}"))?;

            (span, log, metric)
        }
        OtelProtocol::HttpProtobuf => {
            let mut span_builder = SpanExporter::builder()
                .with_http()
                .with_timeout(EXPORT_TIMEOUT)
                .with_headers(config.headers.clone());
            if let Some(ep) = resolve_http_signal_endpoint(
                config.traces_endpoint.as_deref(),
                config.endpoint.as_deref(),
                "/v1/traces",
            ) {
                span_builder = span_builder.with_endpoint(ep);
            }
            let span = span_builder
                .build()
                .map_err(|err| format!("otlp/http span exporter: {err}"))?;

            let mut log_builder = LogExporter::builder()
                .with_http()
                .with_timeout(EXPORT_TIMEOUT)
                .with_headers(config.headers.clone());
            if let Some(ep) = resolve_http_signal_endpoint(
                config.logs_endpoint.as_deref(),
                config.endpoint.as_deref(),
                "/v1/logs",
            ) {
                log_builder = log_builder.with_endpoint(ep);
            }
            let log = log_builder
                .build()
                .map_err(|err| format!("otlp/http log exporter: {err}"))?;

            let mut metric_builder = MetricExporter::builder()
                .with_http()
                .with_timeout(EXPORT_TIMEOUT)
                .with_headers(config.headers.clone());
            if let Some(ep) = resolve_http_signal_endpoint(
                config.metrics_endpoint.as_deref(),
                config.endpoint.as_deref(),
                "/v1/metrics",
            ) {
                metric_builder = metric_builder.with_endpoint(ep);
            }
            let metric = metric_builder
                .build()
                .map_err(|err| format!("otlp/http metric exporter: {err}"))?;

            (span, log, metric)
        }
    };

    let tracer_provider = SdkTracerProvider::builder()
        .with_batch_exporter(TokioContextSpanExporter {
            inner: span_exporter,
            handle: handle.clone(),
        })
        .with_resource(resource.clone())
        .build();

    let logger_provider = SdkLoggerProvider::builder()
        .with_batch_exporter(TokioContextLogExporter {
            inner: log_exporter,
            handle: handle.clone(),
        })
        .with_resource(resource.clone())
        .build();

    let reader = PeriodicReader::builder(TokioContextMetricExporter {
        inner: metric_exporter,
        handle,
    })
    .build();

    let meter_provider = SdkMeterProvider::builder()
        .with_reader(reader)
        .with_resource(resource)
        .build();

    Ok(OtelProviders {
        tracer_provider,
        logger_provider,
        meter_provider,
        owned_runtime,
    })
}

fn build_resource(config: &OtelConfig) -> Resource {
    let attrs: Vec<KeyValue> = config
        .resource_attributes
        .iter()
        .map(|(k, v)| KeyValue::new(k.clone(), v.clone()))
        .collect();
    Resource::builder()
        .with_service_name(config.service_name.clone())
        .with_attributes(attrs)
        .build()
}

fn build_tonic_metadata(headers: &HashMap<String, String>) -> tonic::metadata::MetadataMap {
    let mut metadata = tonic::metadata::MetadataMap::new();
    for (k, v) in headers {
        let parsed_k = k.parse::<tonic::metadata::MetadataKey<tonic::metadata::Ascii>>();
        let parsed_v = v.parse::<tonic::metadata::MetadataValue<tonic::metadata::Ascii>>();
        if let (Ok(key), Ok(val)) = (parsed_k, parsed_v) {
            metadata.insert(key, val);
        }
    }
    metadata
}

fn non_empty(env_vars: &HashMap<String, String>, key: &str) -> Option<String> {
    env_vars
        .get(key)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_kv_list(raw: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(raw) = raw else {
        return out;
    };
    for pair in raw.split(',') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                out.insert(key.to_string(), v.trim().to_string());
            }
        }
    }
    out
}

/// Future wrapper that enters a Tokio runtime handle only during `poll` so
/// the wrapped future remains `Send` across yield points with zero unsafe code.
struct EnteredFuture<F> {
    future: Pin<Box<F>>,
    handle: tokio::runtime::Handle,
}

impl<F> EnteredFuture<F> {
    fn new(handle: tokio::runtime::Handle, future: F) -> Self {
        Self {
            future: Box::pin(future),
            handle,
        }
    }
}

impl<F: Future> Future for EnteredFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _guard = this.handle.enter();
        this.future.as_mut().poll(cx)
    }
}

/// Enters the Tokio runtime context on `opentelemetry_sdk` background worker
/// threads so both `tonic` and async `reqwest` have an active reactor.
#[derive(Debug)]
struct TokioContextSpanExporter {
    inner: SpanExporter,
    handle: tokio::runtime::Handle,
}

impl SdkSpanExporterTrait for TokioContextSpanExporter {
    fn export(
        &self,
        batch: Vec<SpanData>,
    ) -> impl std::future::Future<Output = OTelSdkResult> + Send {
        EnteredFuture::new(self.handle.clone(), self.inner.export(batch))
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        let _guard = self.handle.enter();
        self.inner.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        let _guard = self.handle.enter();
        self.inner.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

#[derive(Debug)]
struct TokioContextLogExporter {
    inner: LogExporter,
    handle: tokio::runtime::Handle,
}

impl SdkLogExporterTrait for TokioContextLogExporter {
    fn export(
        &self,
        batch: LogBatch<'_>,
    ) -> impl std::future::Future<Output = OTelSdkResult> + Send {
        EnteredFuture::new(self.handle.clone(), self.inner.export(batch))
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        let _guard = self.handle.enter();
        self.inner.shutdown_with_timeout(timeout)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

struct TokioContextMetricExporter {
    inner: MetricExporter,
    handle: tokio::runtime::Handle,
}

impl PushMetricExporter for TokioContextMetricExporter {
    fn export(
        &self,
        metrics: &ResourceMetrics,
    ) -> impl std::future::Future<Output = OTelSdkResult> + Send {
        EnteredFuture::new(self.handle.clone(), self.inner.export(metrics))
    }

    fn force_flush(&self) -> OTelSdkResult {
        let _guard = self.handle.enter();
        self.inner.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        let _guard = self.handle.enter();
        self.inner.shutdown_with_timeout(timeout)
    }

    fn temporality(&self) -> Temporality {
        self.inner.temporality()
    }
}

struct FanoutRecorder {
    prometheus: PrometheusRecorder,
    otlp: OtlpRecorder,
}

impl Recorder for FanoutRecorder {
    fn describe_counter(&self, key: KeyName, unit: Option<Unit>, description: SharedString) {
        self.prometheus
            .describe_counter(key.clone(), unit, description.clone());
        self.otlp.describe_counter(key, unit, description);
    }

    fn describe_gauge(&self, key: KeyName, unit: Option<Unit>, description: SharedString) {
        self.prometheus
            .describe_gauge(key.clone(), unit, description.clone());
        self.otlp.describe_gauge(key, unit, description);
    }

    fn describe_histogram(&self, key: KeyName, unit: Option<Unit>, description: SharedString) {
        self.prometheus
            .describe_histogram(key.clone(), unit, description.clone());
        self.otlp.describe_histogram(key, unit, description);
    }

    fn register_counter(&self, key: &Key, metadata: &Metadata<'_>) -> Counter {
        let prom = self.prometheus.register_counter(key, metadata);
        let otlp = self.otlp.register_counter(key, metadata);
        Counter::from_arc(Arc::new(FanoutCounter { prom, otlp }))
    }

    fn register_gauge(&self, key: &Key, metadata: &Metadata<'_>) -> Gauge {
        let prom = self.prometheus.register_gauge(key, metadata);
        let otlp = self.otlp.register_gauge(key, metadata);
        Gauge::from_arc(Arc::new(FanoutGauge { prom, otlp }))
    }

    fn register_histogram(&self, key: &Key, metadata: &Metadata<'_>) -> Histogram {
        let prom = self.prometheus.register_histogram(key, metadata);
        let otlp = self.otlp.register_histogram(key, metadata);
        Histogram::from_arc(Arc::new(FanoutHistogram { prom, otlp }))
    }
}

struct FanoutCounter {
    prom: Counter,
    otlp: Counter,
}

impl CounterFn for FanoutCounter {
    fn increment(&self, value: u64) {
        self.prom.increment(value);
        self.otlp.increment(value);
    }

    fn absolute(&self, value: u64) {
        self.prom.absolute(value);
        self.otlp.absolute(value);
    }
}

struct FanoutGauge {
    prom: Gauge,
    otlp: Gauge,
}

impl GaugeFn for FanoutGauge {
    fn increment(&self, value: f64) {
        self.prom.increment(value);
        self.otlp.increment(value);
    }

    fn decrement(&self, value: f64) {
        self.prom.decrement(value);
        self.otlp.decrement(value);
    }

    fn set(&self, value: f64) {
        self.prom.set(value);
        self.otlp.set(value);
    }
}

struct FanoutHistogram {
    prom: Histogram,
    otlp: Histogram,
}

impl HistogramFn for FanoutHistogram {
    fn record(&self, value: f64) {
        self.prom.record(value);
        self.otlp.record(value);
    }
}

struct OtlpRecorder {
    meter: opentelemetry::metrics::Meter,
    counters: Mutex<HashMap<String, opentelemetry::metrics::Counter<u64>>>,
    gauges: Mutex<HashMap<String, opentelemetry::metrics::Gauge<f64>>>,
    histograms: Mutex<HashMap<String, opentelemetry::metrics::Histogram<f64>>>,
}

impl Recorder for OtlpRecorder {
    fn describe_counter(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}
    fn describe_gauge(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}
    fn describe_histogram(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}

    fn register_counter(&self, key: &Key, _metadata: &Metadata<'_>) -> Counter {
        let name = key.name().to_owned();
        let attributes = key_attributes(key);
        let mut map = self
            .counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let instrument = map
            .entry(name.clone())
            .or_insert_with(|| self.meter.u64_counter(name).build())
            .clone();
        Counter::from_arc(Arc::new(OtlpCounter {
            instrument,
            attributes,
            last_abs: AtomicU64::new(0),
        }))
    }

    fn register_gauge(&self, key: &Key, _metadata: &Metadata<'_>) -> Gauge {
        let name = key.name().to_owned();
        let attributes = key_attributes(key);
        let mut map = self
            .gauges
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let instrument = map
            .entry(name.clone())
            .or_insert_with(|| self.meter.f64_gauge(name).build())
            .clone();
        Gauge::from_arc(Arc::new(OtlpGauge {
            instrument,
            attributes,
            bits: AtomicU64::new(0_f64.to_bits()),
        }))
    }

    fn register_histogram(&self, key: &Key, _metadata: &Metadata<'_>) -> Histogram {
        let name = key.name().to_owned();
        let attributes = key_attributes(key);
        let mut map = self
            .histograms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let instrument = map
            .entry(name.clone())
            .or_insert_with(|| self.meter.f64_histogram(name).build())
            .clone();
        Histogram::from_arc(Arc::new(OtlpHistogram {
            instrument,
            attributes,
        }))
    }
}

fn key_attributes(key: &Key) -> Vec<KeyValue> {
    key.labels()
        .map(|label| KeyValue::new(label.key().to_owned(), label.value().to_owned()))
        .collect()
}

struct OtlpCounter {
    instrument: opentelemetry::metrics::Counter<u64>,
    attributes: Vec<KeyValue>,
    last_abs: AtomicU64,
}

impl CounterFn for OtlpCounter {
    fn increment(&self, value: u64) {
        self.instrument.add(value, &self.attributes);
    }

    fn absolute(&self, value: u64) {
        let prev = self.last_abs.swap(value, Ordering::Relaxed);
        let delta = value.saturating_sub(prev);
        if delta > 0 {
            self.instrument.add(delta, &self.attributes);
        }
    }
}

struct OtlpGauge {
    instrument: opentelemetry::metrics::Gauge<f64>,
    attributes: Vec<KeyValue>,
    bits: AtomicU64,
}

impl GaugeFn for OtlpGauge {
    fn increment(&self, value: f64) {
        let next = self.update_bits(|cur| cur + value);
        self.instrument.record(next, &self.attributes);
    }

    fn decrement(&self, value: f64) {
        let next = self.update_bits(|cur| cur - value);
        self.instrument.record(next, &self.attributes);
    }

    fn set(&self, value: f64) {
        self.bits.store(value.to_bits(), Ordering::Relaxed);
        self.instrument.record(value, &self.attributes);
    }
}

impl OtlpGauge {
    fn update_bits(&self, f: impl Fn(f64) -> f64) -> f64 {
        let mut current = self.bits.load(Ordering::Relaxed);
        loop {
            let next_val = f(f64::from_bits(current));
            match self.bits.compare_exchange_weak(
                current,
                next_val.to_bits(),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return next_val,
                Err(actual) => current = actual,
            }
        }
    }
}

struct OtlpHistogram {
    instrument: opentelemetry::metrics::Histogram<f64>,
    attributes: Vec<KeyValue>,
}

impl HistogramFn for OtlpHistogram {
    fn record(&self, value: f64) {
        self.instrument.record(value, &self.attributes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otel_config_parses_env_map_and_redacts_headers_in_debug() {
        let map = HashMap::from([
            (
                "OTEL_EXPORTER_OTLP_ENDPOINT".to_string(),
                "https://otel.internal:4318".to_string(),
            ),
            (
                "OTEL_EXPORTER_OTLP_PROTOCOL".to_string(),
                "http/protobuf".to_string(),
            ),
            (
                "OTEL_EXPORTER_OTLP_HEADERS".to_string(),
                "authorization=Bearer secret_token==,x-tenant=default".to_string(),
            ),
            ("OTEL_SERVICE_NAME".to_string(), "aa-server".to_string()),
            (
                "OTEL_RESOURCE_ATTRIBUTES".to_string(),
                "deployment.environment=alpha".to_string(),
            ),
        ]);

        let cfg = OtelConfig::from_map(&map, "fallback");
        assert!(cfg.is_configured());
        assert_eq!(cfg.protocol, OtelProtocol::HttpProtobuf);
        assert_eq!(cfg.service_name, "aa-server");
        assert_eq!(
            cfg.headers.get("authorization").map(String::as_str),
            Some("Bearer secret_token==")
        );
        let debug_str = format!("{cfg:?}");
        assert!(!debug_str.contains("secret_token"));
        assert!(debug_str.contains("<2 redacted>"));
    }

    #[test]
    fn port_in_use_degrades_gracefully_without_panicking() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let occupied_port = listener.local_addr().unwrap().port();

        let opts = TelemetryOptions {
            service_name: "aa-test".to_string(),
            enable_metrics_http: true,
            metrics_port: occupied_port,
            log_output: LogOutput::None,
            otel_override: Some(OtelConfig::from_map(
                &HashMap::from([(
                    "OTEL_EXPORTER_OTLP_ENDPOINT".to_string(),
                    "http://127.0.0.1:9".to_string(),
                )]),
                "aa-test",
            )),
        };

        let guard = init_telemetry(&opts);
        assert!(!guard.metrics_http_active());
        assert!(guard.otlp_active());
        guard.shutdown();
        guard.shutdown();
        drop(listener);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cli_mode_disables_metrics_listener_and_shuts_down_unreachable_otlp_cleanly() {
        let mut opts = TelemetryOptions::cli("aa-cli-test");
        opts.log_output = LogOutput::None;
        opts.otel_override = Some(OtelConfig::from_map(
            &HashMap::from([
                (
                    "OTEL_EXPORTER_OTLP_ENDPOINT".to_string(),
                    "http://127.0.0.1:9".to_string(),
                ),
                (
                    "OTEL_EXPORTER_OTLP_PROTOCOL".to_string(),
                    "http/protobuf".to_string(),
                ),
            ]),
            "aa-cli-test",
        ));

        let guard = init_telemetry(&opts);
        assert!(!guard.metrics_http_active());
        assert!(guard.otlp_active());
        metrics::counter!("aa_test_events_total").increment(1);
        metrics::histogram!("aa_test_duration_seconds").record(0.015);
        guard.shutdown();
    }

    #[test]
    fn http_signal_endpoint_resolves_base_suffixed_and_overrides() {
        assert_eq!(
            resolve_http_signal_endpoint(None, Some("http://127.0.0.1:4318"), "/v1/traces"),
            Some("http://127.0.0.1:4318/v1/traces".to_string())
        );
        assert_eq!(
            resolve_http_signal_endpoint(None, Some("http://127.0.0.1:4318/"), "/v1/logs"),
            Some("http://127.0.0.1:4318/v1/logs".to_string())
        );
        assert_eq!(
            resolve_http_signal_endpoint(
                None,
                Some("http://127.0.0.1:4318/v1/metrics/"),
                "/v1/metrics"
            ),
            Some("http://127.0.0.1:4318/v1/metrics".to_string())
        );
        assert_eq!(
            resolve_http_signal_endpoint(
                Some("https://custom.otel.internal/ingest/metrics"),
                Some("http://127.0.0.1:4318"),
                "/v1/metrics",
            ),
            Some("https://custom.otel.internal/ingest/metrics".to_string())
        );
        assert_eq!(resolve_http_signal_endpoint(None, None, "/v1/traces"), None);

        let cfg = OtelConfig::from_map(
            &HashMap::from([
                (
                    "OTEL_EXPORTER_OTLP_ENDPOINT".to_string(),
                    "http://127.0.0.1:4318".to_string(),
                ),
                (
                    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT".to_string(),
                    "http://127.0.0.1:5555/custom-traces".to_string(),
                ),
            ]),
            "aa-test",
        );
        assert!(cfg.has_signal_endpoint);
        assert_eq!(
            resolve_http_signal_endpoint(
                cfg.traces_endpoint.as_deref(),
                cfg.endpoint.as_deref(),
                "/v1/traces"
            ),
            Some("http://127.0.0.1:5555/custom-traces".to_string())
        );
        assert_eq!(
            resolve_http_signal_endpoint(
                cfg.logs_endpoint.as_deref(),
                cfg.endpoint.as_deref(),
                "/v1/logs"
            ),
            Some("http://127.0.0.1:4318/v1/logs".to_string())
        );
    }
}
