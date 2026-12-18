//! Run the reverse/forward proxy: mocks first, upstream for everything else.

use super::ui;
use anyhow::{Context, Result};
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::proxy::{
    CA_CERT_FILENAME, ForwardProxyConfig, MitmCa, MitmPolicy, ProxyConfig, RouteConfig, Target,
    TlsConfig, UpstreamConfig, VcrMode,
};
use ferrimock::recorder::RecordingFormat;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Everything `ferrimock proxy` accepts.
pub struct ProxyOptions {
    pub upstream: Option<String>,
    pub routes: Vec<String>,
    pub port: u16,
    pub host: String,
    pub mocks: Option<String>,
    pub mock_file: Option<String>,
    pub watch: bool,
    pub strip_prefix: bool,
    pub preserve_host: bool,
    pub no_mocks: bool,
    pub tls: bool,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub tls_names: Vec<String>,
    pub forward: bool,
    pub mitm: String,
    pub ca_dir: Option<PathBuf>,
    pub bypass_hosts: Vec<String>,
    pub vcr: String,
    pub cassette: Option<PathBuf>,
    pub ca_cert: bool,
    pub record: Option<String>,
    pub record_format: String,
    pub insecure: bool,
    pub no_http2: bool,
    pub timeout: u64,
    pub verbose: bool,
}

/// Default directory for persisting the local MITM Root CA (`ca-cert.pem` + `ca-key.pem`).
pub fn default_ca_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ferrimock")
        .join("ca")
}

/// Load or generate the local MITM Root CA in `ca_dir` (defaulting to
/// [`default_ca_dir`]) and return its PEM-encoded certificate.
pub fn ca_cert_pem(ca_dir: Option<&Path>) -> Result<String> {
    let dir = ca_dir.map_or_else(default_ca_dir, Path::to_path_buf);
    let ca = MitmCa::load_or_generate(&dir).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(ca.ca_cert_pem().to_string())
}

/// Start the proxy and run until interrupted.
pub async fn run(options: ProxyOptions) -> Result<()> {
    if options.ca_cert || options.upstream.as_deref() == Some("ca-cert") {
        let pem = ca_cert_pem(options.ca_dir.as_deref())?;
        print!("{pem}");
        return Ok(());
    }

    let mitm = MitmPolicy::parse(&options.mitm).map_err(|e| anyhow::anyhow!("{e}"))?;
    let vcr = VcrMode::parse(&options.vcr).map_err(|e| anyhow::anyhow!("{e}"))?;
    let routes = build_routes(&options)?;

    if routes.is_empty() && !options.forward && vcr != VcrMode::ReplayStrict {
        anyhow::bail!(
            "no upstream given. Pass one as a positional argument \
             (ferrimock proxy http://localhost:5173), use --route </prefix=upstream>, \
             or enable forward proxy mode with --forward"
        );
    }

    let matcher = if options.no_mocks {
        None
    } else {
        Some(load_mocks(&options).await?)
    };

    let tls = build_tls(&options)?;
    let resolved_ca_dir = if options.forward && mitm != MitmPolicy::Off {
        Some(options.ca_dir.clone().unwrap_or_else(default_ca_dir))
    } else {
        options.ca_dir.clone()
    };

    let config = ProxyConfig {
        listen: format!("{}:{}", options.host, options.port)
            .parse()
            .with_context(|| format!("cannot bind {}:{}", options.host, options.port))?,
        routes,
        tls,
        upstream: UpstreamConfig {
            timeout: (options.timeout > 0).then(|| Duration::from_secs(options.timeout)),
            accept_invalid_certs: options.insecure,
            http2: !options.no_http2,
            ..UpstreamConfig::default()
        },
        forward: ForwardProxyConfig {
            enabled: options.forward,
            mitm,
            ca_dir: resolved_ca_dir.clone(),
            bypass_hosts: options.bypass_hosts.clone(),
        },
        vcr,
        mocks_enabled: !options.no_mocks,
        verbose: options.verbose,
        ..ProxyConfig::default()
    };

    let proxy = ferrimock::proxy::start(config, matcher)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let recording_active = start_recording_if_configured(&proxy, &options, vcr).await?;

    report(&proxy, &options, resolved_ca_dir.as_deref());

    // A failed signal registration means no Ctrl-C handler, which is a
    // reason to stop waiting rather than a reason to fail.
    drop(tokio::signal::ctrl_c().await);
    crate::say!();
    crate::say!("{}", ui::info("shutting down"));

    if recording_active {
        match proxy.state().stop_recording().await {
            Ok(Some(path)) => crate::say!(
                "{}",
                ui::success(&format!(
                    "recording written to {}",
                    ui::path(&path.display().to_string())
                ))
            ),
            Ok(None) => {}
            Err(error) => crate::say!(
                "{}",
                ui::warning(&format!("recording not written: {error}"))
            ),
        }
    }

    proxy.wait().await;
    Ok(())
}

