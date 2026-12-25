// Copyright © 2016-2026 The SENTIENT Authors

//! Several gateways on one computer: which one a call is about, the list of
//! them, and what a further one must not share with the others (its name,
//! its access token, its local page's port).
//!
//! A gateway's id is its container's name, its systemd unit's name, or the
//! path of a plain program; the Windows service's is `SentientGateway`.
//! Only one can be native (the package installs one service); the rest are
//! containers. On Windows there is one.

use std::cell::RefCell;

use serde::{Deserialize, Serialize};

use crate::gateway::{Status, CONTAINER, UI_PORT};

/// The id of the gateway installed as the Windows service.
pub const WINDOWS_ID: &str = "SentientGateway";

/// The unit the gateway's Linux package installs.
pub const NATIVE_ID: &str = "sentient-gateway.service";

/// A container the Platform Manager started: this label, and the name it
/// was given ([`LABEL_NAME`]). The container `sentient-gateway` counts
/// without them (it had none before 0.9.32).
pub const LABEL_MANAGED: &str = "com.sentient.platform-manager.gateway";
pub const LABEL_NAME: &str = "com.sentient.platform-manager.gateway-name";

thread_local! {
    static TARGET: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Run `f` for the gateway `id`: everything in crate::gateway that looks a
/// gateway up (its status, control, update, removal, settings) sees that
/// one only, and none when it is not there. Never another one instead.
pub fn on<T>(id: Option<&str>, f: impl FnOnce() -> T) -> T {
    let _back = enter(id);
    f()
}

/// [`on`] until the guard goes (this thread).
#[must_use]
pub fn enter(id: Option<&str>) -> Back {
    Back(TARGET.with(|t| t.replace(id.map(str::to_string))))
}

pub struct Back(Option<String>);

impl Drop for Back {
    fn drop(&mut self) {
        TARGET.with(|t| *t.borrow_mut() = self.0.take());
    }
}

/// The gateway asked for ([`on`]); None: the one there is, as with a
/// single gateway.
pub fn target() -> Option<String> {
    TARGET.with(|t| t.borrow().clone())
}

/// `id` is the gateway asked for, or none was named.
pub fn is_target(id: &str) -> bool {
    TARGET.with(|t| t.borrow().as_deref().is_none_or(|t| t == id))
}

impl Status {
    /// See the module's note. Empty: not installed.
    pub fn id(&self) -> String {
        self.container
            .clone()
            .or_else(|| self.service.clone())
            .or_else(|| self.process.clone())
            .unwrap_or_else(|| if self.installed { WINDOWS_ID.into() } else { String::new() })
    }

    /// The local page's port.
    pub fn page_port(&self) -> Option<u16> {
        self.page_url.as_deref()?.trim_end_matches('/').rsplit(':').next()?.parse().ok()
    }
}

/// Every gateway on this computer: the native one first, then the
/// containers by name.
pub fn all() -> Vec<Status> {
    let docker = crate::distro::gateway_docker::statuses();
    #[cfg(windows)]
    {
        let s = on(Some(WINDOWS_ID), crate::gateway::status);
        if s.installed { vec![s] } else { docker.into_iter().take(1).collect() }
    }
    #[cfg(not(windows))]
    {
        let native = on(None, crate::distro::gateway_native::status);
        native.installed.then_some(native).into_iter().chain(docker).collect()
    }
}

/// What the list shows of one beside its status, without a secret.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct More {
    /// Connected to SENTIENT now (None: not known).
    pub connected: Option<bool>,
    pub connectors: Option<usize>,
    /// SHA-256 of its access token.
    pub token_sha256: Option<String>,
    /// Where it sends, as its settings say (a container's status knows only
    /// some of the ways to set it).
    pub host: Option<String>,
    pub port: Option<u16>,
}

impl More {
    pub fn of(s: &crate::gateway_settings::GwSettings) -> Self {
        // Nothing could be read: nothing is claimed (no settings file yet,
        // but its folder read: no connectors).
        let read = s.source != "none" || s.config_path.is_some();
        More { connected: s.connected, connectors: read.then_some(s.connectors.len()), token_sha256: s.conn.token_sha256.clone(), host: s.conn.host.clone(), port: s.conn.port }
    }

    pub fn read(s: &Status) -> Self {
        on(Some(&s.id()), || More::of(&crate::gateway_settings::read(s)))
    }
}

/// A name as part of a container's: `Packing hall 2` → `packing-hall-2`.
/// Empty when nothing of it can be used.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_end_matches('-').chars().take(40).collect();
    out.trim_end_matches('-').to_string()
}

/// The container a gateway of this name gets: `sentient-gateway-<slug>`,
/// and plain `sentient-gateway` for "Sentient Gateway" (or no name).
pub fn container_for(name: &str) -> String {
    match slug(name).as_str() {
        "" | "sentient-gateway" | "gateway" => CONTAINER.to_string(),
        s => format!("{CONTAINER}-{s}"),
    }
}

/// The start of its volumes' names: `st-gw`, `st-gw-packing-hall`.
pub fn volume_stem(container: &str) -> String {
    container.strip_prefix(CONTAINER).map(|rest| format!("st-gw{rest}")).unwrap_or_else(|| format!("st-gw-{container}"))
}

