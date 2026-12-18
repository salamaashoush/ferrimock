//! On-the-fly TLS certificate authority for HTTPS `CONNECT` MITM proxying.
//!
//! Generates (or loads from disk) an ECDSA P-256 Root CA using `rcgen` backed
//! by AWS-LC and mints LRU-cached leaf [`rustls::ServerConfig`]s per hostname
//! or IP literal with proper SAN extensions and ALPN (`h2`, `http/1.1`).

use super::tls::{crypto_provider, ensure_crypto_provider};
use lru::LruCache;
use parking_lot::Mutex;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SanType, string::Ia5String,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::net::IpAddr;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;

/// Default maximum number of minted leaf [`rustls::ServerConfig`]s kept in the
/// LRU cache.
const LEAF_CACHE_CAPACITY: usize = 512;

/// Filename for the persisted Root CA certificate (PEM).
pub const CA_CERT_FILENAME: &str = "ca-cert.pem";

/// Filename for the persisted Root CA private key (PEM).
pub const CA_KEY_FILENAME: &str = "ca-key.pem";

/// ALPN protocols offered on minted MITM leaf connections.
const ALPN: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// Local Certificate Authority used by the forward proxy to terminate TLS
/// inside HTTPS `CONNECT` tunnels.
pub struct MitmCa {
    ca_cert_pem: String,
    ca_cert_der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
    leaf_cache: Mutex<LruCache<String, Arc<rustls::ServerConfig>>>,
}

impl std::fmt::Debug for MitmCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MitmCa")
            .field("cached_leaves", &self.leaf_cache.lock().len())
            .finish_non_exhaustive()
    }
}

