//! The daemon as `flamed run` starts it: from a `flamed.toml`, serving wallets' JSON-RPC, keeping its keys across
//! restarts, and stopping when asked.

mod common;

use std::fs;

use flamed::config::Config;
use flamed::daemon::Daemon;
use flamed_rpc::{FlamedApiClient as _, HttpClientBuilder};
use tokio_util::sync::CancellationToken;

/// A `flamed.toml` in `dir` for the genesis there: everything on loopback, ports the system picks.
fn config(dir: &std::path::Path) -> Config {
    let genesis = common::genesis(dir);
    let text = format!(
        "data_dir = {data:?}\ngenesis = {genesis:?}\nrpc_bind = \"127.0.0.1:0\"\n\n[links]\nlisten = \"127.0.0.1:0\"\n",
        data = dir.join("data").display().to_string(),
        genesis = genesis.display().to_string(),
    );
    let path = dir.join("flamed.toml");
    fs::write(&path, text).unwrap();
    Config::load(&path).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_serves_wallets_keeps_its_keys_and_stops_when_asked() {
    let dir = tempfile::TempDir::new().unwrap();
    let config = config(dir.path());

    let daemon = Daemon::start(config.clone()).await.unwrap();
    let contact = daemon.contact();
    let minter = daemon.minter_key();
    let client = HttpClientBuilder::default()
        .build(format!("http://{}", daemon.rpc_addr()))
        .unwrap();
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(daemon.run(shutdown.clone()));

    assert_eq!(client.tip().await.unwrap().height, 0);

    shutdown.cancel();
    running.await.unwrap().unwrap();
    assert!(
        client.tip().await.is_err(),
        "the RPC server stops with the daemon"
    );

    let again = Daemon::start(config).await.unwrap();
    assert_eq!(again.contact().key, contact.key, "the link key is kept");
    assert_eq!(again.minter_key(), minter, "the BFT key is kept");
}
