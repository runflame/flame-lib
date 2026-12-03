//! The messages of block and transaction exchange (network/spec.md NW-3, RL-2, RL-3, SY-3).
//!
//! One type byte, then the body. A message that does not decode, or comes on another channel than its type's, is
//! `None`: the caller drops it (NW-3).

/// The channel of news: announcements (NW-3).
pub const NEWS: u8 = 1;
/// The channel of requests and answers for blocks and transactions (NW-3).
pub const FETCH: u8 = 3;

const BLOCKS_REQUEST: u8 = 9;
const BLOCKS_ANSWER: u8 = 10;
const BLOCK_ANNOUNCEMENT: u8 = 13;
const TX_ANNOUNCEMENT: u8 = 14;
const TXS_REQUEST: u8 = 15;
const TXS_ANSWER: u8 = 16;

/// A block hash or a TxID.
pub type Hash = [u8; 32];

/// One message of the exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Type 13: blocks of the sender's canonical chain, with their sizes (RL-2).
    BlockAnnouncement(Vec<(Hash, u32)>),
    /// Type 9: blocks wanted, by hash (SY-3).
    BlocksRequest(Vec<Hash>),
    /// Type 10: the requested blocks the sender has (SY-3). The spec leaves the framing open; here each block is
    /// `length (4, LE) ‖ Block` after `count (2, LE)`, as type 16 frames its transactions.
    BlocksAnswer(Vec<Vec<u8>>),
    /// Type 14: transactions the sender admitted, with their sizes (RL-3).
    TxAnnouncement(Vec<(Hash, u32)>),
    /// Type 15: transactions wanted, by TxID (RL-3).
    TxsRequest(Vec<Hash>),
    /// Type 16: each transaction with the `contracts` root its proofs are against (RL-3).
    TxsAnswer(Vec<(Hash, Vec<u8>)>),
}

impl Message {
    /// The channel it goes on.
    #[must_use]
    pub const fn channel(&self) -> u8 {
        match self {
            Self::BlockAnnouncement(_) | Self::TxAnnouncement(_) => NEWS,
            Self::BlocksRequest(_)
            | Self::BlocksAnswer(_)
            | Self::TxsRequest(_)
            | Self::TxsAnswer(_) => FETCH,
        }
    }

    /// Its bytes. Lists longer than a count can say are cut to `u16::MAX` items.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::BlockAnnouncement(items) | Self::TxAnnouncement(items) => {
                out.push(if matches!(self, Self::BlockAnnouncement(_)) {
                    BLOCK_ANNOUNCEMENT
                } else {
                    TX_ANNOUNCEMENT
                });
                let items = &items[..items.len().min(usize::from(u16::MAX))];
                push_count(&mut out, items.len());
                for (hash, size) in items {
                    out.extend_from_slice(hash);
                    out.extend_from_slice(&size.to_le_bytes());
                }
            }
            Self::BlocksRequest(hashes) | Self::TxsRequest(hashes) => {
                out.push(if matches!(self, Self::BlocksRequest(_)) {
                    BLOCKS_REQUEST
                } else {
                    TXS_REQUEST
                });
                let hashes = &hashes[..hashes.len().min(usize::from(u16::MAX))];
                push_count(&mut out, hashes.len());
                for hash in hashes {
                    out.extend_from_slice(hash);
                }
            }
            Self::BlocksAnswer(blocks) => {
                out.push(BLOCKS_ANSWER);
                let blocks = &blocks[..blocks.len().min(usize::from(u16::MAX))];
                push_count(&mut out, blocks.len());
                for block in blocks {
                    push_bytes(&mut out, block);
                }
            }
            Self::TxsAnswer(txs) => {
                out.push(TXS_ANSWER);
                let txs = &txs[..txs.len().min(usize::from(u16::MAX))];
                push_count(&mut out, txs.len());
                for (root, tx) in txs {
                    out.extend_from_slice(root);
                    push_bytes(&mut out, tx);
                }
            }
        }
        out
    }

    /// The message in `bytes`, received on `channel`; `None` if it is not one of these, is malformed, or came on the
    /// wrong channel.
    #[must_use]
    pub fn decode(channel: u8, bytes: &[u8]) -> Option<Self> {
        let (&kind, body) = bytes.split_first()?;
        let mut reader = Reader(body);
        let count = reader.count()?;
        let message = match kind {
            BLOCK_ANNOUNCEMENT | TX_ANNOUNCEMENT => {
                let items = (0..count)
                    .map(|_| Some((reader.hash()?, reader.u32()?)))
                    .collect::<Option<_>>()?;
                if kind == BLOCK_ANNOUNCEMENT {
                    Self::BlockAnnouncement(items)
                } else {
                    Self::TxAnnouncement(items)
                }
            }
            BLOCKS_REQUEST | TXS_REQUEST => {
                let hashes = (0..count).map(|_| reader.hash()).collect::<Option<_>>()?;
                if kind == BLOCKS_REQUEST {
                    Self::BlocksRequest(hashes)
                } else {
                    Self::TxsRequest(hashes)
                }
            }
            BLOCKS_ANSWER => {
                Self::BlocksAnswer((0..count).map(|_| reader.bytes()).collect::<Option<_>>()?)
            }
            TXS_ANSWER => Self::TxsAnswer(
                (0..count)
                    .map(|_| Some((reader.hash()?, reader.bytes()?)))
                    .collect::<Option<_>>()?,
            ),
            _ => return None,
        };
        (reader.0.is_empty() && message.channel() == channel).then_some(message)
    }
}

fn push_count(out: &mut Vec<u8>, count: usize) {
    let count = u16::try_from(count).expect("lists are cut to u16::MAX");
    out.extend_from_slice(&count.to_le_bytes());
}

fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    let length = u32::try_from(bytes.len()).expect("a message is at most MAX_MESSAGE");
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(bytes);
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }

    fn count(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn hash(&mut self) -> Option<Hash> {
        self.take(32)?.try_into().ok()
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let length = usize::try_from(self.u32()?).ok()?;
        Some(self.take(length)?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every() -> Vec<Message> {
        vec![
            Message::BlockAnnouncement(vec![([1; 32], 10), ([2; 32], 20)]),
            Message::BlocksRequest(vec![[3; 32]]),
            Message::BlocksAnswer(vec![vec![4; 5], Vec::new()]),
            Message::TxAnnouncement(vec![([5; 32], 7)]),
            Message::TxsRequest(vec![[6; 32], [7; 32]]),
            Message::TxsAnswer(vec![([8; 32], vec![9; 3])]),
        ]
    }

    #[test]
    fn every_message_reads_back_on_its_channel_only() {
        for message in every() {
            let bytes = message.encode();
            assert_eq!(
                Message::decode(message.channel(), &bytes),
                Some(message.clone())
            );
            let other = if message.channel() == NEWS {
                FETCH
            } else {
                NEWS
            };
            assert_eq!(
                Message::decode(other, &bytes),
                None,
                "{message:?} on channel {other}"
            );
        }
    }

    #[test]
    fn short_long_and_unknown_messages_are_none() {
        for message in every() {
            let mut bytes = message.encode();
            bytes.push(0);
            assert_eq!(
                Message::decode(message.channel(), &bytes),
                None,
                "trailing byte"
            );
            bytes.truncate(bytes.len() - 2);
            assert_eq!(
                Message::decode(message.channel(), &bytes),
                None,
                "cut short"
            );
        }
        assert_eq!(Message::decode(NEWS, &[17]), None);
        assert_eq!(Message::decode(NEWS, &[]), None);
    }
}
