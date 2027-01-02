//! What a SENTIENT deployment is made of, independent of *how* it runs.
//!
//! The Docker engine ([`crate::distro`]) and the two native engines
//! ([`crate::native`], [`crate::native_linux`]) all install the same platform
//! with the same knobs; the reference `docker/docker-compose.*.yml` files in
//! the SENTIENT repository are the source of truth for both the knob list and
//! the default values. This module holds that list once so the compose file
//! the Docker engine writes and the environment the native engines hand to
//! the service cannot drift apart.

use serde::{Deserialize, Serialize};

/// Where telemetry history lives. Chosen at install time and fixed for the
/// life of the database — the schema differs per flavour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Flavor {
    /// Plain PostgreSQL: entities and telemetry in one database, no extension.
    Stock,
    /// PostgreSQL with the TimescaleDB extension: hypertables for `ts_kv`.
    Timescaledb,
    /// PostgreSQL for entities, ClickHouse for all telemetry (the reference
    /// deployment; what a Linux install defaults to).
    #[default]
    Clickhouse,
}

impl Flavor {
    pub fn parse(s: &str) -> Option<Flavor> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stock" | "postgres" | "postgresql" | "sql" => Some(Flavor::Stock),
            "timescaledb" | "timescale" => Some(Flavor::Timescaledb),
            "clickhouse" | "hybrid" => Some(Flavor::Clickhouse),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Flavor::Stock => "stock",
            Flavor::Timescaledb => "timescaledb",
            Flavor::Clickhouse => "clickhouse",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Flavor::Stock => "PostgreSQL only",
            Flavor::Timescaledb => "PostgreSQL + TimescaleDB",
            Flavor::Clickhouse => "PostgreSQL + ClickHouse",
        }
    }
    pub fn uses_clickhouse(self) -> bool {
        matches!(self, Flavor::Clickhouse)
    }
    pub fn uses_timescaledb(self) -> bool {
        matches!(self, Flavor::Timescaledb)
    }
}

/// One free-form environment override. Kept as a struct rather than a tuple
/// so the JSON the wizard sends is `{name, value}` — legible when it is
/// persisted in the settings store and read back by a human.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvVar {
    #[serde(deserialize_with = "current_name")]
    pub name: String,
    pub value: String,
}

/// The port SENTIENT Edge sites connect to. Settings wrote it as
/// EDGE_GRPC_PORT up to 0.9.40, which SENTIENT never read.
pub const EDGE_PORT_ENV: &str = "EDGES_RPC_PORT";

/// A variable's name as SENTIENT reads it, for one saved under an old name.
fn env_name(name: &str) -> &str {
    if name == "EDGE_GRPC_PORT" { EDGE_PORT_ENV } else { name }
}

fn current_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(env_name(&String::deserialize(d)?).to_string())
}

