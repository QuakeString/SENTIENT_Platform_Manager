// Copyright © 2016-2026 The SENTIENT Authors

//! Changing an installation's settings after install: the catalog's SENTIENT
//! environment settings (crate::catalog) and PostgreSQL's parameters.
//!
//! The values live in the installation record: SENTIENT settings in
//! `stack.tuning.extra_env`, which every engine writes last so it wins over
//! derived values, and PostgreSQL's in `stack.pg`. Applying writes the
//! engine's configuration, restarts what changed and waits for SENTIENT to
//! answer; if it does not within three minutes, the previous settings are
//! applied again.

use std::collections::HashMap;

use sentient_installer_core::distro::{DeployConfig, docker_ops};
use sentient_installer_core::native;
use sentient_installer_core::progress::{Progress, ProgressFn};
use sentient_installer_core::stack::{EnvVar, PgTuning};

use crate::catalog::{self, PG_PREFIX};
use crate::installation::{Engine, InstallationRecord};

const LICENSE_SERVER_URL: &str = "LICENSE_SERVER_URL";

/// SENTIENT's own ports, set on the installation itself (not environment):
/// `port:http` and the rest.
pub const PORTS: [(&str, &str); 5] = [
    ("port:http", "Web (HTTP)"),
    ("port:mqtt", "MQTT"),
    ("port:mqtts", "MQTT over TLS"),
    ("port:coap", "CoAP"),
    ("port:coaps", "CoAP over DTLS"),
];

/// The label of one of [`PORTS`] (by its key) in the current language; the
/// key itself when it is not one of them.
pub fn port_label(key: &str) -> &str {
    match key {
        "port:http" => t!("Web (HTTP)"),
        "port:mqtt" => "MQTT",
        "port:mqtts" => t!("MQTT over TLS"),
        "port:coap" => "CoAP",
        "port:coaps" => t!("CoAP over DTLS"),
        _ => key,
    }
}

fn port_of(stack: &DeployConfig, key: &str) -> u16 {
    match key {
        "port:http" => stack.http_port,
        "port:mqtt" => stack.mqtt_port,
        "port:mqtts" => stack.mqtts_port,
        "port:coap" => stack.coap_port,
        "port:coaps" => stack.coaps_port,
        _ => 0,
    }
}

fn set_port(stack: &mut DeployConfig, key: &str, port: u16) {
    match key {
        "port:http" => stack.http_port = port,
        "port:mqtt" => stack.mqtt_port = port,
        "port:mqtts" => stack.mqtts_port = port,
        "port:coap" => stack.coap_port = port,
        "port:coaps" => stack.coaps_port = port,
        _ => {}
    }
}

/// In a values file for the root job, an added variable is `custom:<NAME>`.
pub const CUSTOM_PREFIX: &str = "custom:";

/// Split a values file into catalog values and added variables (None when
/// it names none: they are left as they are).
pub fn split_custom(mut values: HashMap<String, String>) -> (HashMap<String, String>, Option<Vec<(String, String)>>) {
    let keys: Vec<String> = values.keys().filter(|k| k.starts_with(CUSTOM_PREFIX)).cloned().collect();
    if keys.is_empty() {
        return (values, None);
    }
    let custom = keys.into_iter().filter_map(|k| values.remove(&k).map(|v| (k[CUSTOM_PREFIX.len()..].to_string(), v))).collect();
    (values, Some(custom))
}

/// Variables set on this installation that the catalog does not know
/// ("Add a variable"): name → value.
pub fn custom(record: &InstallationRecord) -> Vec<(String, String)> {
    let catalog: Vec<String> = catalog::groups().into_iter().flat_map(|g| g.settings).map(|s| s.env).collect();
    record.stack.tuning.extra_env.iter().filter(|e| !catalog.contains(&e.name)).map(|e| (e.name.clone(), e.value.clone())).collect()
}

/// `stack` with its catalog-less variables replaced by `vars`.
pub fn with_custom(stack: &DeployConfig, vars: &[(String, String)]) -> DeployConfig {
    let catalog: Vec<String> = catalog::groups().into_iter().flat_map(|g| g.settings).map(|s| s.env).collect();
    let mut st = stack.clone();
    st.tuning.extra_env.retain(|e| catalog.contains(&e.name));
    for (name, value) in vars {
        let name = name.trim();
        if !name.is_empty() && !catalog.iter().any(|c| c == name) {
            st.tuning.extra_env.push(EnvVar { name: name.to_string(), value: value.clone() });
        }
    }
    st
}

