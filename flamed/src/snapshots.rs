//! Snapshots on the wire: a node serves the state of every [`EVERY`]th finalized block, and a node starting afresh
//! takes one, trusted only once a block at or above it is sealed on its own Bitcoin chain.
//!
//! An [`Offer`] carries the head of the state ([`StateParts::head`]) and flamechain headers that ascend one by one, each the parent of the next. They run from the last
//! closing block at or below the snapshot block that bears a time (at least the snapshot's parent; genesis if none
//! does), up to the lowest block at or above it that is sealed. The taker checks the links, the seal and the head
//! against the snapshot's header ([`Offer::check`]). From the headers it has the BFT [`Root`], its closing time
//! proven too. Then it [`Ask`]s the offering peer for the rest of the state, as many parts at a time as fit in a
//! message, and checks each part as it comes ([`Taking`], `flamechain::parts`).
//!
//! A node started from a snapshot lacks the coins below it. Once live, it walks a peer's coin set in id order a
//! message at a time ([`Message::AskCoins`], [`Message::Coins`]); `flamestore` proves each coin at its own tip.
//!
//! The traffic is the node's, not BFT's: messages of types of their own, [`REQUEST`], [`OFFER`], [`ASK`],
//! [`PARTS`], [`ASK_COINS`] and [`COINS`], on BFT's `BULK` channel.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use deflagation_bft::chain::{GENESIS, Header, Id, MAX_MESSAGE, Root};
use flamechain::parts::{ActorKey, Restoring, StateParts, Wanted};
use flamechain::{BlockHeader, ChainParams};
use flamestore::Coins;

/// How far apart the finalized blocks a node keeps snapshots of are, by height.
pub const EVERY: u64 = 144;

/// The message type of a request for a peer's newest snapshot: the type byte alone.
pub const REQUEST: u8 = 40;

/// The message type of an [`Offer`].
pub const OFFER: u8 = 41;

/// The message type of an [`Ask`].
pub const ASK: u8 = 42;

/// The message type of [`Parts`].
pub const PARTS: u8 = 43;

/// The message type of [`Message::AskCoins`].
pub const ASK_COINS: u8 = 44;

/// The message type of [`Message::Coins`].
pub const COINS: u8 = 45;

/// How many parts an [`Ask`] asks for at most.
pub const MOST_ASKED: usize = 4096;

/// How many headers an offer carries at most.
pub const MAX_PROOF: usize = 10_000;

/// How many snapshots a node keeps that no seal covers yet: the oldest of them, and the newest. A seal lands on Bitcoin
/// a block after the Flame block it seals, so the snapshot it covers is rarely the newest.
const PENDING: usize = 8;

/// The BFT id of the block of `header`: genesis as BFT knows it at height 0; a minter number of `u32::MAX`, a trivial
/// block's, as no minter.
#[must_use]
pub fn id_of(header: &BlockHeader) -> Id {
    let hash = header.id().into_bytes();
    if header.height == 0 {
        return Id { hash, ..GENESIS };
    }
    Id {
        height: header.height,
        epoch: header.slot.session,
        round: header.slot.round,
        minter: if header.slot.minter == u32::MAX {
            usize::MAX
        } else {
            header.slot.minter as usize
        },
        hash,
    }
}

/// The BFT header of the block of `header`, its parent's header `parent`.
#[must_use]
pub fn bft_header(header: &BlockHeader, parent: &BlockHeader) -> Header {
    header_on(header, id_of(parent))
}

/// The BFT header of the block of `header`, its parent's BFT id `parent`.
fn header_on(header: &BlockHeader, parent: Id) -> Header {
    Header {
        id: id_of(header),
        parent,
        size: header.size,
        time: header.time,
        last: header.slot.last,
        body: header.contents(),
    }
}

/// The root BFT starts from on the block of `tip`, above genesis `genesis`: its BFT header, its parent's header read
/// from `below` by height, and the time of the last closing block at or below it that bears one, the headers below
/// read from `below` too. Genesis bears no time, and its header is never read: its hash is all BFT knows of it.
/// `None` if a header it needs is missing, or more than [`MAX_PROOF`] of them are.
#[must_use]
pub fn root(
    tip: &BlockHeader,
    genesis: [u8; 32],
    below: impl Fn(u64) -> Option<BlockHeader>,
) -> Option<Root> {
    let parent = match tip.height.checked_sub(1)? {
        0 => Id {
            hash: genesis,
            ..GENESIS
        },
        height => id_of(&below(height)?),
    };
    let mut at = tip.clone();
    let mut read = 0;
    let closing_time = loop {
        if at.slot.last && at.time.is_some() {
            break at.time;
        }
        if at.height <= 1 {
            break None;
        }
        read += 1;
        if read > MAX_PROOF {
            return None;
        }
        at = below(at.height - 1)?;
    };
    Some(Root {
        header: header_on(tip, parent),
        closing_time,
    })
}

/// The file in a node's data directory that keeps the headers below the snapshot it started from, as [`Fetched`]'s
/// `lower`: `count (4, LE) ‖ count × (length (4, LE) ‖ header)`.
const LOWER: &str = "snapshot-headers.bin";

/// Keeps `lower`, the headers up to the snapshot a node starts from, in its data directory `dir`: written whole
/// under another name first, so a node never reads half of them.
///
/// # Errors
///
/// If it cannot write them, or a header does not encode.
pub fn save_lower(dir: &Path, lower: &[BlockHeader]) -> io::Result<()> {
    let mut bytes = u32::try_from(lower.len())
        .map_err(io::Error::other)?
        .to_le_bytes()
        .to_vec();
    for header in lower {
        put_sized(&header.to_bytes().map_err(io::Error::other)?, &mut bytes);
    }
    fs::create_dir_all(dir)?;
    let path = dir.join(LOWER);
    let partial = path.with_extension("partial");
    let mut file = fs::File::create(&partial)?;
    io::Write::write_all(&mut file, &bytes)?;
    file.sync_all()?;
    fs::rename(&partial, &path)
}