/// Every knob the reference compose files set on the `sentient` service,
/// with the reference values as defaults. Field names follow the environment
/// variable they drive, lower-cased, so the mapping is mechanical.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuning {
    // identity — two nodes reporting the same service id are treated as one
    pub instance_id: String,
    pub service_id: String,
    // connection pools
    pub db_pool_primary_min: u32,
    pub db_pool_primary_max: u32,
    pub database_pool_min: u32,
    pub database_pool_max: u32,
    // write batching
    pub sql_ts_batch_size: u32,
    pub sql_ts_batch_threads: u32,
    pub sql_ts_batch_max_delay_ms: u32,
    pub sql_ts_latest_batch_size: u32,
    pub sql_ts_latest_batch_threads: u32,
    pub sql_ts_latest_batch_max_delay_ms: u32,
    pub sql_attributes_batch_size: u32,
    pub sql_attributes_batch_threads: u32,
    pub sql_attributes_batch_max_delay_ms: u32,
    // entity caches (TTL in minutes)
    pub cache_devices_max_size: u32,
    pub cache_devices_ttl: u32,
    pub cache_devices_null_ttl: u32,
    pub cache_device_profiles_max_size: u32,
    pub cache_device_profiles_ttl: u32,
    pub cache_asset_profiles_max_size: u32,
    pub cache_asset_profiles_ttl: u32,
    // retention — 0 means keep forever
    pub audit_log_ttl_days: u32,
    pub notifications_ttl_days: u32,
    pub event_cleanup_enabled: bool,
    pub event_cleanup_interval_secs: u64,
    pub events_ttl_secs: u64,
    pub debug_events_ttl_secs: u64,
    // latest-values cache (ClickHouse flavour; entries live until evicted by size)
    pub ts_latest_cache_max_entries: u64,
    // server
    pub rust_log: String,
    pub analytics_enabled: bool,
    /// Appended verbatim, after everything above, so it can override any of it.
    pub extra_env: Vec<EnvVar>,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            instance_id: "sentient-01".into(),
            service_id: "st-node-1".into(),
            db_pool_primary_min: 16,
            db_pool_primary_max: 48,
            database_pool_min: 8,
            database_pool_max: 24,
            sql_ts_batch_size: 8000,
            sql_ts_batch_threads: 5,
            sql_ts_batch_max_delay_ms: 100,
            sql_ts_latest_batch_size: 4000,
            sql_ts_latest_batch_threads: 5,
            sql_ts_latest_batch_max_delay_ms: 50,
            sql_attributes_batch_size: 4000,
            sql_attributes_batch_threads: 5,
            sql_attributes_batch_max_delay_ms: 50,
            cache_devices_max_size: 100_000,
            cache_devices_ttl: 1440,
            cache_devices_null_ttl: 5,
            cache_device_profiles_max_size: 10_000,
            cache_device_profiles_ttl: 1440,
            cache_asset_profiles_max_size: 10_000,
            cache_asset_profiles_ttl: 1440,
            audit_log_ttl_days: 0,
            notifications_ttl_days: 0,
            event_cleanup_enabled: true,
            event_cleanup_interval_secs: 3600,
            events_ttl_secs: 0,
            debug_events_ttl_secs: 604_800,
            ts_latest_cache_max_entries: 1_000_000,
            rust_log: "info,sentient_api=info".into(),
            analytics_enabled: true,
            extra_env: Vec::new(),
        }
    }
}

/// PostgreSQL server settings the reference compose passes on the command
/// line. Sizes are PostgreSQL unit strings ("128MB") because that is how an
/// operator knows them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PgTuning {
    pub pg_max_connections: u32,
    pub pg_shared_buffers: String,
    pub pg_work_mem: String,
    pub pg_effective_cache_size: String,
}

impl Default for PgTuning {
    fn default() -> Self {
        Self {
            pg_max_connections: 100,
            pg_shared_buffers: "128MB".into(),
            pg_work_mem: "2MB".into(),
            pg_effective_cache_size: "384MB".into(),
        }
    }
}

impl PgTuning {
    /// `name=value` pairs, for `postgres -c` or `ALTER SYSTEM SET`.
    pub fn settings(&self) -> Vec<(&'static str, String)> {
        vec![
            ("max_connections", self.pg_max_connections.to_string()),
            ("shared_buffers", self.pg_shared_buffers.clone()),
            ("work_mem", self.pg_work_mem.clone()),
            ("effective_cache_size", self.pg_effective_cache_size.clone()),
        ]
    }
}

/// ClickHouse server settings. The defaults assume the whole stack shares
/// one modest machine; ClickHouse's own defaults assume a dedicated server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChTuning {
    pub ch_mark_cache_bytes: u64,
    pub ch_uncompressed_cache_bytes: u64,
    /// Write every new part and every merge through to the disk (ClickHouse
    /// `fsync_after_insert`, `fsync_part_directory`, fsync after merges).
    /// Off by default: on a hard disk, and through WSL 2's virtual disk, it
    /// turned SENTIENT's few inserts a second into a disk that stayed 100 %
    /// busy. Windows' clean stop (the shutdown guard) is what protects
    /// ClickHouse's parts there. On with `SENTIENT_CH_FSYNC=1`.
    pub ch_fsync: bool,
}

impl Default for ChTuning {
    fn default() -> Self {
        Self { ch_mark_cache_bytes: 268_435_456, ch_uncompressed_cache_bytes: 134_217_728, ch_fsync: fsync_from_env() }
    }
}

