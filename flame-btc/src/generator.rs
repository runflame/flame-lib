//! A regtest chain made on the spot, served over Bitcoin P2P: blocks on any parent, so forks and reorgs come on
//! demand, with whatever transactions a test puts in. Their inputs carry no signatures, and outputs are `OP_TRUE`;
//! amounts are not balanced. A node that does not check scripts and amounts, as this crate's does not, takes them;
//! Bitcoin Core would not.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bitcoin::absolute::LockTime;
use bitcoin::block::{Header, Version};
use bitcoin::hashes::Hash;
use bitcoin::opcodes::OP_TRUE;
use bitcoin::p2p::Magic;
use bitcoin::p2p::message::NetworkMessage;
use bitcoin::p2p::message_blockdata::Inventory;
use bitcoin::script::Builder;
use bitcoin::transaction::Version as TxVersion;
use bitcoin::{
    Amount, Block, BlockHash, Network, OutPoint, ScriptBuf, Sequence, Target, Transaction, TxIn,
    TxMerkleNode, TxOut, Witness,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::p2p::{read_message, version, write_message};

/// At most this many headers go in one answer, as Bitcoin Core sends.
const MAX_HEADERS: usize = 2000;

/// A regtest chain.
#[derive(Debug)]
pub struct Generator {
    /// Every block mined, with its height.
    blocks: HashMap<BlockHash, (Block, u32)>,
    best: BlockHash,
    /// Tells the peers served of a new best block.
    tips: watch::Sender<BlockHash>,
    /// Makes each coinbase unique.
    mined: i64,
}

impl Default for Generator {
    fn default() -> Self {
        Self::new()
    }
}

impl Generator {
    /// Regtest at genesis.
    #[must_use]
    pub fn new() -> Self {
        let genesis = bitcoin::constants::genesis_block(Network::Regtest);
        let hash = genesis.block_hash();
        Self {
            blocks: HashMap::from([(hash, (genesis, 0))]),
            best: hash,
            tips: watch::channel(hash).0,
            mined: 0,
        }
    }

    /// The genesis hash.
    #[must_use]
    pub fn genesis(&self) -> BlockHash {
        bitcoin::constants::genesis_block(Network::Regtest).block_hash()
    }

    /// The best block: the highest, the first mined among equals.
    #[must_use]
    pub const fn best(&self) -> BlockHash {
        self.best
    }

    /// A block mined, with its height.
    #[must_use]
    pub fn block(&self, hash: &BlockHash) -> Option<(&Block, u32)> {
        self.blocks
            .get(hash)
            .map(|(block, height)| (block, *height))
    }

    /// The output of the coinbase of `hash`.
    ///
    /// # Panics
    ///
    /// If no such block was mined.
    #[must_use]
    pub fn coinbase(&self, hash: &BlockHash) -> OutPoint {
        let (block, _) = &self.blocks[hash];
        OutPoint {
            txid: block.txdata[0].compute_txid(),
            vout: 0,
        }
    }

    /// Mines a block on `parent` with a coinbase and `transactions`, ten minutes after it; it is the best block if it
    /// is higher than the best one.
    ///
    /// # Panics
    ///
    /// If `parent` was not mined.
    pub fn mine(&mut self, parent: BlockHash, transactions: Vec<Transaction>) -> BlockHash {
        let (previous, height) = {
            let (block, height) = &self.blocks[&parent];
            (block.header, height + 1)
        };
        self.mined += 1;
        let coinbase = Transaction {
            version: TxVersion::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::null(),
                script_sig: Builder::new()
                    .push_int(i64::from(height))
                    .push_int(self.mined)
                    .into_script(),
                sequence: Sequence::MAX,
                witness: Witness::new(),
            }],
            output: vec![anyone(Amount::from_int_btc(50))],
        };
        let mut block = Block {
            header: Header {
                version: Version::TWO,
                prev_blockhash: parent,
                merkle_root: TxMerkleNode::all_zeros(),
                time: previous.time + 600,
                bits: previous.bits,
                nonce: 0,
            },
            txdata: std::iter::once(coinbase).chain(transactions).collect(),
        };
        // A block with witness data commits to it in its coinbase (BIP141).
        let witnessed = block.txdata[1..]
            .iter()
            .any(|tx| tx.input.iter().any(|input| !input.witness.is_empty()));
        if witnessed {
            block.txdata[0].input[0].witness = Witness::from_slice(&[[0; 32]]);
            let root = block.witness_root().expect("has a coinbase");
            let commitment = Block::compute_witness_commitment(&root, &[0; 32]);
            let script = [
                &[0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed][..],
                commitment.as_byte_array(),
            ]
            .concat();
            block.txdata[0].output.push(TxOut {
                value: Amount::ZERO,
                script_pubkey: ScriptBuf::from_bytes(script),
            });
        }
        block.header.merkle_root = block.compute_merkle_root().expect("has a coinbase");
        while block
            .header
            .validate_pow(Target::from_compact(block.header.bits))
            .is_err()
        {
            block.header.nonce += 1;
        }
        let hash = block.block_hash();
        self.blocks.insert(hash, (block, height));
        if height > self.blocks[&self.best].1 {
            self.best = hash;
            self.tips.send_replace(hash);
        }
        hash
    }

    /// A transaction spending `inputs` into `outputs` outputs of one coin each, with no signatures.
    #[must_use]
    pub fn spend(inputs: &[OutPoint], outputs: usize) -> Transaction {
        Transaction {
            version: TxVersion::TWO,
            lock_time: LockTime::ZERO,
            input: inputs
                .iter()
                .map(|&previous_output| TxIn {
                    previous_output,
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::MAX,
                    witness: Witness::new(),
                })
                .collect(),
            output: (0..outputs).map(|_| anyone(Amount::ONE_BTC)).collect(),
        }
    }

    /// The best chain, from genesis.
    fn best_chain(&self) -> Vec<BlockHash> {
        let mut chain = vec![self.best];
        while let Some((block, height)) = self.blocks.get(chain.last().expect("not empty"))
            && *height > 0
        {
            chain.push(block.header.prev_blockhash);
        }
        chain.reverse();
        chain
    }

    /// The headers of the best chain after the first locator hash on it, as a `getheaders` is answered.
    fn headers_after(&self, locator: &[BlockHash]) -> Vec<Header> {
        let chain = self.best_chain();
        let start = locator
            .iter()
            .find_map(|hash| chain.iter().position(|on| on == hash))
            .unwrap_or(0);
        chain[start + 1..]
            .iter()
            .take(MAX_HEADERS)
            .map(|hash| self.blocks[hash].0.header)
            .collect()
    }
}