/// The headers [`save_lower`] kept in data directory `dir`, of flamechain version `version`: none if it kept none.
///
/// # Errors
///
/// If it cannot read them, or they do not decode.
pub fn load_lower(dir: &Path, version: u32) -> io::Result<Vec<BlockHeader>> {
    let bytes = match fs::read(dir.join(LOWER)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let malformed = || io::Error::new(io::ErrorKind::InvalidData, LOWER);
    let mut input = &bytes[..];
    let count = u32::from_le_bytes(take(&mut input).ok_or_else(malformed)?) as usize;
    let headers = (0..count.min(MAX_PROOF))
        .map(|_| {
            let bytes = take_sized(&mut input)?;
            BlockHeader::from_bytes_bounded(bytes, version).ok()
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(malformed)?;
    if count > MAX_PROOF || !input.is_empty() {
        return Err(malformed());
    }
    Ok(headers)
}

/// What a node tells another of snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Asks for the peer's newest snapshot.
    Request,
    /// A snapshot.
    Offer(Offer),
    /// Asks for parts of a snapshot's state.
    Ask(Ask),
    /// Parts of a snapshot's state.
    Parts(Parts),
    /// Asks for the peer's unspent coins with ids after this one, or from the first: `type (1) ‖ flag (1) ‖ id (32)
    /// if the flag is 1`.
    AskCoins(Option<[u8; 32]>),
    /// Unspent coins, in id order, proven at the block at `height`, and where each came from: `type (1) ‖ coins`, as
    /// [`Coins::to_bytes`] encodes them. None and not done if the peer lacks some itself.
    Coins(Coins),
}

impl Message {
    /// Its bytes on the wire.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Request => vec![REQUEST],
            Self::Offer(offer) => offer.encode(),
            Self::Ask(ask) => ask.encode(),
            Self::Parts(parts) => parts.encode(),
            Self::AskCoins(after) => match after {
                None => vec![ASK_COINS, 0],
                Some(id) => [&[ASK_COINS, 1][..], id].concat(),
            },
            Self::Coins(coins) => [&[COINS][..], &coins.to_bytes()].concat(),
        }
    }

    /// The message of `bytes`, its headers of flamechain version `version`; `None` if they are not one.
    #[must_use]
    pub fn decode(bytes: &[u8], version: u32) -> Option<Self> {
        match bytes.split_first()? {
            (&REQUEST, []) => Some(Self::Request),
            (&OFFER, _) => Offer::decode(bytes, version).map(Self::Offer),
            (&ASK, rest) => Ask::decode(rest).map(Self::Ask),
            (&PARTS, rest) => Parts::decode(rest).map(Self::Parts),
            (&ASK_COINS, [0]) => Some(Self::AskCoins(None)),
            (&ASK_COINS, [1, id @ ..]) => Some(Self::AskCoins(Some(id.try_into().ok()?))),
            (&COINS, rest) => Coins::from_bytes(rest).map(Self::Coins),
            _ => None,
        }
    }
}

/// A snapshot as offered: `type (1) ‖ height (8, LE) ‖ count (4, LE) ‖ count × (length (4, LE) ‖ header) ‖
/// length (4, LE) ‖ head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The height of the snapshot block.
    pub height: u64,
    /// The headers, ascending, from below the snapshot block to a sealed block.
    pub headers: Vec<BlockHeader>,
    /// The head of the state after the snapshot block ([`StateParts::head`]).
    pub head: Arc<[u8]>,
}

/// Asks for parts of the state of the snapshot at `height`: `type (1) ‖ height (8, LE) ‖ count (4, LE) ‖ count ×
/// cell id (32) ‖ count (4, LE) ‖ count × actor id (32)`, each count at most [`MOST_ASKED`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// The height of the snapshot block.
    pub height: u64,
    /// The parts it asks for.
    pub wanted: Wanted,
}

/// Parts of the state of the snapshot at `height`, of those asked for: `type (1) ‖ height (8, LE) ‖ count (4, LE) ‖
/// count × (length (4, LE) ‖ cell record) ‖ count (4, LE) ‖ count × (actor id (32) ‖ length (4, LE) ‖ envelope)`.
/// None if the server no longer keeps that snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parts {
    /// The height of the snapshot block.
    pub height: u64,
    /// Cells of the actor trie, each as `Cell::encode_record` encodes it.
    pub cells: Vec<Vec<u8>>,
    /// Actors' envelopes, encoded.
    pub actors: Vec<(ActorKey, Vec<u8>)>,
}

/// A snapshot being taken: its offer trusted, its state fetched in parts.
#[derive(Debug)]
pub struct Taking {
    /// Where BFT starts.
    pub root: Root,
    /// The headers of the offer up to the snapshot block.
    pub lower: Vec<BlockHeader>,
    restoring: Restoring,
}

/// A snapshot taken: what BFT starts from, and what `flamestore` installs.
#[derive(Debug, Clone)]
pub struct Fetched {
    /// Where BFT starts.
    pub root: Root,
    /// The snapshot block's header.
    pub header: BlockHeader,
    /// The state after it, as `Blockchain::snapshot` encodes it.
    pub state: Vec<u8>,
    /// The headers of the offer up to the snapshot block, which the node offers on in its own snapshots.
    pub lower: Vec<BlockHeader>,
}

/// Why an offer is not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// A header is not the parent of the next, or the first is a genesis other than the chain's.
    Unlinked,
    /// The snapshot block, or its parent, is not among the headers.
    Missing,
    /// No closing block bearing a time is among the headers at or below the snapshot block, and they do not reach
    /// genesis.
    NoClosingTime,
    /// The top block is not sealed on the node's Bitcoin chain.
    Unsealed,
    /// The snapshot block's header does not commit to the head of the state, or to a part of it.
    State,
    /// The server no longer keeps the snapshot.
    Gone,
}

