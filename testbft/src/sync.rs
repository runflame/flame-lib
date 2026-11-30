use crate::chain::{Chain, digest_of};
use crate::trace::Content;
use crate::{Digest, PublicKey, p2p};
use bytes::{Buf as _, BufMut as _, Bytes, BytesMut};
use commonware_codec::DecodeExt as _;
use commonware_p2p::{Recipients, Sender as _};
use commonware_runtime::IoBuf;
use std::collections::BTreeSet;

const REQUEST: u8 = 0;
const BLOCK: u8 = 1;
/// How many blocks answer one request.
const BATCH: usize = 32;

pub enum Message {
    Request(Digest),
    Block(Bytes),
}

impl Message {
    pub fn decode(mut bytes: Bytes) -> Option<Self> {
        match bytes.try_get_u8().ok()? {
            REQUEST => Some(Message::Request(Digest::decode(bytes).ok()?)),
            BLOCK => Some(Message::Block(bytes)),
            _ => None,
        }
    }
}

pub fn block_content(block: Bytes) -> Option<Content> {
    Some(Content {
        kind: "block",
        block: Some(digest_of(&block)),
        ..Default::default()
    })
}

pub fn content(message: Bytes) -> Option<Content> {
    match Message::decode(message)? {
        Message::Request(_) => Some(Content {
            kind: "block request",
            ..Default::default()
        }),
        Message::Block(block) => block_content(block),
    }
}

fn encode(tag: u8, payload: &[u8]) -> IoBuf {
    let mut message = BytesMut::with_capacity(1 + payload.len());
    message.put_u8(tag);
    message.put_slice(payload);
    IoBuf::from(message.freeze())
}

pub struct BlockSync {
    sender: p2p::Sender,
    requested: BTreeSet<Digest>,
}

impl BlockSync {
    pub fn new(sender: p2p::Sender) -> Self {
        BlockSync {
            sender,
            requested: BTreeSet::new(),
        }
    }

    pub fn request(&mut self, block: Digest, from: Recipients<PublicKey>) {
        if self.requested.insert(block) {
            self.sender
                .send(from, encode(REQUEST, block.as_ref()), false);
        }
    }

    pub fn retry(&mut self) {
        self.requested.clear();
    }

    pub fn answer(&mut self, to: PublicKey, block: Digest, chain: &Chain) {
        let blocks = chain.ancestors(block).take(BATCH);
        let mut blocks: Vec<Digest> = blocks.map(|(digest, _)| digest).collect();
        // Oldest first: each block finds its parent at the peer.
        blocks.reverse();
        for digest in blocks {
            let bytes = chain.bytes(&digest).expect("a block of the chain");
            let to = Recipients::One(to.clone());
            self.sender.send(to, encode(BLOCK, bytes), false);
        }
    }
}
