use crate::Digest;
use bytes::{Bytes, BytesMut};
use commonware_codec::{Read, Write};
use commonware_cryptography::{Hasher, Sha256};
use std::collections::BTreeMap;
use std::{fmt, iter};

pub fn digest_of(block: &[u8]) -> Digest {
    Sha256::hash(&[block])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockName {
    pub digest: Digest,
    pub serial: u64,
    pub height: u64,
}

impl fmt::Display for BlockName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{} h{}", self.serial, self.height)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub serial: u64,
    /// The Bitcoin height the block belongs to.
    pub height: u64,
    pub parent: Digest,
    pub trivial: bool,
    nonce: u64,
}

impl Block {
    /// `size` bytes of padding stand for the transactions.
    fn encode(&self, size: usize) -> Bytes {
        let mut buf = BytesMut::new();
        (
            self.serial,
            self.height,
            self.parent,
            self.trivial,
            self.nonce,
        )
            .write(&mut buf);
        buf.resize(buf.len() + size, 0);
        buf.freeze()
    }

    fn decode(bytes: &Bytes) -> Option<Self> {
        let mut buf = bytes.clone();
        let cfg = ((), (), (), (), ());
        let (serial, height, parent, trivial, nonce) =
            <(u64, u64, Digest, bool, u64)>::read_cfg(&mut buf, &cfg).ok()?;
        Some(Block {
            serial,
            height,
            parent,
            trivial,
            nonce,
        })
    }

    fn follows(&self, parent: &Block) -> bool {
        let next_height = self.height == parent.height + 1;
        let same_height = self.height == parent.height && !self.trivial && !parent.trivial;
        self.serial == parent.serial + 1 && (next_height || same_height)
    }
}

struct Stored {
    block: Block,
    bytes: Bytes,
    /// The node has every block from this one down to genesis, and each of
    /// them follows its parent by the rules.
    linked: bool,
}

pub struct Chain {
    blocks: BTreeMap<Digest, Stored>,
    orphans: BTreeMap<Digest, Vec<Digest>>,
    head: Digest,
}

impl Chain {
    /// The genesis block is trivial: the first block on top of it is of the
    /// next height.
    pub fn new(genesis_height: u64) -> Self {
        let block = Block {
            serial: 0,
            height: genesis_height,
            parent: Sha256::hash(&[b"genesis".as_slice()]),
            trivial: true,
            nonce: 0,
        };
        let bytes = block.encode(0);
        let head = digest_of(&bytes);
        let stored = Stored {
            block,
            bytes,
            linked: true,
        };
        Chain {
            blocks: BTreeMap::from([(head, stored)]),
            orphans: BTreeMap::new(),
            head,
        }
    }

    pub fn head(&self) -> Digest {
        self.head
    }

    pub fn contains(&self, digest: &Digest) -> bool {
        self.blocks.contains_key(digest)
    }

    /// A block that still waits for one of its ancestors is not returned.
    pub fn get(&self, digest: &Digest) -> Option<&Block> {
        let stored = self.blocks.get(digest)?;
        stored.linked.then_some(&stored.block)
    }

    /// Panics unless the block is linked.
    pub fn name(&self, digest: &Digest) -> BlockName {
        let block = self.get(digest).expect("a linked block");
        BlockName {
            digest: *digest,
            serial: block.serial,
            height: block.height,
        }
    }

    pub fn bytes(&self, digest: &Digest) -> Option<&Bytes> {
        self.blocks.get(digest).map(|stored| &stored.bytes)
    }

    /// `from` and the blocks under it, down to genesis or to the first block
    /// the node does not have.
    pub fn ancestors(&self, from: Digest) -> impl Iterator<Item = (Digest, &Block)> {
        let entry = |digest: Digest| Some((digest, &self.blocks.get(&digest)?.block));
        iter::successors(entry(from), move |(_, block)| entry(block.parent))
    }

    pub fn extends(&self, descendant: Digest, ancestor: Digest) -> bool {
        let mut blocks = self.ancestors(descendant);
        blocks.any(|(digest, _)| digest == ancestor)
    }

    pub fn latest(&self, height: u64) -> Option<Digest> {
        let mut blocks = self.ancestors(self.head);
        let (digest, _) = blocks.find(|(_, block)| block.height == height)?;
        Some(digest)
    }

    pub fn missing_parent(&self, digest: &Digest) -> Option<Digest> {
        let stored = self.blocks.get(digest)?;
        let parent = stored.block.parent;
        (!stored.linked && !self.contains(&parent)).then_some(parent)
    }

    /// `None`: these bytes are not a block.
    pub fn insert(&mut self, bytes: Bytes) -> Option<Digest> {
        let block = Block::decode(&bytes)?;
        let digest = digest_of(&bytes);
        if self.contains(&digest) {
            return Some(digest);
        }
        let parent = block.parent;
        let stored = Stored {
            block,
            bytes,
            linked: false,
        };
        self.blocks.insert(digest, stored);
        self.orphans.entry(parent).or_default().push(digest);
        if self.get(&parent).is_some() {
            self.link_children(parent);
        }
        Some(digest)
    }

    fn link_children(&mut self, parent: Digest) {
        let mut linked = vec![parent];
        while let Some(parent) = linked.pop() {
            let parent_block = self.blocks[&parent].block.clone();
            for child in self.orphans.remove(&parent).unwrap_or_default() {
                let stored = self.blocks.get_mut(&child).expect("an orphan is stored");
                if stored.block.follows(&parent_block) {
                    stored.linked = true;
                    linked.push(child);
                }
            }
        }
    }

    fn add(&mut self, block: Block, size: usize) -> Digest {
        let digest = self.insert(block.encode(size));
        digest.expect("an encoded block decodes")
    }

    /// `None`: `parent` is not linked or cannot take a block of this height.
    pub fn build(
        &mut self,
        parent: Digest,
        height: u64,
        nonce: u64,
        size: usize,
    ) -> Option<Digest> {
        let under = self.get(&parent)?;
        let block = Block {
            serial: under.serial + 1,
            height,
            parent,
            trivial: false,
            nonce,
        };
        block.follows(under).then(|| self.add(block, size))
    }

    pub fn close_heights(&mut self, height: u64) -> Vec<Digest> {
        let mut closed = Vec::new();
        loop {
            let head = &self.blocks[&self.head].block;
            if head.height >= height {
                return closed;
            }
            let block = Block {
                serial: head.serial + 1,
                height: head.height + 1,
                parent: self.head,
                trivial: true,
                nonce: 0,
            };
            self.head = self.add(block, 0);
            closed.push(self.head);
        }
    }

    /// Moves the head to a linked block. Returns how many blocks under the
    /// old head are not under the new one.
    pub fn switch(&mut self, to: Digest) -> u64 {
        let old = self.ancestors(self.head);
        let dropped = old.take_while(|(digest, _)| !self.extends(to, *digest));
        let dropped = dropped.count() as u64;
        self.head = to;
        dropped
    }
}