/// Writes `bytes` after their 4-byte length.
fn put_sized(bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&u32::try_from(bytes.len()).expect("bounded").to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Takes `N` bytes off `input`.
fn take<const N: usize>(input: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = input.split_first_chunk::<N>()?;
    *input = rest;
    Some(*head)
}

/// Takes a 4-byte count off `input`: `None` if `input` could not hold that many items of `least` bytes each.
fn take_count(input: &mut &[u8], least: usize) -> Option<usize> {
    let count = u32::from_le_bytes(take(input)?) as usize;
    (count <= input.len() / least).then_some(count)
}

/// Writes a 4-byte count.
fn put_count(count: usize, out: &mut Vec<u8>) {
    out.extend_from_slice(&u32::try_from(count).expect("bounded").to_le_bytes());
}

impl Ask {
    /// Its bytes on the wire.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![ASK];
        out.extend_from_slice(&self.height.to_le_bytes());
        put_count(self.wanted.cells.len(), &mut out);
        self.wanted
            .cells
            .iter()
            .for_each(|id| out.extend_from_slice(id));
        put_count(self.wanted.actors.len(), &mut out);
        self.wanted
            .actors
            .iter()
            .for_each(|id| out.extend_from_slice(id));
        out
    }

    /// The ask of `input`, past its type.
    fn decode(mut input: &[u8]) -> Option<Self> {
        let height = u64::from_le_bytes(take(&mut input)?);
        let ids = |input: &mut &[u8]| {
            let count = take_count(input, 32).filter(|&count| count <= MOST_ASKED)?;
            (0..count)
                .map(|_| take::<32>(input))
                .collect::<Option<Vec<_>>>()
        };
        let cells = ids(&mut input)?;
        let actors = ids(&mut input)?;
        input.is_empty().then_some(Self {
            height,
            wanted: Wanted { cells, actors },
        })
    }
}

impl Parts {
    /// Its bytes on the wire.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![PARTS];
        out.extend_from_slice(&self.height.to_le_bytes());
        put_count(self.cells.len(), &mut out);
        self.cells.iter().for_each(|cell| put_sized(cell, &mut out));
        put_count(self.actors.len(), &mut out);
        for (id, envelope) in &self.actors {
            out.extend_from_slice(id);
            put_sized(envelope, &mut out);
        }
        out
    }

    /// The parts of `input`, past its type.
    fn decode(mut input: &[u8]) -> Option<Self> {
        let height = u64::from_le_bytes(take(&mut input)?);
        let count = take_count(&mut input, 4)?;
        let cells = (0..count)
            .map(|_| take_sized(&mut input).map(<[u8]>::to_vec))
            .collect::<Option<Vec<_>>>()?;
        let count = take_count(&mut input, 36)?;
        let actors = (0..count)
            .map(|_| Some((take::<32>(&mut input)?, take_sized(&mut input)?.to_vec())))
            .collect::<Option<Vec<_>>>()?;
        input.is_empty().then_some(Self {
            height,
            cells,
            actors,
        })
    }

    /// Whether it carries nothing: the server no longer keeps the snapshot.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty() && self.actors.is_empty()
    }
}

impl Taking {
    /// The height of the snapshot block.
    #[must_use]
    pub fn height(&self) -> u64 {
        self.restoring.header().height
    }

    /// The snapshot block's header.
    #[must_use]
    pub fn header(&self) -> &BlockHeader {
        self.restoring.header()
    }

    /// What it asks the server for next.
    #[must_use]
    pub fn ask(&self) -> Ask {
        Ask {
            height: self.height(),
            wanted: self.restoring.wanted(MOST_ASKED),
        }
    }

    /// Takes `parts`, each checked against what the snapshot block's header commits to. Parts of another snapshot are
    /// ignored; a part it has already changes nothing.
    ///
    /// # Errors
    ///
    /// [`Refused::Gone`] if they are empty, [`Refused::State`] if a part fails its check.
    pub fn take(&mut self, parts: &Parts) -> Result<(), Refused> {
        if parts.height != self.height() {
            return Ok(());
        }
        if parts.is_empty() {
            return Err(Refused::Gone);
        }
        for cell in &parts.cells {
            self.restoring.add_cell(cell).map_err(|_| Refused::State)?;
        }
        for (id, envelope) in &parts.actors {
            self.restoring
                .add_actor(*id, envelope)
                .map_err(|_| Refused::State)?;
        }
        Ok(())
    }

    /// Whether it has every part of the state.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        self.restoring.is_whole()
    }

    /// The snapshot taken.
    ///
    /// # Errors
    ///
    /// [`Refused::State`] if it is not whole, or the whole is not the state the header commits to.
    pub fn finish(self) -> Result<Fetched, Refused> {
        let header = self.restoring.header().clone();
        let state = self.restoring.finish().map_err(|_| Refused::State)?;
        Ok(Fetched {
            root: self.root,
            header,
            state,
            lower: self.lower,
        })
    }
}

/// Takes bytes of a 4-byte length off `input`.
fn take_sized<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = u32::from_le_bytes(take(input)?) as usize;
    let (bytes, rest) = input.split_at_checked(length)?;
    *input = rest;
    Some(bytes)
}

