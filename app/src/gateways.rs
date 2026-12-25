// Copyright © 2016-2026 The SENTIENT Authors

//! The gateways on one computer as the window lists them: each one's state
//! (sentient_installer_core::gateway_many) with the name the person gave
//! it, here and on a server (the agent's `gateway-list-json`).
//!
//! A name is what an install was given (a label on the container), or what
//! Rename set since: gateway-names.json beside the installation record,
//! the same for everyone who opens this computer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sentient_installer_core::gateway::{self, Offer, Status, CONTAINER};
use sentient_installer_core::gateway_many::{self as many, More};
use sentient_installer_core::progress::{Progress, ProgressFn};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub name: String,
    pub status: Status,
    pub more: More,
    /// Recorded as managed here (crate::gateway_record).
    pub recorded: bool,
}

impl Item {
    pub fn id(&self) -> String {
        self.status.id()
    }

    /// Updated and changed from here: ours, or the gateway's own service.
    pub fn is_managed(&self) -> bool {
        self.status.managed || self.recorded || gateway::packaged_service(&self.status)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct List {
    pub items: Vec<Item>,
    /// The next free port for a further gateway's local page.
    pub next_port: u16,
    /// What an install could use here (the words of `gateway-status`).
    pub docker: bool,
    pub native: String,
    /// The older Python gateway's container, and its image.
    pub legacy: Option<String>,
    pub legacy_image: Option<String>,
}

impl List {
    pub fn get(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.id() == id)
    }

    pub fn native(&self) -> Option<&Item> {
        self.items.iter().find(|i| i.status.container.is_none())
    }

    /// The gateways `offer` can go to now: older than it, and updated from
    /// here (gateway::offer_blocker).
    pub fn updatable(&self, offer: &Offer, windows: bool) -> Vec<&Item> {
        self.items.iter().filter(|i| i.status.version.as_deref().is_some_and(|v| sentient_installer_core::releases::is_newer(&offer.version, v, false)) && gateway::offer_blocker(&i.status, offer, windows).is_none()).collect()
    }

    /// Why `name` cannot be used for another gateway: (it is empty) or one
    /// has it, or would run as the same container. `but`: the gateway that
    /// is renamed.
    pub fn name_taken(&self, name: &str, but: Option<&str>) -> bool {
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        self.items.iter().any(|i| but != Some(i.id().as_str()) && (same(&i.name, name) || (but.is_none() && i.id() == many::container_for(name))))
    }
}

/// A Status from a `gateway-status` line's values.
pub(crate) fn status_of(get: &dyn Fn(&str) -> String) -> Status {
    let some = |k: &str| Some(get(k)).filter(|v| !v.is_empty());
    let kind = get("kind");
    Status {
        installed: get("installed") == "true",
        version: some("version"),
        running: get("running") == "true",
        host: some("host"),
        port: get("port").parse().ok(),
        page_url: some("page").filter(|p| p != "off"),
        container: some("container").filter(|_| kind == "docker"),
        managed: get("managed") == "true",
        service: some("service"),
        process: some("process"),
        image: some("image"),
        compose_project: some("project"),
        compose_dir: some("compose"),
        volumes: get("volumes").split(',').filter(|v| !v.is_empty()).map(str::to_string).collect(),
        program: some("program"),
        package: some("package"),
        config_unreadable: get("unreadable") == "true",
        legacy: some("legacy"),
        legacy_image: some("legacy_image"),
        title: None,
    }
}

impl List {
    /// From a `gateway-status` line's values: the one gateway it names.
    pub fn of_line(get: &dyn Fn(&str) -> String) -> Self {
        let s = status_of(get);
        let items = if s.installed { vec![Item { name: name_of(&s, &BTreeMap::new()), recorded: get("recorded") == "true", more: More::default(), status: Status { legacy: None, legacy_image: None, ..s.clone() } }] } else { Vec::new() };
        List { next_port: many::free_page_port(&[s.clone()]), docker: get("docker") == "true", native: get("native"), legacy: s.legacy, legacy_image: s.legacy_image, items }
    }
}

impl List {
    /// The values of a `gateway-status` line for `item` (None: no gateway
    /// is shown), as [`status_of`] and the server's pages read them.
    pub fn line_of(&self, item: Option<&Item>) -> std::collections::HashMap<String, String> {
        let none = Status::default();
        let s = item.map_or(&none, |i| &i.status);
        let t = |v: &Option<String>| v.clone().unwrap_or_default();
        [
            ("installed", s.installed.to_string()),
            ("version", t(&s.version)),
            ("running", s.running.to_string()),
            ("host", t(&s.host)),
            ("port", s.port.map(|p| p.to_string()).unwrap_or_default()),
            ("page", s.page_url.clone().unwrap_or_else(|| "off".into())),
            ("container", t(&s.container)),
            ("managed", s.managed.to_string()),
            ("kind", s.kind().to_string()),
            ("service", t(&s.service)),
            ("process", t(&s.process)),
            ("image", t(&s.image)),
            ("compose", t(&s.compose_dir)),
            ("project", t(&s.compose_project)),
            ("volumes", s.volumes.join(",")),
            ("program", t(&s.program)),
            ("package", t(&s.package)),
            ("recorded", item.is_some_and(|i| i.recorded).to_string()),
            ("unreadable", s.config_unreadable.to_string()),
            ("legacy", t(&self.legacy)),
            ("legacy_image", t(&self.legacy_image)),
            ("docker", self.docker.to_string()),
            ("native", self.native.clone()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }
}

fn names_file() -> std::path::PathBuf {
    crate::installation::record_path().with_file_name("gateway-names.json")
}

fn names() -> BTreeMap<String, String> {
    std::fs::read_to_string(names_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_names(n: &BTreeMap<String, String>) -> Result<(), String> {
    crate::self_install::write_record(&names_file(), &serde_json::to_string_pretty(n).map_err(|e| e.to_string())?)
}

/// The name shown for `s`: Rename's, the install's, else what it runs as.
fn name_of(s: &Status, names: &BTreeMap<String, String>) -> String {
    let id = s.id();
    if let Some(n) = names.get(&id).or(s.title.as_ref()).filter(|n| !n.trim().is_empty()) {
        return n.clone();
    }
    match s.container.as_deref() {
        Some(c) if c != CONTAINER => c.to_string(),
        _ => "Sentient Gateway".into(),
    }
}

/// `s` as the list has it (its settings read by `more`).
fn item(s: Status, more: More, names: &BTreeMap<String, String>, record: Option<&crate::gateway_record::GatewayRecord>) -> Item {
    let mut s = s;
    if s.host.is_none() && more.host.is_some() {
        (s.host, s.port) = (more.host.clone(), more.port);
    }
    Item { name: name_of(&s, names), recorded: record.is_some_and(|r| r.is(&s)), more, status: s }
}

/// The gateways here. `more`: a gateway's settings in short (None: not read
/// this time). Blocking.
pub fn list(more: &dyn Fn(&Status) -> More) -> List {
    sentient_installer_core::distro::gateway_docker::set_cache_dir(crate::updates::prefs_dir());
    let all = many::all();
    let (names, record) = (names(), crate::gateway_record::load());
    let legacy = many::on(None, gateway::status);
    let can = (!cfg!(windows)).then(gateway::can_run);
    List {
        next_port: many::free_page_port(&all),
        docker: can.as_ref().is_some_and(|c| c.docker),
        native: can.as_ref().map(|c| sentient_installer_core::gateway_package::to_word(&c.native)).unwrap_or_default(),
        legacy: legacy.legacy,
        legacy_image: legacy.legacy_image,
        items: all.into_iter().map(|s| { let m = more(&s); item(s, m, &names, record.as_ref()) }).collect(),
    }
}

/// The gateways here with their names, and nothing about an install.
/// Blocking, and cheaper than [`list`].
pub fn brief() -> List {
    sentient_installer_core::distro::gateway_docker::set_cache_dir(crate::updates::prefs_dir());
    let (names, record) = (names(), crate::gateway_record::load());
    let legacy = many::on(None, gateway::status);
    List { legacy: legacy.legacy, legacy_image: legacy.legacy_image, items: many::all().into_iter().map(|s| item(s, More::default(), &names, record.as_ref())).collect(), ..List::default() }
}

/// What an uninstall that includes the gateway removes: the only one, or of
/// several those managed here (one started outside stays).
pub fn to_uninstall() -> Vec<Item> {
    let l = brief().items;
    if l.len() > 1 { l.into_iter().filter(Item::is_managed).collect() } else { l }
}

/// Rename the gateway `id`: only the name shown changes.
pub fn rename(id: &str, name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        return Err(t!("Give the gateway a name of up to 60 characters.").into());
    }
    let all = List { items: many::all().into_iter().map(|s| item(s, More::default(), &names(), None)).collect(), ..List::default() };
    if all.get(id).is_none() {
        return Err(format!("There is no gateway {id} here any more."));
    }
    if all.name_taken(name, Some(id)) {
        return Err(t!("A gateway here already has this name.").into());
    }
    let mut n = names();
    n.insert(id.to_string(), name.to_string());
    save_names(&n)?;
    Ok(name.to_string())
}

/// After a removal: what was kept about that gateway goes (never another
/// one's record).
pub fn forget(s: &Status) {
    if crate::gateway_record::load().is_some_and(|r| r.kind == s.kind() && r.name == s.id()) {
        let _ = crate::gateway_record::save(None);
    }
    let mut n = names();
    if n.remove(&s.id()).is_some() {
        let _ = save_names(&n);
    }
}

/// After "Take it over": `old` runs as another container now; its name goes
/// with it.
pub fn moved(old: &str) {
    let mut n = names();
    if let Some(name) = n.remove(old) {
        // The label the takeover left says which one it became.
        if let Some(s) = many::all().into_iter().find(|s| s.title.as_deref() == Some(old)) {
            n.insert(s.id(), name);
        }
        let _ = save_names(&n);
    }
}

/// Remove the gateway asked for (many::on), and what was kept about it.
pub fn remove(sink: &ProgressFn, keep: bool, image: bool) -> Result<String, String> {
    let s = gateway::status();
    let msg = gateway::remove(sink, keep, image)?;
    forget(&s);
    Ok(msg)
}

/// Update these gateways one after the other, so only one is down at a
/// time. One that fails runs on as it was, and the next is still updated.
pub fn update_each(sink: &ProgressFn, offer: &Offer, ids: &[String]) -> Result<(), String> {
    let mut failed = Vec::new();
    for id in ids {
        // The last message counts for all of them.
        let s2 = sink.clone();
        let quiet: ProgressFn = std::sync::Arc::new(move |p| match p {
            Progress::Done { message } => s2(Progress::Log { line: message }),
            p => s2(p),
        });
        sink(Progress::Log { line: format!("Gateway {id}") });
        // One that was stopped is stopped again on its new version.
        let ran = many::on(Some(id), gateway::status).running;
        let r = gateway::update_one(&quiet, offer, Some(id)).and_then(|_| if ran { Ok(()) } else { many::on(Some(id), || gateway::control(&quiet, "stop")) });
        if let Err(e) = r {
            sink(Progress::Log { line: format!("{id}: {e}") });
            failed.push(format!("{id}: {e}"));
        }
    }
    if !failed.is_empty() {
        return Err(failed.join("\n"));
    }
    sink(Progress::Done { message: format!("{} gateways are on {}.", ids.len(), offer.version) });
    Ok(())
}

/// `args` for the gateway `id`. A job name of its own: an agent from
/// before several gateways refuses it, where it would pass over an option
/// and act on another gateway.
pub fn one(id: Option<&str>, args: Vec<String>) -> Vec<String> {
    match id {
        Some(id) => ["gateway-one".to_string(), id.to_string()].into_iter().chain(args).collect(),
        None => args,
    }
}

/// The job inside [`one`] (else `args` itself).
pub fn inner(args: &[String]) -> &[String] {
    if args.first().is_some_and(|a| a == "gateway-one") { args.get(2..).unwrap_or_default() } else { args }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn docker(name: &str, v: &str, managed: bool, title: Option<&str>) -> Status {
        Status { installed: true, container: Some(name.into()), managed, version: Some(v.into()), title: title.map(str::to_string), ..Status::default() }
    }

    fn sample() -> List {
        let native = Status { installed: true, service: Some("sentient-gateway.service".into()), package: Some("sentient-gateway".into()), version: Some("4.19.1".into()), ..Status::default() };
        let names = BTreeMap::from([("sentient-gateway-water".to_string(), "Water plant".to_string())]);
        let items = [native, docker("sentient-gateway-water", "4.19.0", true, Some("Water")), docker("sentient-gateway-oven", "4.18.7", true, Some("Oven")), docker("st-gateway-7f3a21", "4.18.7", false, None)];
        List { items: items.into_iter().map(|s| item(s, More::default(), &names, None)).collect(), ..List::default() }
    }

    #[test]
    fn names_and_who_has_them() {
        let l = sample();
        assert_eq!(l.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["Sentient Gateway", "Water plant", "Oven", "st-gateway-7f3a21"]);
        assert!(l.name_taken(" water PLANT ", None) && l.name_taken("oven!", None) && !l.name_taken("Packing hall", None));
        // Its own name again is no clash; the container's stem is not a name.
        assert!(!l.name_taken("Water plant", Some("sentient-gateway-water")));
        assert!(l.name_taken("Oven", Some("sentient-gateway-water")));
        assert_eq!(l.native().unwrap().id(), "sentient-gateway.service");
        assert_eq!(l.get("st-gateway-7f3a21").map(|i| i.is_managed()), Some(false));
        assert!(l.items[0].is_managed());
    }

    #[test]
    fn only_ours_and_older_are_updated() {
        let o = Offer::of_tag("4.19.1".into());
        let ids: Vec<String> = sample().updatable(&o, false).iter().map(|i| i.id()).collect();
        assert_eq!(ids, ["sentient-gateway-water", "sentient-gateway-oven"]);
    }

    #[test]
    fn a_list_round_trips_and_carries_no_token() {
        let mut l = sample();
        l.items[0].more.token_sha256 = Some("ab".into());
        let t = serde_json::to_string(&l).unwrap();
        assert_eq!(serde_json::from_str::<List>(&t).unwrap(), l);
        // From a newer or older agent: what is missing is empty.
        assert_eq!(serde_json::from_str::<List>(r#"{"items":[{"name":"A","new":1}]}"#).unwrap().items[0].name, "A");
    }

    #[test]
    fn a_gateway_as_a_status_line_and_back() {
        let l = List { docker: true, native: "deb".into(), legacy: Some("old".into()), ..sample() };
        for i in &l.items {
            let kv = l.line_of(Some(i));
            let s = status_of(&|k| kv.get(k).cloned().unwrap_or_default());
            assert_eq!(s, Status { legacy: Some("old".into()), title: None, ..i.status.clone() });
        }
        let kv = l.line_of(None);
        assert_eq!((kv["installed"].as_str(), kv["docker"].as_str(), kv["native"].as_str()), ("false", "true", "deb"));
    }

    #[test]
    fn a_job_for_one_gateway() {
        let a = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let j = one(Some("gw-b"), a(&["gateway-remove", "--delete-data"]));
        assert_eq!(j, a(&["gateway-one", "gw-b", "gateway-remove", "--delete-data"]));
        assert_eq!(inner(&j), &a(&["gateway-remove", "--delete-data"])[..]);
        assert_eq!(one(None, a(&["gateway-remove"])), a(&["gateway-remove"]));
        assert_eq!(inner(&a(&["gateway-remove"])), &a(&["gateway-remove"])[..]);
    }
}
