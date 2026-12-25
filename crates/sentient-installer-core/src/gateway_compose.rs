// Copyright © 2016-2026 The SENTIENT Authors

//! The platform connection in the docker-compose.yml SENTIENT makes for a
//! gateway device (its Launch command): host, port and access token, for the
//! gateway's install form, and the gateway version its image names. Nothing
//! else of the file is used: how the gateway runs is chosen in the form. The names and the choice of service are the
//! gateway's own (`sentient-gateway --install --compose`).

/// What the file says; a value it leaves out or that cannot be used as it
/// stands (a `${VARIABLE}`, SENTIENT's placeholder token) is None.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Connection {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub token: Option<String>,
    /// The host is `host.docker.internal`: SENTIENT's own computer, whose
    /// address SENTIENT did not know. `host` is None then.
    pub docker_host: bool,
    /// The version in the gateway's image (`…/sentient-gateway-rs:4.19.1`);
    /// None for `latest`, and for the older Python gateway's image.
    pub version: Option<String>,
}

/// Never the token.
impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Connection {{ host: {:?}, port: {:?}, token: {}, docker_host: {}, version: {:?} }}", self.host, self.port, self.token.is_some(), self.docker_host, self.version)
    }
}

/// The gateway's spellings of each setting, the one that wins last.
const HOST: [&str; 3] = ["host", "TB_GW_HOST", "ST_GW_HOST"];
const PORT: [&str; 3] = ["port", "TB_GW_PORT", "ST_GW_PORT"];
const TOKEN: [&str; 3] = ["accessToken", "TB_GW_ACCESS_TOKEN", "ST_GW_ACCESS_TOKEN"];
const TYPE: [&str; 3] = ["type", "TB_GW_SECURITY_TYPE", "ST_GW_SECURITY_TYPE"];

#[derive(Default)]
struct Service {
    image: String,
    env: Vec<(String, String)>,
}

impl Service {
    fn get(&self, names: &[&str; 3]) -> Option<&str> {
        names.iter().rev().find_map(|n| self.env.iter().find(|(k, v)| k == n && !v.is_empty())).map(|(_, v)| v.as_str())
    }

    fn is_gateway(&self) -> bool {
        crate::gateway::is_gateway_image(&self.image) || crate::gateway::is_legacy_image(&self.image)
    }
}

/// A YAML scalar: its quotes, else a comment after it, taken off.
fn scalar(v: &str) -> String {
    let v = v.trim();
    for q in ['"', '\''] {
        if let Some(rest) = v.strip_prefix(q) {
            return rest.split(q).next().unwrap_or_default().to_string();
        }
    }
    v.split(" #").next().unwrap_or_default().trim().to_string()
}

/// The services of a compose file: each one's image and environment (a list
/// of `- name=value` or a map of `name: value`).
fn services(text: &str) -> Vec<Service> {
    let mut out: Vec<Service> = Vec::new();
    let mut in_services = false;
    // Indents: of the services' names, of their settings, of `environment:`.
    let mut names: Option<usize> = None;
    let mut settings: Option<usize> = None;
    let mut environment: Option<usize> = None;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let body = line.trim();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            in_services = body.split(" #").next().is_some_and(|b| b.trim_end() == "services:");
            (names, settings, environment) = (None, None, None);
            continue;
        }
        if !in_services {
            continue;
        }
        if indent <= *names.get_or_insert(indent) {
            out.push(Service::default());
            (settings, environment) = (None, None);
            continue;
        }
        let Some(service) = out.last_mut() else { continue };
        let item = body.strip_prefix("- ").map(str::trim);
        // Inside `environment:`: deeper, or a list at its own indent.
        if let Some(env) = environment {
            if indent > env || (indent == env && item.is_some()) {
                let entry = match item {
                    Some(i) => scalar(i).split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())),
                    None => body.split_once(':').map(|(k, v)| (scalar(k), scalar(v))),
                };
                service.env.extend(entry);
                continue;
            }
            environment = None;
        }
        if indent != *settings.get_or_insert(indent) {
            continue;
        }
        if let Some(v) = body.strip_prefix("image:") {
            service.image = scalar(v);
        } else if body.strip_prefix("environment:").is_some_and(|v| scalar(v).is_empty() || v.trim().starts_with('#')) {
            environment = Some(indent);
        }
    }
    out
}