async fn start_recording_if_configured(
    proxy: &ferrimock::proxy::ProxyHandle,
    options: &ProxyOptions,
    vcr: VcrMode,
) -> Result<bool> {
    if let Some(directory) = &options.record {
        let format =
            RecordingFormat::parse(&options.record_format).map_err(|e| anyhow::anyhow!("{e}"))?;
        let session = proxy
            .state()
            .start_recording(directory, None, format)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        crate::say!(
            "{}",
            ui::info(&format!(
                "recording forwarded traffic to {}",
                ui::path(&format!("{directory}/{session}"))
            ))
        );
        return Ok(true);
    }

    if let Some(cassette) = &options.cassette
        && matches!(vcr, VcrMode::RecordNew | VcrMode::RecordAll)
    {
        let (dir, session_name, format) =
            resolve_cassette_target(cassette, &options.record_format)?;
        let session = proxy
            .state()
            .start_recording(&dir, session_name, format)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        crate::say!(
            "{}",
            ui::info(&format!(
                "recording VCR cassette ({vcr}) to {}",
                ui::path(&format!("{}/{session}", dir.display()))
            ))
        );
        return Ok(true);
    }

    Ok(false)
}

fn resolve_cassette_target(
    cassette: &Path,
    default_format: &str,
) -> Result<(PathBuf, Option<String>, RecordingFormat)> {
    if cassette.is_dir() || cassette.extension().is_none() {
        let format = RecordingFormat::parse(default_format).map_err(|e| anyhow::anyhow!("{e}"))?;
        return Ok((cassette.to_path_buf(), None, format));
    }

    let dir = cassette
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let session_name = cassette
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string);
    let format = match cassette.extension().and_then(|e| e.to_str()) {
        Some("yaml" | "yml") => RecordingFormat::Yaml,
        Some("json") => RecordingFormat::Json,
        Some("har") => RecordingFormat::Har,
        _ => RecordingFormat::parse(default_format).map_err(|e| anyhow::anyhow!("{e}"))?,
    };
    Ok((dir, session_name, format))
}

/// Turn the positional upstream and every `--route` into a route table.
fn build_routes(options: &ProxyOptions) -> Result<Vec<RouteConfig>> {
    let mut routes = Vec::with_capacity(options.routes.len() + 1);

    for spec in &options.routes {
        let mut route = RouteConfig::parse(spec).map_err(|e| anyhow::anyhow!("{e}"))?;
        route.strip_prefix = options.strip_prefix;
        route.preserve_host = options.preserve_host;
        routes.push(route);
    }

    // The positional form is the common case spelled short: one dev server,
    // everything goes to it. It is added last so an explicit `--route /` wins.
    if let Some(upstream) = &options.upstream {
        let target = Target::parse(upstream).map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut route = RouteConfig::new("/", target);
        route.preserve_host = options.preserve_host;
        routes.push(route);
    }

    Ok(routes)
}

