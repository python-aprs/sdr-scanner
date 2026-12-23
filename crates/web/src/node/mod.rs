//! The AllStarLink nodes this scanner looks after. Each is described by one
//! file (`serve --node`, see [`file`]): its number, how to watch it, and
//! what people can have it do.
//!
//! - [`monitor`]: what the node is doing now and its history, over AMI.
//! - [`commands`]: what it can be told, on the Node page or over the air
//!   with a one-time code ([`crate::otp`]).
//! - [`local`]: what this machine's own programs can ask a running scanner.
//! - [`render`]: the node's part of the Asterisk configuration.

pub mod commands;
pub(crate) mod control;
pub mod file;
pub mod local;
pub mod monitor;
pub mod render;

use crate::*;
use assistant::Assistant;
use commands::Does;
use file::NodeFile;
use monitor::NodeMonitor;
use std::path::Path;

/// One node: its file, and the link to its Asterisk.
pub struct Node {
    pub file: NodeFile,
    /// `None` without `[ami]` in the file.
    pub monitor: Option<Arc<NodeMonitor>>,
    /// `None` without `[assistant]` in the file, or without a Mistral key.
    pub assistant: Option<Arc<Assistant>>,
    /// Held while the node is given a command.
    pub(crate) turn: tokio::sync::Mutex<()>,
}

impl Node {
    pub fn new(file: NodeFile, monitor: Option<Arc<NodeMonitor>>) -> Node {
        Node {
            file,
            monitor,
            assistant: None,
            turn: Default::default(),
        }
    }

    /// Start watching the node; its history goes in `out`, the recordings
    /// folder, where a `.env` file may also hold the AMI secret.
    pub fn start(file: NodeFile, out: &Path) -> Result<Node, String> {
        let monitor = match &file.ami {
            None => None,
            Some(ami) => {
                let secret = var_from_env(out, &ami.secret_var).ok_or_else(|| {
                    format!(
                        "node {} needs its AMI secret in {} (environment or {})",
                        file.number,
                        ami.secret_var,
                        out.join(".env").display()
                    )
                })?;
                let db = monitor::history_file(out, &file.number)
                    .map_err(|e| format!("node {}: its history: {e}", file.number))?;
                let m = NodeMonitor::start(monitor::NodeOptions {
                    node: file.number.clone(),
                    ami: ami.address.clone(),
                    user: ami.user.clone(),
                    secret,
                    db,
                    names: ami.names.clone(),
                })
                .map_err(|e| format!("node {}: {e}", file.number))?;
                Some(m)
            }
        };
        let mut node = Node::new(file, monitor);
        if let Some(a) = &node.file.assistant {
            node.assistant = Assistant::new(&node.file, a, node.monitor.clone(), out);
            if node.assistant.is_none() {
                eprintln!(
                    "node {}: no voice assistant without MISTRAL_API_KEY",
                    node.file.number
                );
            }
        }
        Ok(node)
    }

    pub(crate) fn assistant_does(&self, does: Does) -> Result<(), String> {
        let a = self.assistant.as_ref();
        a.ok_or("the voice assistant isn't set up on this scanner")?
            .does(does)
    }

    /// End what it has under way, for when the scanner stops.
    pub fn stop(&self) {
        if let Some(a) = &self.assistant {
            a.stop();
        }
    }
}

/// Which node a request is about: `?node=41759`, or the first.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct Which {
    pub node: Option<String>,
}

impl AppState {
    pub(crate) fn node(&self, number: Option<&str>) -> Result<Arc<Node>, ApiError> {
        match number {
            Some(n) => self.nodes.iter().find(|x| x.file.number == n),
            None => self.nodes.first(),
        }
        .cloned()
        .ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "no such AllStarLink node on this scanner".into(),
        ))
    }
}