/// A value as Compose would use it: `$$` is a dollar; a variable is not
/// known here.
fn plain(v: &str) -> Option<String> {
    let parts: Vec<&str> = v.split("$$").collect();
    (!parts.iter().any(|p| p.contains('$'))).then(|| parts.join("$"))
}

/// The connection in the compose file `text`. None: no service names a
/// platform, or several do and it is not clear which is the gateway.
pub fn read(text: &str) -> Option<Connection> {
    let all: Vec<Service> = services(text).into_iter().filter(|s| s.get(&HOST).is_some() || s.get(&TOKEN).is_some()).collect();
    let service = match all.as_slice() {
        [one] => one,
        many => {
            let mut gateways = many.iter().filter(|s| s.is_gateway());
            gateways.next().filter(|_| gateways.next().is_none())?
        }
    };
    let value = |names| service.get(names).and_then(plain);
    let host = value(&HOST).filter(|h| !h.contains(char::is_whitespace));
    let docker_host = host.as_deref().is_some_and(|h| h.eq_ignore_ascii_case("host.docker.internal"));
    // A token is used only as a plain access token (no TLS files, no
    // password, which the form does not take).
    let token_type = service.get(&TYPE).is_none_or(|t| t.eq_ignore_ascii_case("accessToken"));
    Some(Connection {
        host: host.filter(|_| !docker_host),
        port: value(&PORT).and_then(|p| p.parse().ok()).filter(|p| *p != 0),
        token: value(&TOKEN).filter(|t| token_type && t != "YOUR_ACCESS_TOKEN" && !t.contains(|c: char| c.is_whitespace() || c.is_control())),
        docker_host,
        version: service.image.rsplit_once(':').filter(|(_, tag)| crate::gateway::is_gateway_image(&service.image) && crate::releases::is_numbered(tag)).map(|(_, tag)| tag.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SENTIENT's file (api/src/controllers/device_connectivity.rs).
    fn sentient(host: &str, token: &str) -> String {
        format!(
            r#"version: '3.4'
services:
  # SENTIENT IoT Gateway Service Configuration
  st-gateway:
    image: quakestring/sentient-gateway:latest
    container_name: st-gateway
    restart: always

    # Ports bindings - required by some connectors
    ports:
        - "5000:5000" # Comment if you don't use REST connector and change if you use another port
#        - "1052:1052" # BACnet connector

    # Necessary mapping for Linux
    extra_hosts:
      - "host.docker.internal:host-gateway"

    # Environment variables
    environment:
      - host={host}
      - port=1883
      - accessToken={token}

    # Volumes bind
    volumes:
      - st-gw-config:/sentient_gateway/config
      - st-gw-data:/sentient_gateway/data # store-and-forward queue

volumes:
  st-gw-config:
    name: st-gw-config
"#
        )
    }

    fn want(host: Option<&str>, port: Option<u16>, token: Option<&str>, docker_host: bool) -> Option<Connection> {
        Some(Connection { host: host.map(str::to_string), port, token: token.map(str::to_string), docker_host, version: None })
    }

    #[test]
    fn the_file_sentient_makes() {
        let text = sentient("iiot.example", "Q1w2E3r4T5y6U7i8O9p0");
        let c = want(Some("iiot.example"), Some(1883), Some("Q1w2E3r4T5y6U7i8O9p0"), false);
        assert_eq!(read(&text), c);
        // Saved by a Windows editor.
        assert_eq!(read(&format!("\u{feff}{}", text.replace('\n', "\r\n"))), c);
        // SENTIENT without an address of its own; a device without a token.
        assert_eq!(read(&sentient("host.docker.internal", "Q1w2")), want(None, Some(1883), Some("Q1w2"), true));
        assert_eq!(read(&sentient("10.0.0.5", "YOUR_ACCESS_TOKEN")), want(Some("10.0.0.5"), Some(1883), None, false));
        assert!(!format!("{:?}", read(&text)).contains("Q1w2"));
    }

    /// The file from SENTIENT 4.4.3.27 on: a project name first, the gateway's
    /// own names, commented-out blocks; and an MQTT Basic login, which the
    /// form does not take.
    #[test]
    fn the_file_sentient_makes_from_4_4_3_27() {
        let file = |login: &str| {
            format!(
                r#"version: '3.4'
name: st-gateway-1a2b3c4d
services:
  # SENTIENT IoT Gateway Service Configuration
  st-gateway:
    image: quakestring/sentient-gateway-rs:latest
    container_name: st-gateway-1a2b3c4d
    restart: always

    ports:
        - "5000:5000" # Comment if you don't use REST connector
#        - "1052:1052" # BACnet connector

#    devices:
#      - /dev/ttyUSB0:/dev/ttyUSB0

    # Necessary mapping for Linux
    extra_hosts:
      - "host.docker.internal:host-gateway"

    # Environment variables
    environment:
      - host=iiot.example
      - port=1883
{login}

    # Volumes bind
    volumes:
      - st-gw-config:/sentient_gateway/config

volumes:
  st-gw-config:
    name: st-gw-1a2b3c4d-config
"#
            )
        };
        assert_eq!(read(&file("      - accessToken=Q1w2E3r4")), want(Some("iiot.example"), Some(1883), Some("Q1w2E3r4"), false));
        let basic = "      - \"type=usernamePassword\"\n      - \"clientId=gw1\"\n      - \"username=u\"\n      - \"password=p$$1\"";
        assert_eq!(read(&file(basic)), want(Some("iiot.example"), Some(1883), None, false));
    }

    #[test]
    fn other_ways_to_write_it() {
        let map = "services:\n  gw:\n    environment:\n      ST_GW_HOST: \"10.0.0.5\"   # the plant\n      host: older.example\n      ST_GW_PORT: 8883\n      accessToken: 'a#b$$c'\n    image: x\n";
        assert_eq!(read(map), want(Some("10.0.0.5"), Some(8883), Some("a#b$c"), false));
        // A list at the indent of `environment:`, quoted, port left out.
        let list = "services:\n    gw:\n        environment:\n        - \"host=10.0.0.5\"\n        - 'accessToken=tok' # its token\n        restart: always\n";
        assert_eq!(read(list), want(Some("10.0.0.5"), None, Some("tok"), false));
        // Variables and TLS credentials are left to the person.
        let vars = "services:\n  gw:\n    environment:\n      - host=${HOST}\n      - accessToken=$TOKEN\n";
        assert_eq!(read(vars), want(None, None, None, false));
        let tls = "services:\n  gw:\n    environment:\n      - host=a.example\n      - type=tlsAccessToken\n      - accessToken=tok\n";
        assert_eq!(read(tls), want(Some("a.example"), None, None, false));
    }

    #[test]
    fn the_gateways_service_among_others() {
        let two = "services:\n  db:\n    image: postgres:18\n    environment:\n      - host=db\n  gw:\n    image: quakestring/sentient-gateway-rs:4.19.1\n    environment:\n      - host=10.0.0.5\n      - accessToken=tok\n";
        assert_eq!(read(two).unwrap().host.as_deref(), Some("10.0.0.5"));
        // The version its image names; `latest` names none.
        assert_eq!(read(two).unwrap().version.as_deref(), Some("4.19.1"));
        assert_eq!(read(&two.replace(":4.19.1", ":latest")).unwrap().version, None);
        // Two that could be it, or none: not guessed.
        assert_eq!(read(&two.replace("postgres:18", "quakestring/sentient-gateway:latest")), None);
        assert_eq!(read("services:\n  db:\n    image: postgres:18\n    environment:\n      - POSTGRES_USER=x\n"), None);
        assert_eq!(read("not a compose file"), None);
        assert_eq!(read(""), None);
    }
}