/// `SENTIENT_CH_FSYNC`: 1/true/yes/on turns ClickHouse's write-through on.
pub fn fsync_from_env() -> bool {
    std::env::var("SENTIENT_CH_FSYNC")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

/// The three `<merge_tree>` settings `ch_fsync` adds, one per line.
pub const CH_FSYNC_SETTINGS: [&str; 3] = [
    "<fsync_after_insert>1</fsync_after_insert>",
    "<fsync_part_directory>1</fsync_part_directory>",
    "<min_compressed_bytes_to_fsync_after_merge>1</min_compressed_bytes_to_fsync_after_merge>",
];

/// How the server reaches ClickHouse.
#[derive(Clone, Debug)]
pub struct ClickhouseConn {
    pub url: String,
    pub database: String,
    pub user: String,
    pub password: String,
}

/// The storage-selection environment for a flavour. `ch` must be `Some` for
/// [`Flavor::Clickhouse`] — its presence (`CLICKHOUSE_URL`) is what makes the
/// server hybrid.
pub fn storage_env(flavor: Flavor, ch: Option<&ClickhouseConn>, t: &Tuning) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, val: String| v.push((k.to_string(), val));
    match flavor {
        Flavor::Stock => {
            put("TS_TYPE", "sql".into());
            // The installer skips the TimescaleDB hypertable and ts_kv stays a
            // plain table on stock PostgreSQL.
            put("SENTIENT_TIMESCALE_ENABLED", "false".into());
        }
        Flavor::Timescaledb => {
            put("TS_TYPE", "sql".into());
        }
        Flavor::Clickhouse => {
            let ch = ch.expect("ClickHouse connection for the clickhouse flavour");
            put("CLICKHOUSE_URL", ch.url.clone());
            put("CLICKHOUSE_DATABASE", ch.database.clone());
            put("CLICKHOUSE_USER", ch.user.clone());
            put("CLICKHOUSE_PASSWORD", ch.password.clone());
            put("TS_TYPE", "clickhouse".into());
            put("TS_LATEST_TYPE", "clickhouse".into());
            put("TS_LATEST_CACHE", "inprocess".into());
            put("TS_LATEST_CACHE_MAX_ENTRIES", t.ts_latest_cache_max_entries.to_string());
            put("TS_LATEST_CACHE_TTL_SECS", "0".into());
        }
    }
    v
}

/// The tuning knobs as environment, in the order the reference compose lists
/// them. `extra_env` comes last so it can override anything.
pub fn tuning_env(t: &Tuning) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = vec![
        ("SENTIENT_INSTANCE_ID".into(), t.instance_id.clone()),
        ("SENTIENT_SERVICE_ID".into(), t.service_id.clone()),
        ("DB_POOL_PRIMARY_MIN".into(), t.db_pool_primary_min.to_string()),
        ("DB_POOL_PRIMARY_MAX".into(), t.db_pool_primary_max.to_string()),
        ("DATABASE_POOL_MIN".into(), t.database_pool_min.to_string()),
        ("DATABASE_POOL_MAX".into(), t.database_pool_max.to_string()),
        ("SQL_TS_BATCH_SIZE".into(), t.sql_ts_batch_size.to_string()),
        ("SQL_TS_BATCH_THREADS".into(), t.sql_ts_batch_threads.to_string()),
        ("SQL_TS_BATCH_MAX_DELAY_MS".into(), t.sql_ts_batch_max_delay_ms.to_string()),
        ("SQL_TS_LATEST_BATCH_SIZE".into(), t.sql_ts_latest_batch_size.to_string()),
        ("SQL_TS_LATEST_BATCH_THREADS".into(), t.sql_ts_latest_batch_threads.to_string()),
        ("SQL_TS_LATEST_BATCH_MAX_DELAY_MS".into(), t.sql_ts_latest_batch_max_delay_ms.to_string()),
        ("SQL_ATTRIBUTES_BATCH_SIZE".into(), t.sql_attributes_batch_size.to_string()),
        ("SQL_ATTRIBUTES_BATCH_THREADS".into(), t.sql_attributes_batch_threads.to_string()),
        ("SQL_ATTRIBUTES_BATCH_MAX_DELAY_MS".into(), t.sql_attributes_batch_max_delay_ms.to_string()),
        ("CACHE_SPECS_DEVICES_MAX_SIZE".into(), t.cache_devices_max_size.to_string()),
        ("CACHE_SPECS_DEVICES_TTL".into(), t.cache_devices_ttl.to_string()),
        ("CACHE_SPECS_DEVICES_NULL_TTL".into(), t.cache_devices_null_ttl.to_string()),
        ("CACHE_SPECS_DEVICE_PROFILES_MAX_SIZE".into(), t.cache_device_profiles_max_size.to_string()),
        ("CACHE_SPECS_DEVICE_PROFILES_TTL".into(), t.cache_device_profiles_ttl.to_string()),
        ("CACHE_SPECS_ASSET_PROFILES_MAX_SIZE".into(), t.cache_asset_profiles_max_size.to_string()),
        ("CACHE_SPECS_ASSET_PROFILES_TTL".into(), t.cache_asset_profiles_ttl.to_string()),
        ("AUDIT_LOG_TTL_DAYS".into(), t.audit_log_ttl_days.to_string()),
        ("NOTIFICATIONS_TTL_DAYS".into(), t.notifications_ttl_days.to_string()),
        ("SENTIENT__EVENT_CLEANUP__ENABLED".into(), t.event_cleanup_enabled.to_string()),
        ("SENTIENT__EVENT_CLEANUP__CLEANUP_INTERVAL_SECS".into(), t.event_cleanup_interval_secs.to_string()),
        ("SENTIENT__EVENT_CLEANUP__EVENTS_TTL_SECS".into(), t.events_ttl_secs.to_string()),
        ("SENTIENT__EVENT_CLEANUP__DEBUG_EVENTS_TTL_SECS".into(), t.debug_events_ttl_secs.to_string()),
        ("RUST_LOG".into(), t.rust_log.clone()),
        ("RUST_BACKTRACE".into(), "1".into()),
        ("ANALYTICS_ENABLED".into(), t.analytics_enabled.to_string()),
    ];
    v.extend(t.extra_env.iter().map(|e| (e.name.clone(), e.value.clone())));
    v
}

