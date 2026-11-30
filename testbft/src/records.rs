use crate::{Digest, PublicKey};
use bitcoin::opcodes::all::OP_RETURN;
use bitcoin::{Amount, Block, OutPoint, Script, ScriptBuf, Transaction};
use btc_integration::watcher::BlockId;
use bytes::Bytes;
use commonware_codec::DecodeExt;

const BURN_MAGIC: [u8; 4] = *b"FLMB";
const VOTE_MAGIC: [u8; 4] = *b"FLMV";
/// The magic, `start_height`, `duration` and, as the metadata, the key of the
/// validator.
const BURN_PAYLOAD_LEN: usize = 4 + 4 + 2 + 32;
/// The magic and the hash of the Flame block.
const VOTE_PAYLOAD_LEN: usize = 4 + 32;
/// In a Burn and in a Vote the output after the `OP_RETURN` one is the vote
/// source.
const VOTE_SOURCE_VOUT: u32 = 1;

fn payload(script: &Script, magic: [u8; 4], len: usize) -> Option<&[u8]> {
    let (head, payload) = script.as_bytes().split_at_checked(2)?;
    let fits = head == [OP_RETURN.to_u8(), len as u8] && payload.len() == len;
    (fits && payload[..4] == magic).then(|| &payload[4..])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Burn {
    /// The Burn is active from this height, or from the block that has it if
    /// that one is higher.
    pub start_height: u64,
    pub duration: u16,
    pub validator: PublicKey,
}

impl Burn {
    pub fn to_script(&self) -> ScriptBuf {
        let start_height = u32::try_from(self.start_height).expect("a height fits four bytes");
        let mut script = Vec::with_capacity(2 + BURN_PAYLOAD_LEN);
        script.extend_from_slice(&[OP_RETURN.to_u8(), BURN_PAYLOAD_LEN as u8]);
        script.extend_from_slice(&BURN_MAGIC);
        script.extend_from_slice(&start_height.to_le_bytes());
        script.extend_from_slice(&self.duration.to_le_bytes());
        script.extend_from_slice(self.validator.as_ref());
        ScriptBuf::from_bytes(script)
    }

    fn from_script(script: &Script) -> Option<Self> {
        let payload = payload(script, BURN_MAGIC, BURN_PAYLOAD_LEN)?;
        let start_height = u32::from_le_bytes(payload[..4].try_into().ok()?);
        let duration = u16::from_le_bytes(payload[4..6].try_into().ok()?);
        Some(Burn {
            start_height: u64::from(start_height),
            duration: (duration > 0).then_some(duration)?,
            validator: PublicKey::decode(Bytes::copy_from_slice(&payload[6..])).ok()?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vote {
    pub block: Digest,
}

impl Vote {
    pub fn to_script(&self) -> ScriptBuf {
        let mut script = Vec::with_capacity(2 + VOTE_PAYLOAD_LEN);
        script.extend_from_slice(&[OP_RETURN.to_u8(), VOTE_PAYLOAD_LEN as u8]);
        script.extend_from_slice(&VOTE_MAGIC);
        script.extend_from_slice(self.block.as_ref());
        ScriptBuf::from_bytes(script)
    }

    fn from_script(script: &Script) -> Option<Self> {
        let payload = payload(script, VOTE_MAGIC, VOTE_PAYLOAD_LEN)?;
        Some(Vote {
            block: Digest::decode(Bytes::copy_from_slice(payload)).ok()?,
        })
    }
}

#[derive(Clone, Debug)]
pub struct BurnRecord {
    pub source: OutPoint,
    pub amount: Amount,
    pub burn: Burn,
}

#[derive(Clone, Debug)]
pub struct VoteRecord {
    /// A vote counts for the vote sources among these.
    pub inputs: Vec<OutPoint>,
    pub source: OutPoint,
    pub vote: Vote,
}

#[derive(Clone, Debug)]
pub struct BtcBlockRecords {
    pub id: BlockId,
    pub burns: Vec<BurnRecord>,
    pub votes: Vec<VoteRecord>,
}

impl BtcBlockRecords {
    pub fn from_block(id: BlockId, block: &Block) -> Self {
        let mut records = BtcBlockRecords {
            id,
            burns: Vec::new(),
            votes: Vec::new(),
        };
        for transaction in &block.txdata {
            records.read(transaction);
        }
        records
    }

    fn read(&mut self, transaction: &Transaction) {
        let Some(first) = transaction.output.first() else {
            return;
        };
        let source = || OutPoint::new(transaction.compute_txid(), VOTE_SOURCE_VOUT);
        if let Some(burn) = Burn::from_script(&first.script_pubkey) {
            if first.value > Amount::ZERO {
                self.burns.push(BurnRecord {
                    source: source(),
                    amount: first.value,
                    burn,
                });
            }
        } else if let Some(vote) = Vote::from_script(&first.script_pubkey) {
            let inputs = transaction.input.iter();
            self.votes.push(VoteRecord {
                inputs: inputs.map(|input| input.previous_output).collect(),
                source: source(),
                vote,
            });
        }
    }
}