async fn load_mocks(options: &ProxyOptions) -> Result<MockMatcher> {
    let registry = MockRegistry::new();
    let mut total = 0usize;

    if options.mocks.is_some() || options.mock_file.is_some() || options.cassette.is_none() {
        let results = ferrimock::services::serve::load_mocks(
            &registry,
            options.mocks.as_deref(),
            options.mock_file.as_deref(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        for result in &results {
            total += result.count;
            crate::say!(
                "{}",
                ui::info(&format!(
                    "loaded {} mock(s) from {}",
                    ui::number(result.count),
                    ui::path(&result.source)
                ))
            );
        }
    }

    if let Some(cassette) = &options.cassette
        && cassette.exists()
    {
        let loaded = if cassette.is_dir() {
            registry
                .load_from_directory(cassette)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
        } else {
            registry
                .load_collection_file(cassette)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
        };
        total += loaded;
        crate::say!(
            "{}",
            ui::info(&format!(
                "loaded {} mock(s) from cassette {}",
                ui::number(loaded),
                ui::path(&cassette.display().to_string())
            ))
        );
    }

    if options.watch {
        let directory = options
            .mocks
            .clone()
            .unwrap_or_else(|| "mocks/collections".to_string());
        crate::say!(
            "{}",
            ui::info(&format!("watching {}", ui::path(&directory)))
        );
    }

    if total == 0 {
        crate::say!(
            "{}",
            ui::warning("no mocks loaded: every request will be forwarded")
        );
    }

    let matcher = MockMatcher::new(registry);
    // Nothing downstream of a mock miss here is a failure -- it forwards --
    // so tracking every miss would report normal traffic as unmatched.
    matcher.set_track_unmatched(false);
    Ok(matcher)
}

fn build_tls(options: &ProxyOptions) -> Result<Option<TlsConfig>> {
    match (&options.tls_cert, &options.tls_key) {
        (Some(cert), Some(key)) => Ok(Some(TlsConfig::Files {
            cert: cert.clone(),
            key: key.clone(),
        })),
        (Some(_), None) | (None, Some(_)) => {
            anyhow::bail!("--tls-cert and --tls-key have to be given together")
        }
        (None, None) if options.tls => Ok(Some(TlsConfig::SelfSigned {
            names: if options.tls_names.is_empty() {
                vec!["localhost".to_string(), "127.0.0.1".to_string()]
            } else {
                options.tls_names.clone()
            },
        })),
        (None, None) => Ok(None),
    }
}

fn report(proxy: &ferrimock::proxy::ProxyHandle, options: &ProxyOptions, ca_dir: Option<&Path>) {
    crate::say!();
    crate::say!("{}", ui::header("ferrimock proxy"));
    crate::say!("{}", ui::kv("listening", &ui::code(&proxy.url())));

    if options.forward {
        crate::say!(
            "{}",
            ui::kv(
                "mode",
                &format!(
                    "forward proxy (mitm: {})",
                    proxy.state().config.forward.mitm
                )
            )
        );
        if let Some(dir) = ca_dir
            && proxy.mitm_ca().is_some()
        {
            let cert_path = dir.join(CA_CERT_FILENAME);
            crate::say!(
                "{}",
                ui::kv("ca cert", &ui::path(&cert_path.display().to_string()))
            );
        }
    }

    if proxy.state().config.vcr != VcrMode::Passthrough {
        crate::say!("{}", ui::kv("vcr", &proxy.state().config.vcr.to_string()));
    }

    // Printed in resolution order, and a host-scoped route says so: two rules
    // can share a prefix and differ only by Host, and a listing that hides
    // that is unreadable exactly when it matters most.
    let routes = &proxy.state().config.routes;
    let host_scoped = routes
        .iter()
        .any(|route| route.host != ferrimock::proxy::HostMatch::Any);

    for route in routes {
        let matcher = if host_scoped {
            format!("{}{}", route.host, route.prefix)
        } else {
            route.prefix.clone()
        };
        let mut line = format!(
            "{} -> {}",
            ui::code(&matcher),
            ui::path(&route.target.to_string())
        );
        if route.strip_prefix {
            line.push_str(" (prefix stripped)");
        }
        if route.preserve_host {
            line.push_str(" (host preserved)");
        }
        crate::say!("{}", ui::list_item(&line));
    }

    if options.no_mocks {
        crate::say!("{}", ui::kv("mocks", "disabled (plain gateway)"));
    }
    if options.tls || options.tls_cert.is_some() {
        crate::say!("{}", ui::kv("tls", "on (http/1.1 and h2 over ALPN)"));
    }

    crate::say!();
    if options.forward {
        crate::say!(
            "{}",
            ui::info(&format!(
                "set HTTP_PROXY={} HTTPS_PROXY={}",
                proxy.url(),
                proxy.url()
            ))
        );
    } else {
        crate::say!(
            "{}",
            ui::info("point the browser here instead of the dev server")
        );
    }
    crate::say!("{}", ui::sub_item("Ctrl-C to stop"));
}