/// Whether a name can be an environment variable SENTIENT reads.
pub fn valid_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The values set on this installation, by catalog name (`pg:` names for
/// PostgreSQL). Settings left at their default are absent.
pub fn current(record: &InstallationRecord) -> HashMap<String, String> {
    let st = &record.stack;
    let mut values: HashMap<String, String> =
        st.tuning.extra_env.iter().map(|e| (e.name.clone(), e.value.clone())).collect();
    for (name, value) in st.pg.settings() {
        values.insert(format!("{PG_PREFIX}{name}"), value);
    }
    if !st.license_server_url.is_empty() {
        values.insert(LICENSE_SERVER_URL.into(), st.license_server_url.clone());
    }
    for (key, _) in PORTS {
        values.insert(key.to_string(), port_of(st, key).to_string());
    }
    values
}

/// `stack` with the catalog settings replaced by `values` (name → value; a
/// missing or empty value means the default). Variables outside the catalog
/// that were already set are kept.
pub fn with_values(stack: &DeployConfig, values: &HashMap<String, String>) -> DeployConfig {
    let catalog: Vec<String> = catalog::groups().into_iter().flat_map(|g| g.settings).map(|s| s.env).collect();
    let set = |name: &str| values.get(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let mut st = stack.clone();
    st.tuning.extra_env.retain(|e| !catalog.contains(&e.name));
    let pg_default = PgTuning::default();
    st.pg = PgTuning {
        pg_max_connections: set("pg:max_connections").and_then(|v| v.parse().ok()).unwrap_or(pg_default.pg_max_connections),
        pg_shared_buffers: set("pg:shared_buffers").unwrap_or(pg_default.pg_shared_buffers),
        pg_work_mem: set("pg:work_mem").unwrap_or(pg_default.pg_work_mem),
        pg_effective_cache_size: set("pg:effective_cache_size").unwrap_or(pg_default.pg_effective_cache_size),
    };
    st.license_server_url = set(LICENSE_SERVER_URL).unwrap_or_else(|| DeployConfig::default().license_server_url);
    for (key, _) in PORTS {
        if let Some(port) = set(key).and_then(|v| v.parse::<u16>().ok()).filter(|p| *p > 0) {
            set_port(&mut st, key, port);
        }
    }
    for name in &catalog {
        if name.starts_with(PG_PREFIX) || name == LICENSE_SERVER_URL {
            continue;
        }
        if let Some(value) = set(name) {
            st.tuning.extra_env.push(EnvVar { name: name.clone(), value });
        }
    }
    st
}

/// Values SENTIENT would not understand. It falls back to its default
/// without saying so, which would look applied while doing nothing: numbers
/// where the default is a number, true/false where it is one of those, and
/// ports in range. Returns one message per problem.
pub fn check(values: &HashMap<String, String>) -> Vec<String> {
    let mut problems = Vec::new();
    for (key, _) in PORTS {
        let label = port_label(key);
        if let Some(v) = values.get(key).map(|v| v.trim()).filter(|v| !v.is_empty()) {
            if !v.parse::<u16>().is_ok_and(|p| p > 0) {
                problems.push(t!("{label} port: a port number from 1 to 65535", label = label));
            }
        }
    }
    let mut used: Vec<&str> = Vec::new();
    for (key, _) in PORTS {
        let label = port_label(key);
        if let Some(v) = values.get(key).map(|v| v.trim()).filter(|v| !v.is_empty()) {
            if used.contains(&v) {
                problems.push(t!("{label} port: {port} is already used by another of SENTIENT's ports", label = label, port = v));
            }
            used.push(v);
        }
    }
    for setting in catalog::groups().into_iter().flat_map(|g| g.settings) {
        let Some(value) = values.get(&setting.env).map(|v| v.trim()).filter(|v| !v.is_empty()) else { continue };
        let default = setting.default.as_str();
        let is_port = setting.env.ends_with("_PORT");
        if is_port {
            if !value.parse::<u16>().is_ok_and(|p| p > 0) {
                problems.push(t!("{setting}: a port number from 1 to 65535", setting = setting.label));
            }
        } else if !default.is_empty() && default.chars().all(|c| c.is_ascii_digit()) {
            if value.parse::<u64>().is_err() {
                problems.push(t!("{setting}: a whole number", setting = setting.label));
            }
        } else if matches!(default, "true" | "false") && !matches!(value, "true" | "false") {
            problems.push(t!("{setting}: true or false", setting = setting.label));
        }
    }
    problems
}

/// What applying `new` over `old` restarts, for the confirmation.
pub fn restarts(old: &DeployConfig, new: &DeployConfig) -> Option<&'static str> {
    if old == new {
        None
    } else if old.pg != new.pg {
        Some(t!("PostgreSQL and SENTIENT restart"))
    } else {
        Some(t!("SENTIENT restarts"))
    }
}

fn reconfigure(record: &InstallationRecord, pg_changed: bool, sink: &ProgressFn) -> Result<(), String> {
    match record.engine {
        Engine::Native => native::reconfigure(sink, &record.native_config_with_secrets()?, pg_changed),
        Engine::Docker => docker_ops::reconfigure(sink, &docker_ops::with_secrets(&record.stack)?),
    }
}

fn answers(port: u16) -> bool {
    for _ in 0..90 {
        if native::http_answers(port) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    false
}

/// Apply `values` (and, when given, the catalog-less variables `custom`)
/// to the installation. Returns the record as saved.
pub fn apply(record: InstallationRecord, values: &HashMap<String, String>, sink: ProgressFn) -> Result<InstallationRecord, String> {
    apply_with(record, values, None, sink)
}

pub fn apply_with(record: InstallationRecord, values: &HashMap<String, String>, custom: Option<&[(String, String)]>, sink: ProgressFn) -> Result<InstallationRecord, String> {
    // A compose file someone else wrote is never rewritten: say so before
    // anything starts (the pages keep Apply off until the takeover).
    if record.engine == Engine::Docker && record.stack.external.is_some() {
        return Err(sentient_installer_core::distro::EXTERNAL_COMPOSE.into());
    }
    let problems = check(values);
    if !problems.is_empty() {
        return Err(t!("Some values are not valid:\n{problems}", problems = problems.join("\n")));
    }
    let old = record.clone();
    let mut new = record;
    new.stack = with_values(&old.stack, values);
    if let Some(vars) = custom {
        new.stack = with_custom(&new.stack, vars);
    }
    if new.stack == old.stack {
        sink(Progress::Done { message: t!("Nothing changed.").into() });
        return Ok(new);
    }
    // The record holds no passwords: validate with them filled in.
    if new.engine == Engine::Docker {
        docker_ops::with_secrets(&new.stack)?.validate()?;
    }
    let pg_changed = old.stack.pg != new.stack.pg;

    let failure = match reconfigure(&new, pg_changed, &sink) {
        Err(e) => Some(t!("The new settings could not be applied ({error})", error = e)),
        Ok(()) => {
            sink(Progress::Step { name: "Waiting for SENTIENT to answer".into() });
            (!answers(new.stack.http_port)).then(|| t!("SENTIENT did not start with the new settings").to_string())
        }
    };
    if let Some(why) = failure {
        sink(Progress::Log { line: format!("{why}; putting the previous ones back") });
        reconfigure(&old, pg_changed, &sink)?;
        return Err(if answers(old.stack.http_port) {
            t!("{reason}; it runs with the previous settings again.", reason = why)
        } else {
            t!("{reason}; the previous settings are back, but SENTIENT is not answering yet; check Status and Logs.", reason = why)
        });
    }
    let json = serde_json::to_string_pretty(&new).map_err(|e| e.to_string())?;
    crate::self_install::write_record(&crate::installation::record_path(), &json)?;
    if old.stack.http_port != new.stack.http_port {
        crate::self_install::refresh_web_shortcuts(&new.url());
    }
    sink(Progress::Done { message: t!("The new settings are in effect.").into() });
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_values_sentient_would_ignore() {
        let mut values = HashMap::new();
        values.insert("DB_POOL_PRIMARY_MAX".to_string(), "not-a-number".to_string());
        values.insert("EDGE_GRPC_PORT".to_string(), "70000".to_string());
        values.insert("SECURITY_CLAIM_ALLOW_CLAIMING_BY_DEFAULT".to_string(), "yes".to_string());
        assert_eq!(check(&values).len(), 3);
        values.clear();
        values.insert("DB_POOL_PRIMARY_MAX".to_string(), "64".to_string());
        values.insert("pg:shared_buffers".to_string(), "2GB".to_string());
        assert!(check(&values).is_empty());
    }

    #[test]
    fn values_round_trip_through_the_stack() {
        let mut stack = DeployConfig::default();
        stack.tuning.extra_env.push(EnvVar { name: "NOT_IN_CATALOG".into(), value: "kept".into() });
        let mut values = HashMap::new();
        values.insert("DB_POOL_PRIMARY_MAX".to_string(), "64".to_string());
        values.insert("pg:work_mem".to_string(), "32MB".to_string());
        let st = with_values(&stack, &values);
        assert!(st.tuning.extra_env.iter().any(|e| e.name == "DB_POOL_PRIMARY_MAX" && e.value == "64"));
        assert!(st.tuning.extra_env.iter().any(|e| e.name == "NOT_IN_CATALOG"));
        assert_eq!(st.pg.pg_work_mem, "32MB");
        assert_eq!(restarts(&stack, &st), Some("PostgreSQL and SENTIENT restart"));

        // Clearing a value returns it to the default.
        let st2 = with_values(&st, &HashMap::new());
        assert!(!st2.tuning.extra_env.iter().any(|e| e.name == "DB_POOL_PRIMARY_MAX"));
        assert_eq!(st2.pg, PgTuning::default());
    }

    #[test]
    fn ports_and_added_variables_round_trip() {
        let stack = DeployConfig::default();
        let mut values = HashMap::new();
        values.insert("port:mqtt".to_string(), "1884".to_string());
        let st = with_values(&stack, &values);
        assert_eq!(st.mqtt_port, 1884);
        assert_eq!(st.http_port, stack.http_port);
        values.insert("port:http".to_string(), "1884".to_string());
        assert_eq!(check(&values).len(), 1);
        let st = with_custom(&st, &[("MY_FLAG".into(), "true".into()), ("RUST_LOG".into(), "x".into())]);
        assert!(st.tuning.extra_env.iter().any(|e| e.name == "MY_FLAG"));
        assert!(!st.tuning.extra_env.iter().any(|e| e.name == "RUST_LOG"));
        assert!(valid_name("MY_FLAG_2") && !valid_name("2X") && !valid_name("A-B"));
    }
}