fn anyone(value: Amount) -> TxOut {
    TxOut {
        value,
        script_pubkey: Builder::new().push_opcode(OP_TRUE).into_script(),
    }
}

/// Serves `generator` to whoever connects to `listener`, until `shutdown`: headers, blocks, and an announcement of
/// each new best block.
///
/// # Errors
///
/// If the listener fails.
pub async fn serve(
    generator: Arc<Mutex<Generator>>,
    listener: TcpListener,
    shutdown: CancellationToken,
) -> io::Result<()> {
    loop {
        let (stream, peer) = tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            accepted = listener.accept() => accepted?,
        };
        let tips = lock(&generator).tips.subscribe();
        tokio::spawn(serve_peer(
            Arc::clone(&generator),
            stream,
            peer,
            tips,
            shutdown.clone(),
        ));
    }
}

async fn serve_peer(
    generator: Arc<Mutex<Generator>>,
    stream: TcpStream,
    peer: SocketAddr,
    mut tips: watch::Receiver<BlockHash>,
    shutdown: CancellationToken,
) -> io::Result<()> {
    let magic = Magic::from(Network::Regtest);
    let (mut reader, mut writer) = stream.into_split();
    loop {
        let replies = tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            changed = tips.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                vec![NetworkMessage::Inv(vec![Inventory::Block(*tips.borrow_and_update())])]
            }
            message = read_message(&mut reader, magic) => answer(&lock(&generator), peer, message?),
        };
        for reply in replies {
            write_message(&mut writer, magic, reply).await?;
        }
    }
}

fn answer(generator: &Generator, peer: SocketAddr, message: NetworkMessage) -> Vec<NetworkMessage> {
    match message {
        NetworkMessage::Version(_) => vec![version(peer, 0), NetworkMessage::Verack],
        NetworkMessage::Ping(nonce) => vec![NetworkMessage::Pong(nonce)],
        NetworkMessage::GetHeaders(request) => {
            vec![NetworkMessage::Headers(
                generator.headers_after(&request.locator_hashes),
            )]
        }
        NetworkMessage::GetData(items) => items
            .iter()
            .filter_map(|item| match item {
                Inventory::Block(hash) | Inventory::WitnessBlock(hash) => generator.block(hash),
                _ => None,
            })
            .map(|(block, _)| NetworkMessage::Block(block.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

fn lock(generator: &Mutex<Generator>) -> MutexGuard<'_, Generator> {
    generator.lock().unwrap_or_else(PoisonError::into_inner)
}