impl MitmCa {
    /// Generate an ephemeral in-memory ECDSA P-256 Root CA (ideal for tests
    /// and embedded runs).
    ///
    /// # Errors
    /// Fails if ECDSA key generation or self-signing fails.
    pub fn ephemeral() -> crate::Result<Self> {
        ensure_crypto_provider();
        let params = ca_params();
        let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| crate::mp_err!("failed to generate MITM CA key pair: {e}"))?;
        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| crate::mp_err!("failed to self-sign MITM CA certificate: {e}"))?;
        let ca_cert_pem = cert.pem();
        let ca_cert_der = cert.der().clone();
        let issuer = Issuer::new(params, key_pair);

        Ok(Self {
            ca_cert_pem,
            ca_cert_der,
            issuer,
            leaf_cache: Mutex::new(LruCache::new(cache_capacity())),
        })
    }

    /// Load a persistent Root CA from `dir/ca-cert.pem` and `dir/ca-key.pem`,
    /// or generate and persist a new one if either file does not yet exist.
    ///
    /// # Errors
    /// Fails on filesystem I/O errors or malformed PEM material.
    pub fn load_or_generate(dir: &Path) -> crate::Result<Self> {
        ensure_crypto_provider();
        let cert_path = dir.join(CA_CERT_FILENAME);
        let key_path = dir.join(CA_KEY_FILENAME);

        if cert_path.exists() && key_path.exists() {
            let ca_cert_pem = std::fs::read_to_string(&cert_path).map_err(|e| {
                crate::mp_err!("failed to read MITM CA cert {}: {e}", cert_path.display())
            })?;
            let key_pem = std::fs::read_to_string(&key_path).map_err(|e| {
                crate::mp_err!("failed to read MITM CA key {}: {e}", key_path.display())
            })?;

            let ca_cert_der =
                CertificateDer::from_pem_slice(ca_cert_pem.as_bytes()).map_err(|e| {
                    crate::mp_err!("failed to parse MITM CA cert {}: {e}", cert_path.display())
                })?;
            let key_pair = KeyPair::from_pem(&key_pem).map_err(|e| {
                crate::mp_err!("failed to parse MITM CA key {}: {e}", key_path.display())
            })?;
            let issuer = Issuer::new(ca_params(), key_pair);

            return Ok(Self {
                ca_cert_pem,
                ca_cert_der,
                issuer,
                leaf_cache: Mutex::new(LruCache::new(cache_capacity())),
            });
        }

        std::fs::create_dir_all(dir).map_err(|e| {
            crate::mp_err!("failed to create MITM CA directory {}: {e}", dir.display())
        })?;

        let params = ca_params();
        let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| crate::mp_err!("failed to generate MITM CA key pair: {e}"))?;
        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| crate::mp_err!("failed to self-sign MITM CA certificate: {e}"))?;
        let ca_cert_pem = cert.pem();
        let ca_key_pem = key_pair.serialize_pem();
        let ca_cert_der = cert.der().clone();

        std::fs::write(&cert_path, &ca_cert_pem).map_err(|e| {
            crate::mp_err!("failed to write MITM CA cert {}: {e}", cert_path.display())
        })?;
        write_private_key(&key_path, &ca_key_pem)?;

        let issuer = Issuer::new(params, key_pair);

        Ok(Self {
            ca_cert_pem,
            ca_cert_der,
            issuer,
            leaf_cache: Mutex::new(LruCache::new(cache_capacity())),
        })
    }

    /// PEM-encoded Root CA certificate to trust in clients (e.g.
    /// `reqwest::Certificate::from_pem`, `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`).
    pub fn ca_cert_pem(&self) -> &str {
        &self.ca_cert_pem
    }

    /// DER-encoded Root CA certificate.
    pub fn ca_cert_der(&self) -> &CertificateDer<'static> {
        &self.ca_cert_der
    }

    /// Return (minting and LRU-caching on demand) a [`rustls::ServerConfig`]
    /// presenting a leaf certificate signed by this CA for `host` (DNS name
    /// or IPv4/IPv6 literal).
    ///
    /// # Errors
    /// Fails if `host` is not a valid DNS name or IP address, or if leaf
    /// signing / rustls config assembly fails.
    pub fn cert_for_host(&self, host: &str) -> crate::Result<Arc<rustls::ServerConfig>> {
        let normalized = normalize_cert_host(host);
        if normalized.is_empty() {
            return Err(crate::mp_err!(
                "cannot mint MITM certificate for empty host"
            ));
        }

        let cached = self.leaf_cache.lock().get(&normalized).map(Arc::clone);
        if let Some(cached) = cached {
            return Ok(cached);
        }

        let config = self.mint_leaf_config(&normalized)?;
        self.leaf_cache.lock().put(normalized, Arc::clone(&config));
        Ok(config)
    }

    fn mint_leaf_config(&self, host: &str) -> crate::Result<Arc<rustls::ServerConfig>> {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host);
        params.distinguished_name = dn;

        let san = if let Ok(ip) = host.parse::<IpAddr>() {
            SanType::IpAddress(ip)
        } else {
            let dns = Ia5String::try_from(host.to_string()).map_err(|e| {
                crate::mp_err!("invalid DNS name '{host}' for MITM certificate: {e}")
            })?;
            SanType::DnsName(dns)
        };
        params.subject_alt_names = vec![san];

        let leaf_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| crate::mp_err!("failed to generate leaf key for '{host}': {e}"))?;
        let leaf_cert = params
            .signed_by(&leaf_key, &self.issuer)
            .map_err(|e| crate::mp_err!("failed to sign leaf cert for '{host}': {e}"))?;

        let key_der = PrivateKeyDer::try_from(leaf_key.serialize_der())
            .map_err(|e| crate::mp_err!("leaf key DER for '{host}' is not usable: {e}"))?;

        let chain = vec![leaf_cert.der().clone(), self.ca_cert_der.clone()];

        let mut server_config = rustls::ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| crate::mp_err!("invalid default TLS protocol versions: {e}"))?
            .with_no_client_auth()
            .with_single_cert(chain, key_der)
            .map_err(|e| crate::mp_err!("leaf cert and key mismatch for '{host}': {e}"))?;

        server_config.alpn_protocols = ALPN.iter().map(|p| p.to_vec()).collect();

        Ok(Arc::new(server_config))
    }
}

