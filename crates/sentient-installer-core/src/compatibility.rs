// Copyright © 2016-2026 The SENTIENT Authors

//! Which gateway a SENTIENT needs: packaging/compatibility.json, carried in
//! this program, and the copy the release scripts keep in the releases
//! repository, which knows SENTIENT versions released since.

use serde::{Deserialize, Serialize};

use crate::fetch_cache::{Cache, Failure};
use crate::releases;

const CARRIED: &str = include_str!("../../../packaging/compatibility.json");
const PUBLISHED: &str = "https://raw.githubusercontent.com/QuakeString/sentient-release/main/compatibility.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compatibility {
    /// The newest SENTIENT it was checked for.
    pub checked_to: String,
    /// Newest first; an entry holds until the next one.
    pub sentient: Vec<Entry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub version: String,
    /// The oldest gateway with everything that SENTIENT's screens offer.
    pub gateway: String,
}

/// What an installed SENTIENT needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub sentient: String,
    pub gateway: String,
}

impl Need {
    /// `gateway` is older than needed.
    pub fn is_older(&self, gateway: &str) -> bool {
        releases::compare(gateway, &self.gateway).is_lt()
    }
}

static FETCHED: Cache<Compatibility> = Cache::new("GitHub", "Compatibility list", "compatibility");

impl Compatibility {
    pub fn carried() -> Self {
        serde_json::from_str(CARRIED).unwrap_or_default()
    }

    /// The published list when it knows more than the one carried (also
    /// when there is none, or no network: the one carried).
    pub fn current(force: bool) -> Self {
        let carried = Self::carried();
        let published = FETCHED.get("list", force, || {
            let body = crate::net::agent()
                .get(PUBLISHED)
                .set("User-Agent", "SENTIENT-Platform-Manager")
                .call()
                .map_err(|e| Failure::Other(format!("the compatibility list could not be read: {e}")))?
                .into_string()
                .map_err(|e| Failure::Other(format!("the compatibility list could not be read: {e}")))?;
            serde_json::from_str(&body).map_err(|e| Failure::Other(format!("the compatibility list is not valid JSON: {e}")))
        });
        carried.or_newer(published.ok().map(|l| l.value))
    }

    fn or_newer(self, other: Option<Self>) -> Self {
        other.filter(|o| releases::compare(&o.checked_to, &self.checked_to).is_gt()).unwrap_or(self)
    }

    /// The gateway `sentient` needs. None: an unknown version, or one from
    /// before the list.
    pub fn need(&self, sentient: &str) -> Option<Need> {
        // As shown: "4.4.3.27", or "4.4.3.27 (image tag latest)".
        let sentient = sentient.split_whitespace().next().unwrap_or_default();
        if !sentient.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        self.sentient
            .iter()
            .filter(|e| releases::compare(&e.version, sentient).is_le())
            .max_by(|a, b| releases::compare(&a.version, &b.version))
            .map(|e| Need { sentient: sentient.to_string(), gateway: e.gateway.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_sentient_needs() {
        let c = Compatibility::carried();
        let need = |v: &str| c.need(v).map(|n| n.gateway);
        assert_eq!(need("4.4.3.27").as_deref(), Some("4.19.0"));
        // Between entries: the one before it; newer than all: the newest.
        assert_eq!(need("4.4.3.24").as_deref(), Some("4.18.2"));
        assert_eq!(need("4.4.2.0").as_deref(), Some("4.18.2"));
        assert_eq!(need("9.0.0.0"), c.sentient.first().map(|e| e.gateway.clone()));
        assert_eq!(c.need("4.4.3.27 (image tag latest)"), c.need("4.4.3.27"));
        assert_eq!(need("4.3.0.10"), None);
        assert_eq!(need("latest"), None);
        assert_eq!(need(""), None);
        let n = c.need("4.4.3.27").unwrap();
        assert!(n.is_older("4.18.7") && !n.is_older("4.19.0") && !n.is_older("4.19.1") && n.is_older("4.9.0"));
    }

    #[test]
    fn the_list_that_knows_more_is_used() {
        let c = Compatibility::carried();
        let newer = Compatibility { checked_to: "9.0.0.0".into(), sentient: vec![] };
        assert_eq!(c.clone().or_newer(Some(newer.clone())), newer);
        assert_eq!(c.clone().or_newer(Some(Compatibility { checked_to: "4.0.0.0".into(), sentient: vec![] })), c);
        assert_eq!(c.clone().or_newer(None), c);
    }
}
