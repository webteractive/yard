//! Events pushed to subscribers after `subscribe`.

use crate::{Holder, ShareInfo, SiteInfo, TunnelInfo, UnitState, YardError};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Units,
    Sites,
    Logs,
    Ports,
    Jobs,
    Tunnels,
    /// `share_changed` (protocol 2.18).
    Shares,
    /// `reconciled` (protocol 2.11).
    State,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    UnitStateChanged {
        unit: String,
        state: UnitState,
    },
    /// Boxed: a site is much larger than every other event. The wire form is the same.
    SiteAdded {
        site: Box<SiteInfo>,
    },
    SiteRemoved {
        name: String,
    },
    LogLine {
        unit: String,
        line: String,
    },
    PortConflict {
        unit: String,
        port: u16,
        holder: Option<Holder>,
    },
    /// One line of a long operation's output (spec §6.2).
    JobProgress {
        job_id: String,
        line: String,
    },
    /// The job is over; `error` is why it failed. `result` is what a job that produces
    /// something made (a `TunnelInfo` from `tunnels.add`, protocol 2.10).
    JobFinished {
        job_id: String,
        error: Option<YardError>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<serde_json::Value>,
    },
    /// A tunnel's state or URL changed. Boxed, like `SiteAdded`.
    TunnelChanged {
        tunnel: Box<TunnelInfo>,
    },
    /// A share's state, URL or sign-in link changed (protocol 2.18). Boxed, like `SiteAdded`.
    ShareChanged {
        share: Box<ShareInfo>,
    },
    /// A reconcile finished (protocol 2.11): a client refetches what it shows. `config_error` is
    /// the reconcile's error, a TOML that does not parse among them; `null` when it went through.
    Reconciled {
        #[serde(default)]
        config_error: Option<YardError>,
    },
    /// The set of engines changed: a recipe was added, edited, broken or removed (protocol
    /// 2.13). Clients ask `engines.list` again.
    EnginesChanged,
    /// The set of runtimes changed: a recipe in `~/.yard/runtimes` was added, edited, broken or
    /// removed (protocol 2.17). Clients ask `runtimes.list` again.
    RuntimesChanged,
    /// An event a newer yardd sends that this build does not know (`{"type":"unknown"}`);
    /// never sent, and a client drops it.
    #[serde(other)]
    Unknown,
}

impl Event {
    /// The topic a subscriber names to get it; `None` for an event this build does not know.
    pub fn topic(&self) -> Option<Topic> {
        Some(match self {
            Event::UnitStateChanged { .. } => Topic::Units,
            Event::SiteAdded { .. } | Event::SiteRemoved { .. } => Topic::Sites,
            Event::LogLine { .. } => Topic::Logs,
            Event::PortConflict { .. } => Topic::Ports,
            Event::JobProgress { .. } | Event::JobFinished { .. } => Topic::Jobs,
            Event::TunnelChanged { .. } => Topic::Tunnels,
            Event::ShareChanged { .. } => Topic::Shares,
            Event::Reconciled { .. } | Event::EnginesChanged | Event::RuntimesChanged => Topic::State,
            Event::Unknown => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn engines_changed_is_topic_state() {
        let e = Event::EnginesChanged;
        assert_eq!(serde_json::to_value(&e).unwrap(), json!({"type":"engines_changed"}));
        assert_eq!(e.topic(), Some(Topic::State));
        let back: Event = serde_json::from_value(json!({"type":"engines_changed"})).unwrap();
        assert_eq!(back, Event::EnginesChanged);
    }

    #[test]
    fn runtimes_changed_round_trips() {
        let e = Event::RuntimesChanged;
        assert_eq!(serde_json::to_value(&e).unwrap(), json!({"type":"runtimes_changed"}));
        assert_eq!(e.topic(), Some(Topic::State));
        let back: Event = serde_json::from_value(json!({"type":"runtimes_changed"})).unwrap();
        assert_eq!(back, Event::RuntimesChanged);
    }

    #[test]
    fn reconciled_is_on_the_state_topic() {
        let e = Event::Reconciled { config_error: None };
        assert_eq!(serde_json::to_value(&e).unwrap(), json!({"type":"reconciled","config_error":null}));
        assert_eq!(e.topic(), Some(Topic::State));
        assert_eq!(serde_json::to_value(Topic::State).unwrap(), json!("state"));
    }

    #[test]
    fn event_tags_and_topics() {
        let e = Event::SiteRemoved { name: "x".into() };
        assert_eq!(serde_json::to_value(&e).unwrap(), json!({"type":"site_removed","name":"x"}));
        assert_eq!(e.topic(), Some(Topic::Sites));
        assert_eq!(Event::LogLine { unit: "nginx".into(), line: "l".into() }.topic(), Some(Topic::Logs));
        assert_eq!(
            Event::PortConflict { unit: "redis".into(), port: 6379, holder: None }.topic(),
            Some(Topic::Ports)
        );
        assert_eq!(serde_json::to_value(Topic::Units).unwrap(), json!("units"));
        let done = Event::JobFinished { job_id: "php-install-1".into(), error: None, result: None };
        assert_eq!(done.topic(), Some(Topic::Jobs));
        assert_eq!(
            serde_json::to_value(&done).unwrap(),
            json!({"type": "job_finished", "job_id": "php-install-1", "error": null})
        );
        assert_eq!(serde_json::to_value(Topic::Jobs).unwrap(), json!("jobs"));
    }

    #[test]
    fn job_finished_carries_a_result_and_reads_without_one() {
        let old: Event =
            serde_json::from_value(json!({"type":"job_finished","job_id":"j-1","error":null})).unwrap();
        assert!(matches!(old, Event::JobFinished { result: None, .. }));
        let done =
            Event::JobFinished { job_id: "j-1".into(), error: None, result: Some(json!({"site":"blog"})) };
        assert_eq!(serde_json::to_value(&done).unwrap()["result"]["site"], "blog");
        let changed = Event::TunnelChanged { tunnel: Box::new(crate::types::tests::sample_tunnel()) };
        assert_eq!(changed.topic(), Some(Topic::Tunnels));
    }

    #[test]
    fn share_changed_is_topic_shares() {
        let changed = Event::ShareChanged { share: Box::new(crate::types::tests::sample_share()) };
        assert_eq!(changed.topic(), Some(Topic::Shares));
        assert_eq!(serde_json::to_value(&changed).unwrap()["type"], "share_changed");
        assert_eq!(serde_json::to_value(Topic::Shares).unwrap(), json!("shares"));
    }
}
