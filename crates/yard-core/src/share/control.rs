//! The control protocol between yardd and a share's `yard-tailnet` (sharing spec §6): one
//! JSON object per line each way, one request per line, over `run/share-<site>.sock`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Start the node from the state yardd kept (base64), once per process.
    Init {
        state: Option<String>,
    },
    Status,
    /// yardd saved the node state up to write `seq`.
    Saved {
        seq: u64,
    },
    /// Sign the device out; the process exits after answering.
    Logout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Ok,
    Status(NodeStatus),
    Error { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStatus {
    pub state: NodeState,
    /// Only while `needs_login`. yardd checks it again and never writes it to a file.
    pub login_url: Option<String>,
    /// The device's MagicDNS name, without the trailing dot.
    pub dns_name: Option<String>,
    /// RFC 3339.
    pub key_expiry: Option<String>,
    /// Node state yardd has not acknowledged with `saved`.
    pub persist: Option<Persist>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Persist {
    pub seq: u64,
    /// base64.
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeState {
    Starting,
    NeedsLogin,
    NeedsApproval,
    Running,
    Failed { reason: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_forms() {
        assert_eq!(serde_json::to_string(&Request::Status).unwrap(), r#"{"op":"status"}"#);
        assert_eq!(serde_json::to_string(&Request::Saved { seq: 2 }).unwrap(), r#"{"op":"saved","seq":2}"#);
        let s = Reply::Status(NodeStatus {
            state: NodeState::Failed { reason: "no https".into() },
            login_url: None,
            dns_name: None,
            key_expiry: None,
            persist: Some(Persist { seq: 1, state: "eA==".into() }),
        });
        let text = serde_json::to_string(&s).unwrap();
        assert!(
            text.starts_with(r#"{"reply":"status","state":{"kind":"failed","reason":"no https"}"#),
            "{text}"
        );
        assert_eq!(serde_json::from_str::<Reply>(&text).unwrap(), s);
        assert_eq!(serde_json::to_string(&Reply::Ok).unwrap(), r#"{"reply":"ok"}"#);
    }
}