/// Deterministic parameters for the Ferrimock Root CA.
///
/// Keeping these fixed lets [`MitmCa::load_or_generate`] reconstruct an
/// [`Issuer`] from the persisted `ca-key.pem` without requiring an extra X.509
/// parser dependency while preserving identical issuer DN and key usages.
fn ca_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Ferrimock Local MITM CA");
    dn.push(DnType::OrganizationName, "Ferrimock");
    params.distinguished_name = dn;
    params
}

fn cache_capacity() -> NonZeroUsize {
    NonZeroUsize::new(LEAF_CACHE_CAPACITY).unwrap_or(NonZeroUsize::MIN)
}

/// Normalize a host or authority into the bare lowercase DNS name or IP literal
/// suitable for a leaf certificate SAN.
pub fn normalize_cert_host(raw: &str) -> String {
    let trimmed = raw.trim();
    // Bracketed IPv6 literal, possibly with `:port` suffix (e.g. `[::1]:443`).
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((ip, _)) = rest.split_once(']') {
            return ip.to_ascii_lowercase();
        }
        return rest.to_ascii_lowercase();
    }
    // Bare IPv6 literal without brackets (more than one ':').
    if trimmed.matches(':').count() > 1 {
        return trimmed.to_ascii_lowercase();
    }
    // Hostname or IPv4, possibly with `:port`.
    let host_only = trimmed
        .split_once(':')
        .map_or(trimmed, |(host, _)| host)
        .trim_end_matches('.');
    host_only.to_ascii_lowercase()
}

fn write_private_key(path: &Path, pem: &str) -> crate::Result<()> {
    std::fs::write(path, pem)
        .map_err(|e| crate::mp_err!("failed to write MITM CA key {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        let _ = std::fs::set_permissions(path, perms);
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn ephemeral_ca_mints_and_caches_dns_and_ip_leaves() {
        let ca = MitmCa::ephemeral().unwrap();
        assert!(ca.ca_cert_pem().contains("BEGIN CERTIFICATE"));

        let a1 = ca.cert_for_host("api.example.com").unwrap();
        let a2 = ca.cert_for_host("API.EXAMPLE.COM:443").unwrap();
        assert!(Arc::ptr_eq(&a1, &a2), "leaf config should be LRU cached");
        assert_eq!(
            a1.alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );

        let ip4 = ca.cert_for_host("127.0.0.1:8443").unwrap();
        let ip6 = ca.cert_for_host("[::1]:8443").unwrap();
        assert!(!Arc::ptr_eq(&ip4, &ip6));
    }

    #[tokio::test]
    async fn persisted_ca_reloads_and_passes_strict_tls_verification() {
        let dir = tempfile::tempdir().unwrap();
        let ca1 = MitmCa::load_or_generate(dir.path()).unwrap();
        let pem1 = ca1.ca_cert_pem().to_string();
        drop(ca1);

        // Reload from disk and mint a leaf cert for a custom hostname.
        let ca2 = MitmCa::load_or_generate(dir.path()).unwrap();
        assert_eq!(ca2.ca_cert_pem(), pem1);
        let server_cfg = ca2.cert_for_host("api.nonexistent.invalid").unwrap();

        // Build a strict rustls ClientConfig trusting ONLY the persisted CA PEM.
        let mut roots = rustls::RootCertStore::empty();
        let ca_der = CertificateDer::from_pem_slice(pem1.as_bytes()).unwrap();
        roots.add(ca_der).unwrap();
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(crypto_provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let (client_io, server_io) = tokio::io::duplex(4096);
        let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
        let connector = tokio_rustls::TlsConnector::from(client_cfg);

        let server_task = tokio::spawn(async move {
            let mut tls = acceptor.accept(server_io).await.unwrap();
            tls.write_all(b"verified").await.unwrap();
            tls.shutdown().await.unwrap();
        });

        let server_name =
            rustls::pki_types::ServerName::try_from("api.nonexistent.invalid").unwrap();
        let mut client_tls = connector.connect(server_name, client_io).await.unwrap();
        let mut buf = Vec::new();
        client_tls.read_to_end(&mut buf).await.unwrap();
        server_task.await.unwrap();
        assert_eq!(buf, b"verified");
    }
}
