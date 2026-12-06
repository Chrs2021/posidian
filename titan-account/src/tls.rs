//! TLS for HTTPS (Google, CalDAV): rustls (ring) with the Mozilla roots built in, and the roots in
//! the PEM file TITAN_MAIL_CA names (a test server's own CA).

use rustls::{ClientConfig, RootCertStore};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

pub fn config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let mut roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        if let Ok(path) = std::env::var("TITAN_MAIL_CA") {
            use rustls::pki_types::{CertificateDer, pem::PemObject};
            if let Ok(certs) = CertificateDer::pem_file_iter(&path) {
                for c in certs.flatten() {
                    let _ = roots.add(c);
                }
            }
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Arc::new(ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().expect("TLS versions").with_root_certificates(roots).with_no_client_auth())
    })
    .clone()
}

/// an HTTP agent: our TLS, timeouts, a plain user agent. Redirects aren't followed: the library
/// would turn a redirected WebDAV request (PROPFIND, REPORT, PUT) into a GET; dav.rs follows them
pub fn agent(name: &str) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .tls_config(config())
        .timeout_connect(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .user_agent(&format!("{name}/0.1"))
        .redirects(0)
        .build()
}