impl Tuning {
    /// Read one variable back into its field (the reverse of `tuning_env`),
    /// for an installation SPM did not write. False when the name is not a
    /// tuning variable or the value does not parse.
    pub fn apply_env(&mut self, key: &str, value: &str) -> bool {
        fn set<T: std::str::FromStr>(field: &mut T, value: &str) -> bool {
            value.trim().parse().map(|v| *field = v).is_ok()
        }
        match key {
            "SENTIENT_INSTANCE_ID" => { self.instance_id = value.into(); true }
            "SENTIENT_SERVICE_ID" => { self.service_id = value.into(); true }
            "DB_POOL_PRIMARY_MIN" => set(&mut self.db_pool_primary_min, value),
            "DB_POOL_PRIMARY_MAX" => set(&mut self.db_pool_primary_max, value),
            "DATABASE_POOL_MIN" => set(&mut self.database_pool_min, value),
            "DATABASE_POOL_MAX" => set(&mut self.database_pool_max, value),
            "SQL_TS_BATCH_SIZE" => set(&mut self.sql_ts_batch_size, value),
            "SQL_TS_BATCH_THREADS" => set(&mut self.sql_ts_batch_threads, value),
            "SQL_TS_BATCH_MAX_DELAY_MS" => set(&mut self.sql_ts_batch_max_delay_ms, value),
            "SQL_TS_LATEST_BATCH_SIZE" => set(&mut self.sql_ts_latest_batch_size, value),
            "SQL_TS_LATEST_BATCH_THREADS" => set(&mut self.sql_ts_latest_batch_threads, value),
            "SQL_TS_LATEST_BATCH_MAX_DELAY_MS" => set(&mut self.sql_ts_latest_batch_max_delay_ms, value),
            "SQL_ATTRIBUTES_BATCH_SIZE" => set(&mut self.sql_attributes_batch_size, value),
            "SQL_ATTRIBUTES_BATCH_THREADS" => set(&mut self.sql_attributes_batch_threads, value),
            "SQL_ATTRIBUTES_BATCH_MAX_DELAY_MS" => set(&mut self.sql_attributes_batch_max_delay_ms, value),
            "CACHE_SPECS_DEVICES_MAX_SIZE" => set(&mut self.cache_devices_max_size, value),
            "CACHE_SPECS_DEVICES_TTL" => set(&mut self.cache_devices_ttl, value),
            "CACHE_SPECS_DEVICES_NULL_TTL" => set(&mut self.cache_devices_null_ttl, value),
            "CACHE_SPECS_DEVICE_PROFILES_MAX_SIZE" => set(&mut self.cache_device_profiles_max_size, value),
            "CACHE_SPECS_DEVICE_PROFILES_TTL" => set(&mut self.cache_device_profiles_ttl, value),
            "CACHE_SPECS_ASSET_PROFILES_MAX_SIZE" => set(&mut self.cache_asset_profiles_max_size, value),
            "CACHE_SPECS_ASSET_PROFILES_TTL" => set(&mut self.cache_asset_profiles_ttl, value),
            "AUDIT_LOG_TTL_DAYS" => set(&mut self.audit_log_ttl_days, value),
            "NOTIFICATIONS_TTL_DAYS" => set(&mut self.notifications_ttl_days, value),
            "SENTIENT__EVENT_CLEANUP__ENABLED" => set(&mut self.event_cleanup_enabled, value),
            "SENTIENT__EVENT_CLEANUP__CLEANUP_INTERVAL_SECS" => set(&mut self.event_cleanup_interval_secs, value),
            "SENTIENT__EVENT_CLEANUP__EVENTS_TTL_SECS" => set(&mut self.events_ttl_secs, value),
            "SENTIENT__EVENT_CLEANUP__DEBUG_EVENTS_TTL_SECS" => set(&mut self.debug_events_ttl_secs, value),
            "TS_LATEST_CACHE_MAX_ENTRIES" => set(&mut self.ts_latest_cache_max_entries, value),
            "RUST_LOG" => { self.rust_log = value.into(); true }
            "RUST_BACKTRACE" => true,
            "ANALYTICS_ENABLED" => set(&mut self.analytics_enabled, value),
            _ => false,
        }
    }

