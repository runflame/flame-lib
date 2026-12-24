//! The `flamed` binary: the Flame node as a daemon.

use std::fmt::Write as _;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use deflagation::Contact;
use flamed::config::Config;
use flamed::daemon::{Daemon, tip_height};
use flamestore::SharedNode;
use tokio_util::sync::CancellationToken;

/// The Flame node.
#[derive(Parser)]
#[command(name = "flamed", about = "The Flame node", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs the node until SIGINT or SIGTERM.
    Run {
        /// Its `flamed.toml`.
        #[arg(long, default_value = "./flamed.toml")]
        config: PathBuf,
    },
    /// Derives genesis.json from a network definition.
    Genesis {
        /// The network definition to read.
        #[arg(long)]
        chainparams: PathBuf,
        /// Where to write the genesis.
        #[arg(long, default_value = "./genesis.json")]
        out: PathBuf,
    },
    /// Prints the first receiving address of the wallet whose BIP-39 mnemonic is read from stdin, with no passphrase:
    /// the address a wallet restored from that mnemonic shows first, for a genesis allocation.
    Address {
        /// The network definition whose `network` the address is for.
        #[arg(long)]
        chainparams: PathBuf,
    },
}

fn main() {
    // `Display`, not the `Debug` a `Result`-returning main would print: an error here is for an operator to read.
    if let Err(error) = dispatch() {
        eprintln!("flamed: {error}");
        std::process::exit(1);
    }
}

fn dispatch() -> Result<(), Box<dyn std::error::Error>> {
    match Cli::parse().command {
        Command::Genesis { chainparams, out } => {
            let chainparams = flamestore::config::ChainParamsFile::load(&chainparams)?;
            let genesis = flamestore::genesis::write(&chainparams, &out)?;
            println!(
                "genesis {} with {} allocation(s) -> {}",
                genesis.genesis_hash,
                genesis.contracts.len(),
                out.display()
            );
            Ok(())
        }
        Command::Address { chainparams } => {
            println!("{}", first_address(&chainparams)?);
            Ok(())
        }
        // Built by hand rather than with `#[tokio::main]`, because the other commands must not need a runtime.
        Command::Run { config } => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?
            .block_on(run(config)),
    }
}

/// `m/35263'/network'/0'/0/0` of the mnemonic on stdin, in bech32f. The phrase is a secret: it is never echoed, not
/// even in an error, since a parse error can name the word it stopped at.
fn first_address(chainparams: &std::path::Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::io::Read;

    use flamekd::{Mnemonic, Network, util};
    use flamepayments::SpendAccount;
    use zeroize::Zeroizing;

    let network: Network = flamestore::config::ChainParamsFile::load(chainparams)?
        .network
        .into();
    let mut phrase = Zeroizing::new(String::new());
    std::io::stdin().read_to_string(&mut phrase)?;
    let mnemonic =
        Mnemonic::parse(phrase.trim()).map_err(|_| "stdin is not a valid BIP-39 mnemonic")?;
    let seed = Zeroizing::new(mnemonic.to_seed(""));
    let address = SpendAccount::from_seed(&seed, network, 0)?
        .address_at(util::RECEIVING, 0)?
        .to_bech32(network);
    Ok(address)
}

async fn run(path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load(&path)?;
    #[cfg(feature = "btc-embedded")]
    let bitcoin = config
        .bitcoin
        .as_ref()
        .map(|bitcoin| format!("following {} on {}", bitcoin.peer, bitcoin.network));
    #[cfg(not(feature = "btc-embedded"))]
    let bitcoin: Option<String> = None;

    let daemon = Daemon::start(config).await?;
    {
        let chain = daemon.chain();
        let opened = chain.lock().map_err(|_| "the store's lock is poisoned")?;
        println!(
            "flamed: height {} with {} unspent contract(s), {} block(s) archived",
            opened.tip().height,
            opened.utxo_count()?,
            opened.block_count()
        );
    }
    println!("flamed: link key {}", contact_line(&daemon.contact()));
    println!("flamed: minter key {}", hex(&daemon.minter_key()));
    println!(
        "flamed: Bitcoin: {}",
        bitcoin.as_deref().unwrap_or("none, so no BFT sessions")
    );
    println!("flamed: serving JSON-RPC on http://{}", daemon.rpc_addr());

    // Installed only now, so a signal while the store opens still ends the process on the spot: a block is written to
    // the database whole or not at all, and an operator who stops a long replay should not have to wait it out.
    let mut signals = Termination::install()?;
    let chain = daemon.chain();
    let shutdown = CancellationToken::new();
    let mut running = tokio::spawn(daemon.run(shutdown.clone()));

    let ran = tokio::select! {
        ran = &mut running => ran,
        signal = signals.next() => {
            println!("flamed: {signal}, shutting down (again to force)");
            shutdown.cancel();
            tokio::select! {
                ran = &mut running => ran,
                signal = signals.next() => {
                    eprintln!("flamed: {signal} again, dropping the RPC calls in flight");
                    force_exit(chain).await;
                }
            }
        }
    };
    let height = ran??;
    println!("flamed: stopped at height {height}");
    Ok(())
}

/// `<link key hex>@<address>[,<address>]`, as another node's `trusted` takes it; the key alone if it accepts no links.
fn contact_line(contact: &Contact) -> String {
    let mut line = hex(&contact.key);
    for (index, address) in contact.addresses.iter().enumerate() {
        line.push(if index == 0 { '@' } else { ',' });
        let _ = write!(line, "{address}");
    }
    if contact.addresses.is_empty() {
        line.push_str(" (accepts no links)");
    }
    line
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// Ends the process without waiting for anything but the disk.
///
/// The block archive is written only under the store's lock, so taking it waits out an append already under way, and
/// holding it while the process exits means no other one can start. Everything else lives in memory and is rebuilt
/// or resubmitted after a restart.
async fn force_exit(chain: SharedNode) -> ! {
    let exited = tokio::task::spawn_blocking(move || {
        let guard = chain.lock();
        println!("flamed: stopped at height {}, forced", tip_height(&guard));
        // `exit` runs no destructors, so the guard is never released.
        std::process::exit(1)
    })
    .await;
    // Only a panic in that closure gets here, and it was the lock that panicked: nothing is writing.
    eprintln!("flamed: forced stop failed: {exited:?}");
    std::process::exit(1)
}

/// SIGINT and SIGTERM, as a stream.
///
/// Installing the handlers replaces the default disposition, which is to die on the spot, for the rest of the
/// process. The handlers are made once and kept, so a second signal that arrives while the first is acted on is
/// queued rather than lost.
struct Termination {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

impl Termination {
    #[cfg(unix)]
    fn install() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};

        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// Resolves on the next signal, naming it.
    #[cfg(unix)]
    async fn next(&mut self) -> &'static str {
        tokio::select! {
            _ = self.interrupt.recv() => "SIGINT",
            _ = self.terminate.recv() => "SIGTERM",
        }
    }

    #[cfg(not(unix))]
    fn install() -> std::io::Result<Self> {
        Ok(Self {})
    }

    #[cfg(not(unix))]
    async fn next(&mut self) -> &'static str {
        // A failure to listen is a Ctrl-C this node will never hear, and pending forever is exactly what that looks
        // like.
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
        "Ctrl-C"
    }
}