impl Offer {
    /// Its bytes on the wire.
    ///
    /// # Panics
    ///
    /// If a header does not encode, which a header read or built never fails to.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![OFFER];
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(self.headers.len())
                .expect("bounded")
                .to_le_bytes(),
        );
        for header in &self.headers {
            put_sized(&header.to_bytes().expect("a header encodes"), &mut out);
        }
        put_sized(&self.head, &mut out);
        out
    }

    /// The offer of `bytes`, its headers of version `version`.
    fn decode(bytes: &[u8], version: u32) -> Option<Self> {
        let mut input = bytes.strip_prefix(&[OFFER])?;
        let height = u64::from_le_bytes(take(&mut input)?);
        let count = u32::from_le_bytes(take(&mut input)?) as usize;
        if count > MAX_PROOF {
            return None;
        }
        let headers = (0..count)
            .map(|_| BlockHeader::from_bytes_bounded(take_sized(&mut input)?, version).ok())
            .collect::<Option<Vec<_>>>()?;
        let head = take_sized(&mut input)?.into();
        input.is_empty().then_some(Self {
            height,
            headers,
            head,
        })
    }

    /// The snapshot to take, if the node may trust it: its headers linked, from genesis `genesis` if they reach it; its
    /// top block sealed, as `sealed` tells by the block's session and hash; its head the one the snapshot block's header
    /// commits to, under `params`.
    ///
    /// # Errors
    ///
    /// Why it is not.
    pub fn check(
        self,
        params: ChainParams,
        genesis: [u8; 32],
        sealed: impl Fn(u64, &[u8; 32]) -> bool,
    ) -> Result<Taking, Refused> {
        let headers = self.headers;
        let first = headers.first().ok_or(Refused::Missing)?;
        let from_genesis = match first.height {
            0 => first.id().into_bytes() == genesis,
            1 => first.parent.into_bytes() == genesis,
            _ => true,
        };
        if !from_genesis {
            return Err(Refused::Unlinked);
        }
        if !headers
            .windows(2)
            .all(|pair| pair[1].height == pair[0].height + 1 && pair[1].parent == pair[0].id())
        {
            return Err(Refused::Unlinked);
        }
        let at = self
            .height
            .checked_sub(first.height)
            .and_then(|at| usize::try_from(at).ok())
            .filter(|&at| at >= 1 && at < headers.len())
            .ok_or(Refused::Missing)?;
        let first_height = first.height;
        let root = root(&headers[at], genesis, |height| {
            let index = usize::try_from(height.checked_sub(first_height)?).ok()?;
            headers.get(index).cloned()
        })
        .ok_or(Refused::NoClosingTime)?;
        let top = headers.last().expect("not empty");
        if !sealed(top.slot.session, &top.id().into_bytes()) {
            return Err(Refused::Unsealed);
        }
        let restoring =
            Restoring::new(params, headers[at].clone(), &self.head).map_err(|_| Refused::State)?;
        let mut lower = headers;
        lower.truncate(at + 1);
        Ok(Taking {
            root,
            lower,
            restoring,
        })
    }
}

/// A snapshot a node keeps to serve: the state after its block, and the headers an offer of it starts with, up to
/// its block.
#[derive(Debug, Clone)]
struct Kept {
    state: Arc<StateParts>,
    lower: Vec<BlockHeader>,
}

impl Kept {
    /// Its offer, up to the lowest block at or above it that is sealed, as `sealed` tells by session and hash, the
    /// headers above it read by `above` by height. `None` if none is, or the offer would pass [`MAX_MESSAGE`].
    fn offer(
        &self,
        above: impl Fn(u64) -> Option<BlockHeader>,
        sealed: impl Fn(u64, &[u8; 32]) -> bool,
    ) -> Option<Offer> {
        let snapshot = self.lower.last().expect("not empty");
        let mut headers = self.lower.clone();
        let mut top = snapshot.clone();
        while !sealed(top.slot.session, &top.id().into_bytes()) {
            if headers.len() >= MAX_PROOF {
                return None;
            }
            top = above(top.height + 1)?;
            headers.push(top.clone());
        }
        let offer = Offer {
            height: snapshot.height,
            headers,
            head: self.state.head().into(),
        };
        (offer.encode().len() <= MAX_MESSAGE).then_some(offer)
    }
}

/// The snapshots a node serves, of its finalized blocks of a height that is a multiple of `every`: the newest it can
/// offer, and those above it that no seal covers yet.
#[derive(Debug)]
pub struct Served {
    every: u64,
    kept: VecDeque<Kept>,
    /// Headers below its `flamestore`'s first block, from the snapshot it started from.
    known: BTreeMap<u64, BlockHeader>,
}

impl Served {
    /// Serving the snapshots of every `every`th block.
    ///
    /// # Panics
    ///
    /// If `every` is zero.
    #[must_use]
    pub fn new(every: u64) -> Self {
        assert!(every > 0, "snapshots some blocks apart");
        Self {
            every,
            kept: VecDeque::new(),
            known: BTreeMap::new(),
        }
    }

    /// Whether it keeps the snapshot of the finalized block of height `height`.
    #[must_use]
    pub const fn due(&self, height: u64) -> bool {
        height > 0 && height.is_multiple_of(self.every)
    }

    /// Takes the headers of the snapshot it started from, for those its `flamestore` lacks.
    pub fn seed(&mut self, lower: Vec<BlockHeader>) {
        self.known
            .extend(lower.into_iter().map(|header| (header.height, header)));
    }

    /// Keeps the snapshot of the block of `header`, `state` the state after it, the headers below it read by `at` by
    /// height, or from the snapshot it started from. Whether it could: not if the headers it needs are missing, or too
    /// many.
    ///
    /// It then keeps the newest snapshot it could offer, a block at or above it sealed as `sealed` tells by session
    /// and hash, and those above it, which no seal covers yet: at most [`PENDING`] of them, the oldest and the newest.
    pub fn keep(
        &mut self,
        header: BlockHeader,
        state: Arc<StateParts>,
        at: impl Fn(u64) -> Option<BlockHeader>,
        sealed: impl Fn(u64, &[u8; 32]) -> bool,
    ) -> bool {
        let top = header.height;
        let mut lower = vec![header];
        let mut timed = false;
        loop {
            let last = lower.last().expect("not empty");
            timed |= last.slot.last && last.time.is_some();
            if (timed && last.height < top) || last.height == 0 {
                break;
            }
            if lower.len() >= MAX_PROOF {
                return false;
            }
            let height = last.height - 1;
            let Some(next) = at(height).or_else(|| self.known.get(&height).cloned()) else {
                return false;
            };
            lower.push(next);
        }
        lower.reverse();
        self.kept.push_back(Kept { state, lower });
        let covered = self
            .kept
            .iter()
            .rposition(|kept| kept.offer(&at, &sealed).is_some());
        if let Some(covered) = covered {
            self.kept.drain(..covered);
        }
        let pending = self.kept.len() - usize::from(covered.is_some());
        if pending > PENDING {
            let oldest = self.kept.len() - pending;
            self.kept.drain(oldest + 1..oldest + 1 + pending - PENDING);
        }
        let floor = self
            .kept
            .iter()
            .map(|kept| kept.lower[0].height)
            .min()
            .unwrap_or(0);
        self.known.retain(|&height, _| height >= floor);
        for kept in &self.kept {
            self.known.extend(
                kept.lower
                    .iter()
                    .map(|header| (header.height, header.clone())),
            );
        }
        true
    }