    /// Tuning from a SENTIENT environment someone else wrote: known variables
    /// into their fields, every other one kept verbatim in `extra_env`
    /// (variables in `skip` are the engine's own and left out).
    pub fn from_env<'a>(env: impl IntoIterator<Item = (&'a str, &'a str)>, skip: &[&str]) -> Self {
        let mut t = Tuning::default();
        for (k, v) in env {
            if skip.contains(&k) || t.apply_env(k, v) {
                continue;
            }
            t.extra_env.push(EnvVar { name: env_name(k).into(), value: v.into() });
        }
        t
    }
}

/// The ClickHouse users drop-in of a Docker stack (users.d), as SENTIENT's
/// own docker/clickhouse/users.d/sentient-users.xml (#391): SENTIENT's user
/// `user` keeps every right on its data but no external sources
/// (postgresql(), url(), remote(), file(), s3(): through them the ClickHouse
/// account was a way into PostgreSQL), no user management, temporary tables,
/// dictionaries, named collections or secrets in output. `sentient_admin`
/// has every right, from inside the ClickHouse container only. Merged over the
/// user the image creates from CLICKHOUSE_USER / CLICKHOUSE_PASSWORD. No
/// double hyphen in its comment: XML forbids it and ClickHouse then refuses
/// the whole file.
pub fn clickhouse_users_xml(user: &str) -> String {
    let user = if user.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !user.is_empty() { user } else { "sentient" };
    format!(
        "<?xml version=\"1.0\"?>\n\
<!-- Written by the SENTIENT Platform Manager: rights of the ClickHouse users of this stack.\n\
     {user}: SENTIENT's account, every right on its data but no external sources,\n\
     user management, temporary tables, dictionaries, named collections or secrets.\n\
     sentient_admin: maintenance, from inside the ClickHouse container only, e.g.\n\
       docker exec -it <clickhouse container> clickhouse-client -u sentient_admin -->\n\
<clickhouse>\n\
    <users>\n\
        <{user}>\n\
            <access_management>0</access_management>\n\
            <grants>\n\
                <query>GRANT ALL ON *.*</query>\n\
                <query>REVOKE SOURCES ON *.*</query>\n\
                <query>REVOKE ACCESS MANAGEMENT ON *.*</query>\n\
                <query>REVOKE CREATE TEMPORARY TABLE ON *.*</query>\n\
                <query>REVOKE CREATE DICTIONARY, dictGet ON *.*</query>\n\
                <query>REVOKE NAMED COLLECTION ADMIN ON *</query>\n\
                <query>REVOKE displaySecretsInShowAndSelect ON *.*</query>\n\
                <query>REVOKE SYSTEM SHUTDOWN, SYSTEM FAILPOINT, SYSTEM THREAD FUZZER ON *.*</query>\n\
            </grants>\n\
        </{user}>\n\
        <sentient_admin>\n\
            <no_password/>\n\
            <networks>\n\
                <ip>::1</ip>\n\
                <ip>127.0.0.1</ip>\n\
            </networks>\n\
            <profile>default</profile>\n\
            <quota>default</quota>\n\
            <access_management>1</access_management>\n\
        </sentient_admin>\n\
    </users>\n\
</clickhouse>\n"
    )
}

