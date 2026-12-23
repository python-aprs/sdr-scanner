//! The AllStarLink nodes this scanner looks after. Each is described by one
//! file (`serve --node`, see [`file`]): its number, how to watch it, and
//! what people can have it do.
//!
//! - [`monitor`]: what the node is doing now and its history, over AMI.
//! - [`commands`]: what it can be told, on the Node page or over the air
//!   with a one-time code ([`crate::otp`]).
//! - [`render`]: the node's part of the Asterisk configuration.

pub mod commands;
pub(crate) mod control;
pub mod file;
pub mod monitor;
pub mod render;

use crate::*;
use file::NodeFile;
use monitor::NodeMonitor;
use std::path::Path;

/// One node: its file, and the link to its Asterisk.
pub struct Node {
    pub file: NodeFile,
    /// `None` without `[ami]` in the file.
    pub monitor: Option<Arc<NodeMonitor>>,
    /// Held while the node is given a command.
    pub(crate) turn: tokio::sync::Mutex<()>,
}

impl Node {
    pub fn new(file: NodeFile, monitor: Option<Arc<NodeMonitor>>) -> Node {
        Node {
            file,
            monitor,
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
        Ok(Node::new(file, monitor))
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
