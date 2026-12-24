//! The daemon: a [`FullNode`] as a `flamed.toml` says, with its store's JSON-RPC served to wallets.
//!
//! `flamed run` is this and the signals around it; it lives here, apart from `main`, so tests run it in-process.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{LockResult, MutexGuard};

use deflagation::Contact;
use flamestore::rpc::ServerHandle;
use flamestore::{GenesisFile, Node, NodeError, SharedNode};
use tokio_util::sync::CancellationToken;

use crate::FullNode;
use crate::config::Config;
use crate::minters::Key;

/// A node started: open, linking, and serving wallets; [`Daemon::run`] runs it.
pub struct Daemon {
    node: FullNode,
    chain: SharedNode,
    rpc: SocketAddr,
    handle: ServerHandle,
}

impl Daemon {
    /// Opens the node `config` describes, takes its link socket, and starts serving JSON-RPC.
    ///
    /// # Errors
    ///
    /// If the genesis or the store does not open, a secret does not read, or a socket cannot be taken.
    pub async fn start(config: Config) -> Result<Self, DaemonError> {
        let path = config.store.genesis_path();
        let genesis =
            GenesisFile::load(&path).map_err(|source| DaemonError::Genesis { path, source })?;
        let settings = config.settings()?;
        let node = FullNode::open(genesis, config.store.clone(), settings)?;
        #[cfg(feature = "btc-embedded")]
        let node = match &config.bitcoin {
            Some(bitcoin) => node.with_bitcoin(crate::bitcoin::BitcoinLink::new(
                bitcoin.network,
                bitcoin.peer,
            )),
            None => node,
        };
        let chain = node.chain();
        let (rpc, handle) = flamestore::serve(node.chain(), config.store.rpc_bind)
            .await
            .map_err(DaemonError::Rpc)?;
        Ok(Self {
            node,
            chain,
            rpc,
            handle,
        })
    }

    /// Where wallets' JSON-RPC listens.
    #[must_use]
    pub const fn rpc_addr(&self) -> SocketAddr {
        self.rpc
    }

    /// What it takes to dial this node: its link key, and where it accepts links.
    #[must_use]
    pub fn contact(&self) -> Contact {
        self.node.contact()
    }

    /// Its BFT key: what its seal chain's `ID01` names for it to mint.
    #[must_use]
    pub fn minter_key(&self) -> Key {
        self.node.minter_key()
    }

    /// Its chain, shared.
    #[must_use]
    pub fn chain(&self) -> SharedNode {
        self.chain.clone()
    }

    /// Runs until `shutdown` or until the chain fails; then stops serving, answering the calls in flight first, and
    /// waits until nothing works on the store. Gives the height it stopped at.
    ///
    /// # Errors
    ///
    /// The chain's failure.
    pub async fn run(self, shutdown: CancellationToken) -> Result<u64, DaemonError> {
        let Self {
            node,
            chain,
            handle,
            ..
        } = self;
        let ran = node.run(shutdown.clone()).await;
        shutdown.cancel();
        // `Err` only means it had already stopped.
        let _ = handle.stop();
        handle.stopped().await;
        // Each RPC call does its work on the blocking pool, and a client that hangs up drops the future but not the
        // work, so the server stopping does not mean the store is idle. Taking the lock does.
        let height = tokio::task::spawn_blocking(move || tip_height(&chain.lock()))
            .await
            .map_err(|error| DaemonError::Rpc(io::Error::other(error)))?;
        ran?;
        Ok(height)
    }
}

/// The tip height behind a lock that may be poisoned.
#[must_use]
pub fn tip_height(guard: &LockResult<MutexGuard<'_, Node>>) -> u64 {
    match guard {
        Ok(node) => node.tip().height,
        Err(poisoned) => poisoned.get_ref().tip().height,
    }
}

/// Why the daemon did not start, or stopped.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// The genesis file.
    #[error("genesis {path}: {source}")]
    Genesis {
        /// Where it was looked for.
        path: PathBuf,
        /// Why it did not read.
        source: flamestore::config::ConfigError,
    },
    /// Opening the store, a secret, or the link socket.
    #[error(transparent)]
    Open(#[from] io::Error),
    /// The JSON-RPC server.
    #[error("JSON-RPC: {0}")]
    Rpc(io::Error),
    /// The chain, which cannot carry on.
    #[error(transparent)]
    Chain(#[from] NodeError),
}