    /// Its offer: of the newest snapshot it keeps with a block at or above it sealed, as `sealed` tells by session and
    /// hash, the headers above it read by `above` by height. `None` if it has none so, or the offer would pass
    /// [`MAX_MESSAGE`].
    #[must_use]
    pub fn offer(
        &self,
        above: impl Fn(u64) -> Option<BlockHeader>,
        sealed: impl Fn(u64, &[u8; 32]) -> bool,
    ) -> Option<Offer> {
        self.kept
            .iter()
            .rev()
            .find_map(|kept| kept.offer(&above, &sealed))
    }

    /// Its answer to `ask`: the parts asked for of the snapshot it keeps at that height, in order, as many as fit in
    /// `limit` bytes encoded. None if it no longer keeps it.
    #[must_use]
    pub fn answer(&self, ask: &Ask, limit: usize) -> Parts {
        let mut parts = Parts {
            height: ask.height,
            cells: Vec::new(),
            actors: Vec::new(),
        };
        let Some(kept) = self.kept.iter().find(|kept| {
            kept.lower
                .last()
                .is_some_and(|header| header.height == ask.height)
        }) else {
            return parts;
        };
        let mut size = parts.encode().len();
        for id in &ask.wanted.cells {
            let Some(cell) = kept.state.cell(id) else {
                continue;
            };
            size += 4 + cell.len();
            if size > limit {
                return parts;
            }
            parts.cells.push(cell);
        }
        for id in &ask.wanted.actors {
            let Some(envelope) = kept.state.actor(id) else {
                continue;
            };
            size += 36 + envelope.len();
            if size > limit {
                return parts;
            }
            parts.actors.push((*id, envelope.to_vec()));
        }
        parts
    }
}

#[cfg(test)]
mod tests {
    use flamechain::{Blockchain, Slot};

    use super::*;

    /// A slot in session `session`, round `round`, the session's last if `last`.
    const fn slot(session: u64, round: u64, last: bool) -> Slot {
        Slot {
            session,
            round,
            minter: 0,
            last,
        }
    }

    /// A state after a block: in parts, and as [`Blockchain::snapshot`] encodes it.
    #[derive(Clone)]
    struct State {
        parts: Arc<StateParts>,
        bytes: Vec<u8>,
    }

    impl State {
        fn of(chain: &Blockchain) -> Self {
            Self {
                parts: Arc::new(chain.state_parts().expect("splits")),
                bytes: chain.snapshot().expect("encodes"),
            }
        }

        fn head(&self) -> Arc<[u8]> {
            self.parts.head().into()
        }
    }

    /// A chain from genesis, its blocks built and connected in `slots`, each at a time but those `untimed`; the
    /// headers from genesis up, and the state after each.
    fn chain(slots: &[(Slot, bool)]) -> (Vec<BlockHeader>, Vec<State>) {
        let mut state = Blockchain::new(ChainParams::default()).expect("a chain");
        let mut headers = vec![state.header().clone()];
        let mut states = vec![State::of(&state)];
        for (time, &(slot, timed)) in (1000..).zip(slots) {
            let block = state
                .build_block_at([0x11; 32], slot, timed.then_some(time), Vec::new())
                .expect("an empty block builds");
            state.connect(&block).expect("connects");
            headers.push(block.header.clone());
            states.push(State::of(&state));
        }
        (headers, states)
    }

    /// Session 1 closing at height 2, timed; session 2 from height 3 on, unclosed.
    fn sessions() -> (Vec<BlockHeader>, Vec<State>) {
        chain(&[
            (slot(1, 1, false), true),
            (slot(1, 2, true), true),
            (slot(2, 1, false), true),
            (slot(2, 2, false), true),
            (slot(2, 3, false), true),
            (slot(2, 4, false), true),
        ])
    }

    fn genesis(headers: &[BlockHeader]) -> [u8; 32] {
        headers[0].id().into_bytes()
    }

    /// Sealed: the block of `header` alone.
    fn sealing(header: &BlockHeader) -> impl Fn(u64, &[u8; 32]) -> bool {
        let at = (header.slot.session, header.id().into_bytes());
        move |session, hash| (session, *hash) == at
    }

    #[test]
    fn messages_come_back_as_they_went() {
        let (headers, states) = sessions();
        let offer = Message::Offer(Offer {
            height: 4,
            headers: headers[2..=5].to_vec(),
            head: states[4].head(),
        });
        let ask = Message::Ask(Ask {
            height: 4,
            wanted: Wanted {
                cells: vec![[1; 32], [2; 32]],
                actors: vec![[3; 32]],
            },
        });
        let parts = Message::Parts(Parts {
            height: 4,
            cells: vec![vec![1, 2, 3], Vec::new()],
            actors: vec![([3; 32], vec![4, 5])],
        });
        let coins = Message::Coins(Coins {
            height: 9,
            coins: vec![flamestore::CoinBytes {
                contract: vec![1, 2],
                proof: vec![3],
                origin: Some(0),
            }],
            txs: vec![flamestore::TxBytes {
                block: 0,
                origin: vec![4],
                sender: Some(vec![6]),
            }],
            blocks: vec![flamestore::BlockBytes {
                header: vec![5],
                proof: Vec::new(),
            }],
            done: true,
        });
        for message in [
            Message::Request,
            offer,
            ask,
            parts,
            Message::AskCoins(None),
            Message::AskCoins(Some([7; 32])),
            coins,
        ] {
            assert_eq!(Message::decode(&message.encode(), 1), Some(message));
        }
        let mut longer = Message::Request.encode();
        longer.push(0);
        assert_eq!(Message::decode(&longer, 1), None);
    }