/// The local page's port for another gateway: the first from 8642 up that
/// no gateway here has and nothing listens on.
pub fn free_page_port(others: &[Status]) -> u16 {
    next_port(&others.iter().filter_map(Status::page_port).collect::<Vec<_>>(), &port_free)
}

fn next_port(taken: &[u16], free: &dyn Fn(u16) -> bool) -> u16 {
    (UI_PORT..UI_PORT + 200).find(|p| !taken.contains(p) && free(*p)).unwrap_or(UI_PORT)
}

/// Nothing listens on this TCP port here.
pub fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() && std::net::TcpListener::bind(("0.0.0.0", port)).is_ok()
}

/// Why a further gateway cannot be installed with this container, token and
/// page port beside `others` (None: it can). `label`: how a gateway is
/// named to the person.
pub fn conflict(others: &[(Status, More)], container: Option<&str>, token: &str, page_port: Option<u16>, free: &dyn Fn(u16) -> bool) -> Option<String> {
    if let Some(c) = container {
        if others.iter().any(|(s, _)| s.id() == c) {
            return Some(format!("A gateway on this computer already runs as {c}: give this one another name."));
        }
    } else if let Some((s, _)) = others.iter().find(|(s, _)| s.container.is_none()) {
        return Some(format!("A native gateway is here already ({}): the gateway's package installs one service, so a further gateway runs in Docker.", s.id()));
    }
    let hash = crate::gateway_settings::sha256_hex(token.trim());
    if let Some((s, _)) = others.iter().find(|(_, m)| m.token_sha256.as_deref() == Some(hash.as_str())) {
        return Some(format!("The gateway {} already uses this access token: two gateways with one token keep disconnecting each other. Add another gateway device in SENTIENT and use its token.", s.id()));
    }
    let p = page_port?;
    if let Some((s, _)) = others.iter().find(|(s, _)| s.page_port() == Some(p)) {
        return Some(format!("The gateway {} already has its local page on port {p}.", s.id()));
    }
    (!free(p)).then(|| format!("Port {p} is in use on this computer: choose another one for the local page."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn docker(name: &str, page: Option<&str>) -> Status {
        Status { installed: true, container: Some(name.into()), page_url: page.map(str::to_string), ..Status::default() }
    }

    #[test]
    fn a_target_holds_for_its_call_only() {
        assert_eq!(target(), None);
        assert!(is_target("anything"));
        on(Some("a"), || {
            assert!(is_target("a") && !is_target("b"));
            on(Some("b"), || assert!(is_target("b") && !is_target("a")));
            assert_eq!(target().as_deref(), Some("a"));
            on(None, || assert!(is_target("b")));
        });
        assert_eq!(target(), None);
        // Also when the call ends badly.
        let _ = std::panic::catch_unwind(|| on(Some("x"), || panic!("on purpose")));
        assert_eq!(target(), None);
    }

    #[test]
    fn names_of_a_gateway() {
        assert_eq!(container_for("Packing hall 2"), "sentient-gateway-packing-hall-2");
        assert_eq!(container_for("  --Öfen/Linie_3 "), "sentient-gateway-fen-linie-3");
        for plain in ["", "Sentient Gateway", "ライン"] {
            assert_eq!(container_for(plain), "sentient-gateway");
        }
        assert_eq!(volume_stem("sentient-gateway"), "st-gw");
        assert_eq!(volume_stem("sentient-gateway-water-plant"), "st-gw-water-plant");
        assert!(slug(&"x".repeat(90)).len() <= 40);
    }

    #[test]
    fn the_next_page_port() {
        assert_eq!(next_port(&[], &|_| true), 8642);
        assert_eq!(next_port(&[8642, 8643], &|p| p != 8644), 8645);
        assert_eq!(docker("a", Some("http://127.0.0.1:8643/")).page_port(), Some(8643));
        assert_eq!(docker("a", None).page_port(), None);
    }

    #[test]
    fn what_two_gateways_must_not_share() {
        let token = crate::gateway_settings::sha256_hex("tok1");
        let native = Status { installed: true, service: Some("sentient-gateway.service".into()), page_url: Some("http://127.0.0.1:8642/".into()), ..Status::default() };
        let others = [(native, More { token_sha256: Some(token), ..More::default() }), (docker("sentient-gateway-water", Some("http://127.0.0.1:8643/")), More::default())];
        let c = |container, token, port| conflict(&others, container, token, port, &|p| p != 9000);
        assert_eq!(c(Some("sentient-gateway-oven"), "tok2", Some(8644)), None);
        assert!(c(Some("sentient-gateway-water"), "tok2", Some(8644)).unwrap().contains("another name"));
        assert!(c(Some("sentient-gateway-oven"), "tok1", Some(8644)).unwrap().contains("access token"));
        assert!(!c(Some("sentient-gateway-oven"), "tok1", None).unwrap().contains("tok1"));
        assert!(c(Some("sentient-gateway-oven"), "tok2", Some(8643)).unwrap().contains("8643"));
        assert!(c(Some("sentient-gateway-oven"), "tok2", Some(9000)).unwrap().contains("in use"));
        assert!(c(None, "tok2", None).unwrap().contains("native gateway is here already"));
        assert_eq!(conflict(&others[1..], None, "tok2", Some(8642), &|_| true), None);
    }
}
