// Copyright © 2016-2026 The SENTIENT Authors

//! HTTPS for downloads (PostgreSQL, TimescaleDB, the WSL image, release
//! manifests and payloads).
//!
//! Certificates are verified by the operating system, not against a list of
//! root CAs built into this program: Windows' certificate store (kept
//! current by Windows Update, which also fetches roots on demand), macOS's
//! keychain, or the distribution's CA bundle (ca-certificates) on Linux. An
//! organisation's own CAs — a TLS-inspecting proxy, an internal mirror —
//! work once they are in that store, and nothing here needs updating when
//! roots change. `HTTPS_PROXY`/`HTTP_PROXY`/`NO_PROXY` are honoured.

use std::sync::{Arc, OnceLock};

use rustls_platform_verifier::BuilderVerifierExt;

/// The TLS configuration with the platform verifier, built once.
fn tls_config() -> Option<Arc<rustls::ClientConfig>> {
    static CONFIG: OnceLock<Option<Arc<rustls::ClientConfig>>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .ok()?
                .with_platform_verifier()
                .ok()?
                .with_no_client_auth();
            Some(Arc::new(config))
        })
        .clone()
}

/// An agent for requests to the internet.
pub fn agent() -> ureq::Agent {
    let builder = ureq::AgentBuilder::new().try_proxy_from_env(true);
    match tls_config() {
        Some(config) => builder.tls_config(config),
        // Only if the platform verifier cannot start at all: ureq's own roots.
        None => builder,
    }
    .build()
}

/// A builder for requests to this computer (SENTIENT, its databases): never
/// through the network's proxy (`HTTP_PROXY`). A proxy answers for 127.0.0.1
/// too, with a page of its own, so a stopped SENTIENT looked as if it ran.
pub fn local() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new().try_proxy_from_env(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn platform_verifier_starts() {
        assert!(super::tls_config().is_some());
    }

    /// A proxy that answers every request, and a port where nothing runs.
    #[test]
    fn this_computer_is_not_asked_through_the_proxy() {
        use std::io::{Read, Write};
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", proxy.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut s in proxy.incoming().flatten() {
                let _ = s.read(&mut [0; 1024]);
                let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let before = std::env::var_os("ALL_PROXY");
        std::env::set_var("ALL_PROXY", &url);
        let through = ureq::AgentBuilder::new().try_proxy_from_env(true).build().get(&format!("http://127.0.0.1:{closed}/")).call();
        let running = crate::native::http_answers(closed);
        match before {
            Some(v) => std::env::set_var("ALL_PROXY", v),
            None => std::env::remove_var("ALL_PROXY"),
        }
        assert!(matches!(through, Err(ureq::Error::Status(403, _))), "the proxy answers: {through:?}");
        assert!(!running);
    }
}