    #[test]
    fn a_sealed_offer_gives_the_root_its_closing_time_and_state() {
        let (headers, states) = sessions();
        let offer = Offer {
            height: 4,
            headers: headers[2..=5].to_vec(),
            head: states[4].head(),
        };
        let taking = offer
            .check(
                ChainParams::default(),
                genesis(&headers),
                sealing(&headers[5]),
            )
            .expect("taken");
        assert_eq!(taking.header(), &headers[4]);
        let fetched = taken(taking, |ask| Some(answer(&states[4], ask)));
        assert_eq!(
            fetched.root,
            Root {
                header: bft_header(&headers[4], &headers[3]),
                closing_time: headers[2].time,
            }
        );
        assert_eq!(fetched.header, headers[4]);
        assert_eq!(fetched.state, states[4].bytes);
        assert_eq!(fetched.lower, headers[2..=4]);
        assert_eq!(fetched.root.header.id.hash, headers[4].id().into_bytes());
        assert_eq!(
            fetched.root.header.parent.hash,
            headers[3].id().into_bytes()
        );
    }

    #[test]
    fn the_snapshot_block_itself_may_be_the_sealed_one() {
        let (headers, states) = sessions();
        let offer = Offer {
            height: 4,
            headers: headers[2..=4].to_vec(),
            head: states[4].head(),
        };
        assert!(
            offer
                .check(
                    ChainParams::default(),
                    genesis(&headers),
                    sealing(&headers[4])
                )
                .is_ok()
        );
    }

    #[test]
    fn an_offer_whose_top_is_not_sealed_is_refused() {
        let (headers, states) = sessions();
        let offer = Offer {
            height: 4,
            headers: headers[2..=5].to_vec(),
            head: states[4].head(),
        };
        assert_eq!(
            offer
                .check(
                    ChainParams::default(),
                    genesis(&headers),
                    sealing(&headers[6])
                )
                .err(),
            Some(Refused::Unsealed)
        );
    }

    #[test]
    fn an_offer_whose_headers_do_not_link_is_refused() {
        let (headers, states) = sessions();
        let rounds: Vec<(Slot, bool)> =
            (1..=6).map(|round| (slot(1, round, false), true)).collect();
        let (other, _) = chain(&rounds);
        let mut broken = headers[2..=6].to_vec();
        broken[3] = other[5].clone();
        let offer = Offer {
            height: 4,
            headers: broken,
            head: states[4].head(),
        };
        assert_eq!(
            offer
                .check(
                    ChainParams::default(),
                    genesis(&headers),
                    sealing(&headers[6])
                )
                .err(),
            Some(Refused::Unlinked)
        );
    }

    #[test]
    fn an_offer_from_another_genesis_is_refused() {
        let (headers, states) = sessions();
        let offer = Offer {
            height: 1,
            headers: headers[0..=1].to_vec(),
            head: states[1].head(),
        };
        assert_eq!(
            offer
                .check(ChainParams::default(), [9; 32], sealing(&headers[1]))
                .err(),
            Some(Refused::Unlinked)
        );
        let from_one = Offer {
            height: 2,
            headers: headers[1..=2].to_vec(),
            head: states[2].head(),
        };
        assert_eq!(
            from_one
                .check(ChainParams::default(), [9; 32], sealing(&headers[2]))
                .err(),
            Some(Refused::Unlinked),
            "block 1's parent is genesis even with no genesis header"
        );
    }

    #[test]
    fn an_offer_needs_the_snapshots_parent_and_a_timed_closing_block_below() {
        let (headers, states) = sessions();
        let check = |from: usize, height: u64| {
            Offer {
                height,
                headers: headers[from..=5].to_vec(),
                head: states[usize::try_from(height).unwrap().min(5)].head(),
            }
            .check(
                ChainParams::default(),
                genesis(&headers),
                sealing(&headers[5]),
            )
            .err()
        };
        assert_eq!(check(3, 4), Some(Refused::NoClosingTime));
        assert_eq!(check(4, 4), Some(Refused::Missing), "no parent");
        assert_eq!(check(1, 2), None, "the closing block is the snapshot's");
        assert_eq!(check(2, 9), Some(Refused::Missing));
    }

    #[test]
    fn an_offer_reaching_genesis_has_no_closing_time_if_none_bears_one() {
        let (headers, states) = chain(&[(slot(1, 0, true), false), (slot(2, 1, false), true)]);
        let fetched = Offer {
            height: 2,
            headers: headers.clone(),
            head: states[2].head(),
        }
        .check(
            ChainParams::default(),
            genesis(&headers),
            sealing(&headers[2]),
        )
        .expect("taken");
        assert_eq!(fetched.root.closing_time, None);
        assert_eq!(
            fetched.root.header.parent.minter, 0,
            "block 1 is minter 0's"
        );
        let fetched = Offer {
            height: 1,
            headers: headers[..=1].to_vec(),
            head: states[1].head(),
        }
        .check(
            ChainParams::default(),
            genesis(&headers),
            sealing(&headers[1]),
        )
        .expect("taken");
        assert_eq!(
            fetched.root.header.parent,
            Id {
                hash: genesis(&headers),
                ..GENESIS
            }
        );
    }

