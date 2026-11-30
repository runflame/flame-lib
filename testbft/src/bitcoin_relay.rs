use crate::scenario::BITCOIN_BLOCK_SIZE;
use crate::trace::Content;
use crate::{PublicKey, p2p};
use bitcoin::BlockHash;
use bitcoin::hashes::Hash as _;
use btc_integration::watcher::BlockId;
use bytes::{Buf as _, BufMut as _, Bytes, BytesMut};
use commonware_p2p::{Recipients, Sender as _};
use commonware_runtime::IoBuf;
use std::collections::BTreeSet;

const ANNOUNCEMENT: u8 = 0;
const REQUEST: u8 = 1;
const BLOCK: u8 = 2;
/// The tag and the height of the block.
const HEADER: usize = 9;
pub const MAX_MESSAGE: usize = HEADER + *BITCOIN_BLOCK_SIZE.end();
pub const BLOCK_MESSAGE: &str = "bitcoin block";

/// The size a block has on its way between two nodes: the same for every
/// sender, and as random as the hash of the block.
fn size_on_wire(block: BlockId) -> usize {
    let (min, max) = BITCOIN_BLOCK_SIZE.into_inner();
    min + p2p::hash_prefix(block.hash) as usize % (max - min + 1)
}

pub enum Message {
    Announcement(BlockId),
    Request(BlockId),
    Block(BlockId),
}

impl Message {
    pub fn decode(mut bytes: Bytes) -> Option<Self> {
        let tag = bytes.try_get_u8().ok()?;
        let height = bytes.try_get_u64_le().ok()?;
        let hash = BlockHash::from_slice(bytes.get(..BlockHash::LEN)?).ok()?;
        let block = BlockId { height, hash };
        match tag {
            ANNOUNCEMENT => Some(Message::Announcement(block)),
            REQUEST => Some(Message::Request(block)),
            BLOCK => Some(Message::Block(block)),
            _ => None,
        }
    }
}

pub fn content(message: Bytes) -> Option<Content> {
    let (kind, block) = match Message::decode(message)? {
        Message::Announcement(block) => ("bitcoin announcement", block),
        Message::Request(block) => ("bitcoin request", block),
        Message::Block(block) => (BLOCK_MESSAGE, block),
    };
    Some(Content {
        kind,
        bitcoin: Some(block),
        ..Default::default()
    })
}

/// A message of `size` bytes after the header: the hash of the block and
/// padding.
fn encode(tag: u8, block: BlockId, size: usize) -> IoBuf {
    let mut message = BytesMut::with_capacity(HEADER + size);
    message.put_u8(tag);
    message.put_u64_le(block.height);
    message.put_slice(block.hash.as_byte_array());
    message.resize(HEADER + size, 0);
    IoBuf::from(message.freeze())
}

pub struct BitcoinRelay {
    sender: p2p::BitcoinSender,
    requested: BTreeSet<BlockHash>,
}

impl BitcoinRelay {
    pub fn new(sender: p2p::BitcoinSender) -> Self {
        BitcoinRelay {
            sender,
            requested: BTreeSet::new(),
        }
    }

    pub fn announce(&mut self, best: BlockId) {
        self.requested.clear();
        let message = encode(ANNOUNCEMENT, best, BlockHash::LEN);
        self.sender.send(Recipients::All, message, false);
    }

    pub fn request(&mut self, block: BlockId, from: PublicKey) {
        if self.requested.insert(block.hash) {
            let message = encode(REQUEST, block, BlockHash::LEN);
            self.sender.send(Recipients::One(from), message, false);
        }
    }

    pub fn answer(&mut self, to: PublicKey, block: BlockId) {
        let message = encode(BLOCK, block, size_on_wire(block));
        self.sender.send(Recipients::One(to), message, false);
    }

    pub fn awaits(&mut self, block: BlockId) -> bool {
        self.requested.remove(&block.hash)
    }
}