/// The `config.d` drop-in the reference compose inlines for ClickHouse, with
/// optional port overrides for a native install (a container remaps ports
/// from the outside instead). Same content in both engines on purpose.
pub fn clickhouse_config_xml(ch: &ChTuning, http_port: Option<u16>, tcp_port: Option<u16>) -> String {
    let ports = match (http_port, tcp_port) {
        (None, None) => String::new(),
        _ => format!(
            "\n    {}{}",
            http_port.map(|p| format!("<http_port>{p}</http_port>\n    ")).unwrap_or_default(),
            tcp_port.map(|p| format!("<tcp_port>{p}</tcp_port>\n")).unwrap_or_default(),
        ),
    };
    // Write-through only when asked for (ChTuning::ch_fsync): it costs
    // several forced disk writes per insert and per merge.
    let fsync: String = if ch.ch_fsync { CH_FSYNC_SETTINGS.iter().map(|l| format!("\n        {l}")).collect() } else { String::new() };
    format!(
        r#"<?xml version="1.0"?>
<clickhouse>
    <!-- After an unclean stop ClickHouse refuses a table with more than 100
         broken parts (TOO_MANY_UNEXPECTED_DATA_PARTS) and SENTIENT cannot
         start. Broken parts are moved to the table's detached folder, not
         deleted; the size limit (1 GB by default) still guards against real
         damage. -->
    <merge_tree>
        <max_suspicious_broken_parts>100000</max_suspicious_broken_parts>{fsync}
    </merge_tree>

    <!-- Recomputing several hundred async metrics every second walks every
         table, part and disk: 8-12% of a core while fully idle. -->
    <asynchronous_metrics_update_period_s>60</asynchronous_metrics_update_period_s>

    <!-- ClickHouse's defaults assume a dedicated analytics server; SENTIENT
         often runs the whole stack on one modest box. -->
    <mark_cache_size>{mark}</mark_cache_size>
    <uncompressed_cache_size>{uncompressed}</uncompressed_cache_size>

    <!-- The program's own log files. ClickHouse writes them at level trace,
         ten old files of 1000 MB each, which fills a small disk. -->
    <logger>
        <level>information</level>
        <size>100M</size>
        <count>5</count>
    </logger>

    <!-- ClickHouse logs about itself continuously. These are diagnostics for
         tuning ClickHouse itself; query_log and part_log are kept. -->
    <metric_log remove="1"/>
    <asynchronous_metric_log remove="1"/>
    <trace_log remove="1"/>
    <text_log remove="1"/>
    <processors_profile_log remove="1"/>

    <query_log replace="1">
        <database>system</database>
        <table>query_log</table>
        <engine>ENGINE = MergeTree PARTITION BY toYYYYMM(event_date) ORDER BY (event_date, event_time) TTL event_date + INTERVAL 14 DAY DELETE</engine>
        <flush_interval_milliseconds>30000</flush_interval_milliseconds>
    </query_log>{ports}
</clickhouse>
"#,
        mark = ch.ch_mark_cache_bytes,
        uncompressed = ch.ch_uncompressed_cache_bytes,
        fsync = fsync,
    )
}

/// Reject anything that would break a connection URL or a shell-quoted
/// script. Names and passwords come from a text box; the engines splice them
/// into `postgresql://…` URLs and SQL, so keep them to the safe set instead
/// of trying to escape every context.
pub fn validate_identifier(what: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{what} cannot be empty."));
    }
    if !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!("{what} may only contain letters, digits and underscores."));
    }
    Ok(())
}