    #[test]
    fn a_state_its_header_does_not_commit_to_is_refused() {
        let (headers, states) = sessions();
        let offer = Offer {
            height: 4,
            headers: headers[2..=5].to_vec(),
            head: states[3].head(),
        };
        assert_eq!(
            offer
                .check(
                    ChainParams::default(),
                    genesis(&headers),
                    sealing(&headers[5])
                )
                .err(),
            Some(Refused::State)
        );
    }

    /// The parts `state` holds of those `ask` wants, as a server keeping it answers.
    fn answer(state: &State, ask: &Ask) -> Parts {
        Parts {
            height: ask.height,
            cells: ask
                .wanted
                .cells
                .iter()
                .filter_map(|id| state.parts.cell(id))
                .collect(),
            actors: ask
                .wanted
                .actors
                .iter()
                .filter_map(|id| Some((*id, state.parts.actor(id)?.to_vec())))
                .collect(),
        }
    }

    /// Takes `taking` whole, each ask answered by `answer`.
    fn taken(mut taking: Taking, answer: impl Fn(&Ask) -> Option<Parts>) -> Fetched {
        while !taking.is_whole() {
            let parts = answer(&taking.ask()).expect("answered");
            taking.take(&parts).expect("parts taken");
        }
        taking.finish().expect("whole")
    }

    #[test]
    fn a_snapshot_is_taken_in_parts_from_its_server() {
        let (headers, states) = sessions();
        let below = |height: u64| headers.get(usize::try_from(height).ok()?).cloned();
        let mut served = Served::new(2);
        assert!(served.keep(
            headers[4].clone(),
            Arc::clone(&states[4].parts),
            below,
            |_, _| false
        ));
        let taking = served
            .offer(below, sealing(&headers[5]))
            .expect("an offer")
            .check(
                ChainParams::default(),
                genesis(&headers),
                sealing(&headers[5]),
            )
            .expect("taken");
        let fetched = taken(taking, |ask| Some(served.answer(ask, MAX_MESSAGE)));
        assert_eq!(fetched.header, headers[4]);
        assert_eq!(fetched.state, states[4].bytes);
    }

    #[test]
    fn an_answer_fits_its_limit_and_is_empty_for_a_snapshot_not_kept() {
        let (headers, states) = sessions();
        let below = |height: u64| headers.get(usize::try_from(height).ok()?).cloned();
        let mut served = Served::new(2);
        assert!(served.keep(
            headers[4].clone(),
            Arc::clone(&states[4].parts),
            below,
            |_, _| false
        ));
        let mut taking = served
            .offer(below, sealing(&headers[5]))
            .expect("an offer")
            .check(
                ChainParams::default(),
                genesis(&headers),
                sealing(&headers[5]),
            )
            .expect("taken");
        let ask = taking.ask();
        let whole = served.answer(&ask, MAX_MESSAGE);
        assert_eq!(whole.cells.len(), 1, "the actor-root cell");
        let short = whole.encode().len() - 1;
        assert_eq!(served.answer(&ask, short).cells.len(), 0);
        let other = Ask {
            height: 3,
            ..ask.clone()
        };
        assert_eq!(served.answer(&other, MAX_MESSAGE).cells.len(), 0);

        let stale = Parts {
            height: 3,
            cells: Vec::new(),
            actors: Vec::new(),
        };
        assert_eq!(
            taking.take(&stale),
            Ok(()),
            "an answer for another snapshot"
        );
        let empty = Parts { height: 4, ..stale };
        assert_eq!(taking.take(&empty), Err(Refused::Gone));
    }

    #[test]
    fn a_part_its_snapshot_does_not_commit_to_is_refused() {
        let (headers, states) = sessions();
        let mut taking = Offer {
            height: 4,
            headers: headers[2..=5].to_vec(),
            head: states[4].head(),
        }
        .check(
            ChainParams::default(),
            genesis(&headers),
            sealing(&headers[5]),
        )
        .expect("taken");
        let forged = Parts {
            height: 4,
            cells: vec![vec![0xff; 10]],
            actors: Vec::new(),
        };
        assert_eq!(taking.take(&forged), Err(Refused::State));
        let actor = Parts {
            height: 4,
            cells: Vec::new(),
            actors: vec![([1; 32], vec![1])],
        };
        assert_eq!(
            taking.take(&actor),
            Err(Refused::State),
            "an actor no entry names"
        );
    }

    #[test]
    fn a_trivial_blocks_minter_is_none() {
        let (headers, _) = chain(&[(
            Slot {
                session: 1,
                round: 0,
                minter: u32::MAX,
                last: true,
            },
            false,
        )]);
        assert_eq!(id_of(&headers[1]).minter, usize::MAX);
    }

    #[test]
    fn a_server_offers_its_newest_snapshot_sealed_above() {
        let (headers, states) = sessions();
        let below = |height: u64| headers.get(usize::try_from(height).ok()?).cloned();
        let mut served = Served::new(2);
        assert!(!served.due(0) && !served.due(3) && served.due(2) && served.due(4));
        assert!(served.keep(
            headers[2].clone(),
            Arc::clone(&states[2].parts),
            below,
            |_, _| false
        ));
        assert!(served.keep(
            headers[4].clone(),
            Arc::clone(&states[4].parts),
            below,
            |_, _| false
        ));

        let offer = served.offer(below, sealing(&headers[6])).expect("an offer");
        assert_eq!(offer.height, 4);
        assert_eq!(offer.headers, headers[2..=6]);
        assert!(
            offer
                .check(
                    ChainParams::default(),
                    genesis(&headers),
                    sealing(&headers[6])
                )
                .is_ok()
        );

        // Nothing above the newest is sealed: the older, sealed at its own block.
        let offer = served
            .offer(|_| None, sealing(&headers[2]))
            .expect("an offer");
        assert_eq!(offer.height, 2);
        assert_eq!(offer.headers, headers[1..=2], "its parent below it");
        assert_eq!(served.offer(below, |_, _| false), None);
    }

