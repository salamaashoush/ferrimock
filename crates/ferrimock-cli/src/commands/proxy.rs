//! Run the reverse/forward proxy: mocks first, upstream for everything else.

use super::ui;
use anyhow::Result;
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::proxy::RecordInto;
use ferrimock::proxy::{
    CA_CERT_FILENAME, ForwardProxyConfig, MitmCa, MitmPolicy, ProxyConfig, RouteConfig, Target,
    TlsConfig, UpstreamConfig, VcrMode,
};
use ferrimock::recorder::{RecordingFilterOptions, RecordingFormat};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, ValueEnum, ValueHint};

use crate::cli::{duration, split_path};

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
    #[cfg(feature = "spec")]
    pub learn: Option<PathBuf>,
    /// What to write it in.
    #[cfg(feature = "spec")]
    pub learn_as: ferrimock::spec::learn::Language,
    pub record_format: String,
    pub record_secrets: bool,
    pub insecure: bool,
    pub no_http2: bool,
    pub timeout: u64,
    pub verbose: bool,
}

/// Sit in front of a real server: mocks first, the server for the rest
///
/// Point the browser at ferrimock instead of the dev server. There is one origin,
/// so there is no CORS to set up and nothing in the application changes. Uploads,
/// event streams and WebSockets pass through as they are.
///
/// Examples:
///   ferrimock proxy http://localhost:5173
///   ferrimock proxy -r /api=http://localhost:8080 -r /=http://localhost:5173 -m ./mocks
///   ferrimock proxy http://localhost:8080 --record ./recordings
///   ferrimock proxy http://localhost:8080 --learn ./mocks
///   ferrimock proxy --forward --cassette checkout.yaml --vcr replay-strict
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct ProxyArgs {
    /// Server to forward to
    #[arg(value_name = "URL", value_hint = ValueHint::Url)]
    pub upstream: Option<String>,

    /// Forward a path to its own server, as `/api=http://localhost:8080` (repeatable)
    #[arg(short = 'r', long = "route", value_name = "PATH=URL")]
    pub routes: Vec<String>,

    /// Port to listen on
    #[arg(short = 'p', long, value_name = "PORT", default_value_t = 3010)]
    pub port: u16,

    /// Address to listen on
    #[arg(long, value_name = "HOST", default_value = "127.0.0.1")]
    pub host: String,

    /// Print a line for every request
    #[arg(long)]
    pub log: bool,

    /// Mock file or directory [default: ./mocks]
    #[arg(short = 'm', long, value_name = "PATH", value_hint = ValueHint::AnyPath, help_heading = "Mocks")]
    pub mocks: Option<PathBuf>,

    /// Reload mocks when their files change
    #[arg(short = 'w', long, help_heading = "Mocks")]
    pub watch: bool,

    /// Use no mocks, only forward
    #[arg(long, conflicts_with_all = ["mocks", "watch"], help_heading = "Mocks")]
    pub no_mocks: bool,

    /// Write forwarded traffic into this directory
    #[arg(long, value_name = "DIR", value_hint = ValueHint::DirPath, help_heading = "Recording")]
    pub record: Option<String>,

    #[cfg(feature = "spec")]
    /// Record, and learn the API into this directory when stopped
    ///
    /// The traffic stays in `DIR/recordings`, and what is learned next time is
    /// learned from all of it. Everything goes to the server meanwhile, unless
    /// `--mocks` names mocks to answer first.
    #[arg(long, value_name = "DIR", conflicts_with_all = ["record", "cassette", "record_format"], value_hint = ValueHint::DirPath, help_heading = "Recording")]
    pub learn: Option<PathBuf>,

    #[cfg(feature = "spec")]
    /// What `--learn` writes its files in
    #[arg(long, value_enum, value_name = "LANGUAGE", default_value_t = super::learn::WrittenAs::Ts, requires = "learn", help_heading = "Recording")]
    pub learn_as: super::learn::WrittenAs,

    /// Format of what is recorded
    #[arg(long, value_enum, value_name = "FORMAT", default_value_t = RecordAs::Json, help_heading = "Recording")]
    pub record_format: RecordAs,

    /// Write passwords, tokens and cookies as they are, instead of `[REDACTED]`
    #[arg(long, help_heading = "Recording")]
    pub record_secrets: bool,

    /// Recording to answer from, and to add to
    #[arg(long, value_name = "PATH", value_hint = ValueHint::AnyPath, help_heading = "Recording")]
    pub cassette: Option<PathBuf>,

    /// How to use the cassette
    #[arg(long, value_enum, value_name = "MODE", default_value_t = Vcr::Passthrough, help_heading = "Recording")]
    pub vcr: Vcr,

    /// Take the matched path of a route off before forwarding
    #[arg(long, help_heading = "Forwarding")]
    pub strip_prefix: bool,

    /// Forward the `Host` the browser sent
    #[arg(long, help_heading = "Forwarding")]
    pub preserve_host: bool,

    /// Accept certificates that do not validate
    #[arg(long, help_heading = "Forwarding")]
    pub insecure: bool,

    /// Only speak HTTP/1.1 to servers
    #[arg(long, help_heading = "Forwarding")]
    pub no_http2: bool,

    /// Time to wait for response headers; `0s` for no limit
    #[arg(long, value_name = "TIME", default_value = "60s", value_parser = duration, help_heading = "Forwarding")]
    pub timeout: Duration,

    /// Serve HTTPS, with a certificate made for it
    #[arg(long, help_heading = "HTTPS")]
    pub tls: bool,

    /// Name in that certificate (repeatable)
    #[arg(
        long = "tls-name",
        value_name = "NAME",
        requires = "tls",
        help_heading = "HTTPS"
    )]
    pub tls_names: Vec<String>,

    /// Certificate of your own to serve HTTPS with
    #[arg(long, value_name = "FILE", requires = "tls_key", value_hint = ValueHint::FilePath, help_heading = "HTTPS")]
    pub tls_cert: Option<PathBuf>,

    /// Private key of `--tls-cert`
    #[arg(long, value_name = "FILE", requires = "tls_cert", value_hint = ValueHint::FilePath, help_heading = "HTTPS")]
    pub tls_key: Option<PathBuf>,

    /// Be the `HTTP_PROXY` and `HTTPS_PROXY` of other programs
    #[arg(long, conflicts_with_all = ["upstream", "routes"], help_heading = "Forward proxy")]
    pub forward: bool,

    /// Which HTTPS connections to open: those with mocks, all, or none
    #[arg(long, value_enum, value_name = "WHICH", default_value_t = Mitm::Selective, help_heading = "Forward proxy")]
    pub mitm: Mitm,

    /// Never open connections to this host (repeatable)
    #[arg(long = "bypass", value_name = "HOST", help_heading = "Forward proxy")]
    pub bypass: Vec<String>,

    /// Directory of the certificate authority that opens them
    #[arg(long, value_name = "DIR", value_hint = ValueHint::DirPath, help_heading = "Forward proxy")]
    pub ca_dir: Option<PathBuf>,

    /// Print that authority's certificate and exit
    #[arg(long, help_heading = "Forward proxy")]
    pub print_ca: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RecordAs {
    Json,
    Yaml,
    Har,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Vcr {
    /// Answer from it, and forward the rest
    Passthrough,
    /// Answer from it, and never forward
    ReplayStrict,
    /// Answer from it, and record the rest
    RecordNew,
    /// Record everything again
    RecordAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Mitm {
    Selective,
    All,
    Off,
}

impl ProxyArgs {
    pub(crate) fn into_options(self) -> Result<ProxyOptions> {
        // A proxy without mocks is a proxy. Only a path that was asked for has
        // to exist.
        let (mocks, mock_file) = match &self.mocks {
            Some(path) => split_path(Some(path))?,
            None => (Some(crate::config::mocks_dir()), None),
        };
        #[cfg(feature = "spec")]
        let is_learning = self.learn.is_some();
        #[cfg(not(feature = "spec"))]
        let is_learning = false;
        // With a cassette, the usual mocks only join in when asked for.
        let from_cassette = self.cassette.is_some() && self.mocks.is_none();
        Ok(ProxyOptions {
            upstream: self.upstream,
            routes: self.routes,
            port: self.port,
            host: self.host,
            mocks: mocks.filter(|_| !from_cassette),
            mock_file,
            watch: self.watch,
            strip_prefix: self.strip_prefix,
            preserve_host: self.preserve_host,
            no_mocks: self.no_mocks || (is_learning && self.mocks.is_none()),
            tls: self.tls,
            tls_cert: self.tls_cert,
            tls_key: self.tls_key,
            tls_names: self.tls_names,
            forward: self.forward,
            mitm: match self.mitm {
                Mitm::Selective => "selective",
                Mitm::All => "all",
                Mitm::Off => "off",
            }
            .to_string(),
            ca_dir: self.ca_dir,
            bypass_hosts: self.bypass,
            vcr: match self.vcr {
                Vcr::Passthrough => "passthrough",
                Vcr::ReplayStrict => "replay-strict",
                Vcr::RecordNew => "record-new",
                Vcr::RecordAll => "record-all",
            }
            .to_string(),
            cassette: self.cassette,
            ca_cert: self.print_ca,
            record: self.record,
            #[cfg(feature = "spec")]
            learn: self.learn,
            #[cfg(feature = "spec")]
            learn_as: self.learn_as.into(),
            record_secrets: self.record_secrets,
            record_format: match self.record_format {
                RecordAs::Json => "json",
                RecordAs::Yaml => "yaml",
                RecordAs::Har => "har",
            }
            .to_string(),
            insecure: self.insecure,
            no_http2: self.no_http2,
            // Whole seconds, rounded up: `0` means no limit.
            timeout: self.timeout.as_millis().div_ceil(1000).try_into()?,
            verbose: self.log,
        })
    }
}

#[cfg(feature = "spec")]
/// A proxy in front of `url` that learns from what goes through, and is
/// otherwise as `ferrimock proxy` is.
pub(crate) fn in_front_of(
    url: &str,
    port: u16,
    learned: PathBuf,
    written_as: super::learn::WrittenAs,
) -> Result<ProxyOptions> {
    #[derive(clap::Parser)]
    struct Alone {
        #[command(flatten)]
        proxy: ProxyArgs,
    }

    let Alone { mut proxy } = <Alone as clap::Parser>::try_parse_from(["proxy", url])?;
    proxy.port = port;
    proxy.learn = Some(learned);
    proxy.learn_as = written_as;
    proxy.into_options()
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
             (ferrimock proxy http://localhost:5173), use --route PATH=URL, \
             or be a forward proxy with --forward"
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
        listen: super::address_of(&options.host, options.port).await?,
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

    let record = record_into(&options, vcr)?;
    let recording_active = record.is_some();
    if let Some(into) = &record {
        crate::say!(
            "{}",
            ui::info(&format!(
                "recording forwarded traffic to {}",
                ui::path(&into.directory.display().to_string())
            ))
        );
    }
    let proxy = Box::pin(ferrimock::proxy::start_recording_into(
        config, matcher, record,
    ))
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;

    report(&proxy, &options, resolved_ca_dir.as_deref());

    super::shutdown_signal().await;
    crate::say!();
    crate::say!("{}", ui::info("shutting down"));

    if recording_active {
        match proxy.state().stop_recording().await {
            Ok(Some(path)) => {
                crate::say!(
                    "{}",
                    ui::success(&format!(
                        "recording written to {}",
                        ui::path(&path.display().to_string())
                    ))
                );
                #[cfg(feature = "spec")]
                if let Some(directory) = &options.learn {
                    crate::say!();
                    Box::pin(super::learn::after_recording(directory, options.learn_as)).await?;
                }
            }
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

/// Where forwarded traffic goes, if anywhere.
fn record_into(options: &ProxyOptions, vcr: VcrMode) -> Result<Option<RecordInto>> {
    let format =
        RecordingFormat::parse(&options.record_format).map_err(|e| anyhow::anyhow!("{e}"))?;
    let filters = RecordingFilterOptions {
        redact: !options.record_secrets,
        ..RecordingFilterOptions::default()
    };
    let into = |directory: PathBuf| RecordInto {
        directory,
        session: None,
        format,
        file: None,
        filters,
    };
    #[cfg(feature = "spec")]
    if let Some(directory) = &options.learn {
        return Ok(Some(RecordInto {
            // It has what was asked, and not only what a mock would answer.
            format: RecordingFormat::Har,
            ..into(directory.join(ferrimock::services::learn::RECORDINGS))
        }));
    }
    if let Some(directory) = &options.record {
        return Ok(Some(into(directory.into())));
    }
    let Some(cassette) = &options.cassette else {
        return Ok(None);
    };
    if !matches!(vcr, VcrMode::RecordNew | VcrMode::RecordAll) {
        return Ok(None);
    }
    let into = into(cassette.clone());
    if cassette.is_dir() || cassette.extension().is_none() {
        return Ok(Some(into));
    }
    let format = match cassette.extension().and_then(|e| e.to_str()) {
        Some("yaml" | "yml") => RecordingFormat::Yaml,
        Some("json") => RecordingFormat::Json,
        Some("har") => RecordingFormat::Har,
        _ => format,
    };
    // Everything again is what `record-all` is for.
    let keep = vcr == VcrMode::RecordNew;
    Ok(Some(RecordInto {
        format,
        file: Some((cassette.clone(), keep)),
        ..into
    }))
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

    let registry = Arc::new(registry);
    if options.watch
        && let Some(directory) = options.mocks.clone().or_else(|| options.mock_file.clone())
    {
        ferrimock_ops::watch(Path::new(&directory), Arc::clone(&registry))?;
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

    let matcher = MockMatcher::new((*registry).clone());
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
    crate::say!("{}", ui::success(&proxy.url()));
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

    if options.forward {
        crate::say!(
            "{}",
            ui::kv(
                "use",
                &format!("HTTP_PROXY={0} HTTPS_PROXY={0}", proxy.url())
            )
        );
    }
    crate::say!("{}", ui::dim("  Ctrl-C stops"));
}
