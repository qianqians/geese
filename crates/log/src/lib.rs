use tracing_appender::{non_blocking, non_blocking::WorkerGuard, rolling};
use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::fmt;
use opentelemetry_sdk::runtime::Tokio;

/// 第三方 HTTP / consul 客户端的内部日志（consulrs、rustify、hyper）。
/// 它们会把一次服务注册刷成几十行 DEBUG/TRACE；这里固定关掉，
/// **不管 cfg 的 log_level 或 RUST_LOG 开多高**都不会漏出来。
const QUIET_TARGETS: [&str; 4] = ["consulrs=off", "rustify=off", "hyper=off", "hyper_util=off"];

fn build_filter(filter: String) -> EnvFilter {
    let mut env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(filter));
    for directive in QUIET_TARGETS {
        if let Ok(d) = directive.parse::<tracing_subscriber::filter::Directive>() {
            env_filter = env_filter.add_directive(d);
        }
    }
    env_filter
}

pub fn init(filter: String, log_dir: String, log_file: String, jaeger_url: Option<String>, s_name: Option<String>) -> (bool, WorkerGuard) {
    let env_filter = build_filter(filter);
    let file_appender = rolling::daily(log_dir, log_file);
    let (non_blocking_appender, _guard) = non_blocking(file_appender);

    if let Some(url) = jaeger_url {
        let mut agnet = opentelemetry_jaeger::new_agent_pipeline().with_endpoint(url);
        if let Some(name) = s_name {
            agnet = agnet.with_service_name(name);
        }
        let tracer = match agnet.install_batch(Tokio) {
            Err(_) => {
                return (false, _guard)
            },
            Ok(t) => t
        };
        let telemetry = tracing_opentelemetry::layer().with_tracer(tracer);

        let file_layer = fmt::layer().with_ansi(false).with_writer(non_blocking_appender);
        tracing_subscriber::registry().with(env_filter).with(telemetry).with(file_layer).init();
    }
    else{
        let file_layer = fmt::layer().with_ansi(false).with_writer(non_blocking_appender);
        tracing_subscriber::registry().with(env_filter).with(file_layer).init();
    }

    return (true, _guard)
}