    /// The heights of the snapshots `served` keeps, oldest first.
    fn kept(served: &Served) -> Vec<u64> {
        served
            .kept
            .iter()
            .map(|kept| kept.lower.last().expect("not empty").height)
            .collect()
    }

    #[test]
    fn a_server_keeps_its_newest_sealed_snapshot_and_those_above() {
        let (headers, states) = sessions();
        let at = |height: u64| headers.get(usize::try_from(height).ok()?).cloned();
        let mut served = Served::new(1);
        for height in 2..=4 {
            assert!(served.keep(
                headers[height].clone(),
                Arc::clone(&states[height].parts),
                at,
                sealing(&headers[3])
            ));
        }
        assert_eq!(kept(&served), [3, 4], "2 is gone, 3 sealed below 4");
        assert_eq!(
            served
                .offer(at, sealing(&headers[5]))
                .map(|offer| offer.height),
            Some(4),
            "the newest sealed above first"
        );
    }

    #[test]
    fn a_server_keeps_a_snapshot_until_a_newer_one_is_sealed() {
        // A seal lands a Bitcoin block after the block it seals: by then the node has kept newer snapshots.
        let (headers, states) = sessions();
        let at = |height: u64| headers.get(usize::try_from(height).ok()?).cloned();
        let mut served = Served::new(1);
        for height in 2..=6 {
            assert!(served.keep(
                headers[height].clone(),
                Arc::clone(&states[height].parts),
                at,
                |_, _| false
            ));
        }
        assert_eq!(
            served
                .offer(at, sealing(&headers[2]))
                .map(|offer| offer.height),
            Some(2),
            "2 is still kept once sealed"
        );
    }

    #[test]
    fn a_server_keeps_the_oldest_unsealed_snapshot_and_the_newest() {
        let slots: Vec<(Slot, bool)> = (1..=PENDING as u64 + 4)
            .map(|round| (slot(1, round, false), true))
            .collect();
        let (headers, states) = chain(&slots);
        let at = |height: u64| headers.get(usize::try_from(height).ok()?).cloned();
        let mut served = Served::new(1);
        let top = headers.len() - 1;
        for height in 1..=top {
            assert!(served.keep(
                headers[height].clone(),
                Arc::clone(&states[height].parts),
                at,
                |_, _| false
            ));
        }
        let oldest = top as u64 - PENDING as u64 + 2;
        let mut expected = vec![1];
        expected.extend(oldest..=top as u64);
        assert_eq!(kept(&served), expected);
    }

    #[test]
    fn a_server_started_from_a_snapshot_takes_the_headers_below_from_it() {
        let (headers, states) = sessions();
        // Its `flamestore` holds blocks from 5 on; it started from 4, its offer from 2.
        let below = |height: u64| {
            (height >= 5)
                .then(|| headers.get(usize::try_from(height).ok()?).cloned())
                .flatten()
        };
        let mut served = Served::new(6);
        assert!(
            !served.keep(
                headers[6].clone(),
                Arc::clone(&states[6].parts),
                below,
                |_, _| false
            ),
            "no timed closing block it knows of"
        );
        served.seed(headers[2..=4].to_vec());
        assert!(served.keep(
            headers[6].clone(),
            Arc::clone(&states[6].parts),
            below,
            |_, _| false
        ));
        let offer = served.offer(below, sealing(&headers[6])).expect("an offer");
        assert_eq!(offer.headers, headers[2..=6]);
    }

    /// `headers` by height, as a node's archive gives them.
    fn by_height(headers: &[BlockHeader]) -> impl Fn(u64) -> Option<BlockHeader> {
        move |height| {
            headers
                .iter()
                .find(|header| header.height == height)
                .cloned()
        }
    }

    #[test]
    fn a_tip_roots_on_its_parent_and_the_last_timed_closing_block_below() {
        let (headers, _) = sessions();
        assert_eq!(
            root(&headers[5], genesis(&headers), by_height(&headers)),
            Some(Root {
                header: bft_header(&headers[5], &headers[4]),
                closing_time: headers[2].time,
            })
        );
    }

    #[test]
    fn a_timed_closing_tip_roots_on_its_own_time() {
        let (headers, _) = sessions();
        assert_eq!(
            root(&headers[2], genesis(&headers), by_height(&headers)),
            Some(Root {
                header: bft_header(&headers[2], &headers[1]),
                closing_time: headers[2].time,
            })
        );
    }

    #[test]
    fn a_tip_with_no_timed_closing_block_down_to_genesis_roots_with_no_time() {
        let (headers, _) = chain(&[
            (slot(1, 1, false), true),
            (slot(1, 2, true), false),
            (slot(2, 1, false), true),
        ]);
        // The genesis header is in no archive: its hash does.
        assert_eq!(
            root(&headers[3], genesis(&headers), by_height(&headers[1..])),
            Some(Root {
                header: bft_header(&headers[3], &headers[2]),
                closing_time: None,
            })
        );
        assert_eq!(
            root(&headers[1], genesis(&headers), by_height(&[])),
            Some(Root {
                header: bft_header(&headers[1], &headers[0]),
                closing_time: None,
            })
        );
    }

    #[test]
    fn a_tip_roots_only_with_the_headers_it_needs() {
        let (headers, _) = sessions();
        assert_eq!(
            root(&headers[5], genesis(&headers), by_height(&headers[3..=4])),
            None
        );
        assert_eq!(
            root(&headers[5], genesis(&headers), by_height(&headers[..=3])),
            None
        );
    }

    #[test]
    fn the_headers_below_a_snapshot_are_kept_across_restarts() {
        let (headers, _) = sessions();
        let dir = tempfile::TempDir::new().expect("a directory");
        assert_eq!(load_lower(dir.path(), 1).expect("reads"), Vec::new());
        save_lower(dir.path(), &headers[2..=4]).expect("writes");
        assert_eq!(load_lower(dir.path(), 1).expect("reads"), headers[2..=4]);
    }
}