pub fn validate_password(what: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{what} cannot be empty."));
    }
    if value.chars().any(|c| c.is_whitespace() || "'\"\\@/:#?&$`".contains(c)) {
        return Err(format!("{what} may not contain spaces, quotes or the characters @ / : # ? & $ ` \\."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_clickhouse_users_file_is_valid_xml_and_locks_the_app_user() {
        let x = clickhouse_users_xml("sentient");
        // XML forbids a double hyphen inside a comment; ClickHouse then refuses the file.
        let comment = &x[x.find("<!--").unwrap() + 4..x.find("-->").unwrap()];
        assert!(!comment.contains("--"), "{comment}");
        assert!(x.contains("<sentient>") && x.contains("REVOKE SOURCES ON *.*") && x.contains("<no_password/>"));
        // A user name that isn't a plain name falls back rather than breaking the XML.
        assert!(clickhouse_users_xml("bad<name").contains("<sentient>"));
        assert!(clickhouse_users_xml("telemetry_1").contains("<telemetry_1>"));
    }

    use super::*;

    #[test]
    fn defaults_match_reference_compose() {
        let t = Tuning::default();
        let env = tuning_env(&t);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("DB_POOL_PRIMARY_MAX"), "48");
        assert_eq!(get("SQL_TS_BATCH_SIZE"), "8000");
        assert_eq!(get("CACHE_SPECS_DEVICES_MAX_SIZE"), "100000");
        assert_eq!(get("SENTIENT__EVENT_CLEANUP__DEBUG_EVENTS_TTL_SECS"), "604800");
    }

    #[test]
    fn extra_env_comes_last_so_it_overrides() {
        let mut t = Tuning::default();
        t.extra_env.push(EnvVar { name: "RUST_LOG".into(), value: "debug".into() });
        let env = tuning_env(&t);
        let last = env.iter().rev().find(|(n, _)| n == "RUST_LOG").unwrap();
        assert_eq!(last.1, "debug");
    }

    #[test]
    fn partial_json_fills_defaults() {
        let t: Tuning = serde_json::from_str(r#"{"rust_log":"warn"}"#).unwrap();
        assert_eq!(t.rust_log, "warn");
        assert_eq!(t.db_pool_primary_max, 48);
    }

    #[test]
    fn clickhouse_survives_an_unclean_stop() {
        let xml = clickhouse_config_xml(&ChTuning::default(), None, None);
        assert!(xml.contains("<max_suspicious_broken_parts>100000</max_suspicious_broken_parts>"));
        assert!(xml.contains("</merge_tree>"));
    }

    #[test]
    fn clickhouse_writes_through_only_when_asked() {
        let off = ChTuning { ch_fsync: false, ..ChTuning::default() };
        let xml = clickhouse_config_xml(&off, None, None);
        assert!(!xml.contains("fsync"), "{xml}");
        let on = ChTuning { ch_fsync: true, ..ChTuning::default() };
        let xml = clickhouse_config_xml(&on, None, None);
        for l in CH_FSYNC_SETTINGS {
            assert!(xml.contains(l), "{l}");
        }
        // Still well-formed: the settings sit inside <merge_tree>.
        let open = xml.find("<merge_tree>").unwrap();
        let close = xml.find("</merge_tree>").unwrap();
        assert!(CH_FSYNC_SETTINGS.iter().all(|l| { let i = xml.find(l).unwrap(); open < i && i < close }));
    }

    #[test]
    fn hybrid_env_carries_clickhouse_url() {
        let ch = ClickhouseConn { url: "http://clickhouse:8123".into(), database: "sentient".into(), user: "sentient".into(), password: "x".into() };
        let env = storage_env(Flavor::Clickhouse, Some(&ch), &Tuning::default());
        assert!(env.iter().any(|(k, v)| k == "CLICKHOUSE_URL" && v == "http://clickhouse:8123"));
        assert!(env.iter().any(|(k, v)| k == "TS_TYPE" && v == "clickhouse"));
        let stock = storage_env(Flavor::Stock, None, &Tuning::default());
        assert!(stock.iter().any(|(k, v)| k == "SENTIENT_TIMESCALE_ENABLED" && v == "false"));
    }

    #[test]
    fn tuning_reads_back_from_its_environment() {
        let mut t = Tuning::default();
        t.sql_ts_batch_size = 1234;
        t.rust_log = "debug".into();
        t.event_cleanup_enabled = false;
        let env = tuning_env(&t);
        let back = Tuning::from_env(env.iter().map(|(k, v)| (k.as_str(), v.as_str())).chain([("MY_FLAG", "1"), ("DATABASE_URL", "x")]), &["DATABASE_URL"]);
        assert_eq!(back.sql_ts_batch_size, 1234);
        assert_eq!(back.rust_log, "debug");
        assert!(!back.event_cleanup_enabled);
        assert_eq!(back.extra_env, vec![EnvVar { name: "MY_FLAG".into(), value: "1".into() }]);
    }
}
