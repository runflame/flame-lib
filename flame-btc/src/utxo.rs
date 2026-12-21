//! Bitcoin's unspent outputs, and what each block spent, to undo it.

use std::collections::HashMap;
use std::fmt;

use bitcoin::{Block, OutPoint, TxOut, Txid};

/// An unspent output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coin {
    /// The output.
    pub output: TxOut,
    /// The height of the block that created it.
    pub height: u32,
    /// Whether a coinbase created it.
    pub coinbase: bool,
}

/// What connecting a block spent, in the order its inputs spent it: enough to disconnect it, and the spent scripts a
/// compact filter holds (BIP158).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undo {
    /// Each spent output and the coin it was.
    pub spent: Vec<(OutPoint, Coin)>,
}

/// Why a block could not be connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtxoError {
    /// An input spends an output that is not unspent.
    MissingInput(OutPoint),
}

impl fmt::Display for UtxoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingInput(outpoint) => {
                write!(f, "input spends {outpoint}, which is not unspent")
            }
        }
    }
}

impl std::error::Error for UtxoError {}

/// The unspent outputs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Utxos {
    coins: HashMap<OutPoint, Coin>,
}

impl Utxos {
    /// No outputs.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The coin at `outpoint`, if unspent.
    #[must_use]
    pub fn get(&self, outpoint: &OutPoint) -> Option<&Coin> {
        self.coins.get(outpoint)
    }

    /// How many outputs are unspent.
    #[must_use]
    pub fn len(&self) -> usize {
        self.coins.len()
    }

    /// Whether none are.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.coins.is_empty()
    }

    /// Spends the inputs of `block`, at `height`, and adds its outputs, transaction by transaction, so a transaction
    /// may spend one before it in the block. Outputs that can never be spent (`OP_RETURN`) are not kept.
    ///
    /// # Errors
    ///
    /// If an input spends an output that is not unspent; the table is then as it was.
    pub fn connect(&mut self, block: &Block, height: u32) -> Result<Undo, UtxoError> {
        let mut undo = Undo::default();
        for (index, tx) in block.txdata.iter().enumerate() {
            let coinbase = index == 0;
            if !coinbase {
                for input in &tx.input {
                    let Some(coin) = self.coins.remove(&input.previous_output) else {
                        self.unwind(block, index, &undo);
                        return Err(UtxoError::MissingInput(input.previous_output));
                    };
                    undo.spent.push((input.previous_output, coin));
                }
            }
            self.add_outputs(tx.compute_txid(), &tx.output, height, coinbase);
        }
        Ok(undo)
    }

    /// Takes back `block`, whose connecting left `undo`: its outputs go, and what it spent comes back.
    pub fn disconnect(&mut self, block: &Block, undo: &Undo) {
        self.unwind(block, block.txdata.len(), undo);
    }

    /// Takes back the first `count` transactions of `block`, and the inputs the next one spent before it failed, if
    /// any: `undo` holds them all. Transaction by transaction from the last, its outputs go and what it spent comes
    /// back, so an output made and spent within the block is gone at the end.
    fn unwind(&mut self, block: &Block, count: usize, undo: &Undo) {
        let complete: usize = block.txdata[..count]
            .iter()
            .skip(1)
            .map(|tx| tx.input.len())
            .sum();
        let (mut spent, partial) = undo.spent.split_at(complete);
        for (outpoint, coin) in partial.iter().rev() {
            self.coins.insert(*outpoint, coin.clone());
        }
        for (index, tx) in block.txdata[..count].iter().enumerate().rev() {
            let txid = tx.compute_txid();
            for vout in 0..tx.output.len() {
                self.coins.remove(&OutPoint {
                    txid,
                    vout: u32::try_from(vout).expect("outputs fit u32"),
                });
            }
            if index > 0 {
                let (rest, own) = spent.split_at(spent.len() - tx.input.len());
                for (outpoint, coin) in own.iter().rev() {
                    self.coins.insert(*outpoint, coin.clone());
                }
                spent = rest;
            }
        }
    }

    fn add_outputs(&mut self, txid: Txid, outputs: &[TxOut], height: u32, coinbase: bool) {
        for (vout, output) in outputs.iter().enumerate() {
            if output.script_pubkey.is_op_return() {
                continue;
            }
            let outpoint = OutPoint {
                txid,
                vout: u32::try_from(vout).expect("outputs fit u32"),
            };
            self.coins.insert(
                outpoint,
                Coin {
                    output: output.clone(),
                    height,
                    coinbase,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::absolute::LockTime;
    use bitcoin::block::{Header, Version};
    use bitcoin::hashes::Hash;
    use bitcoin::script::Builder;
    use bitcoin::transaction::Version as TxVersion;
    use bitcoin::{
        Amount, BlockHash, CompactTarget, ScriptBuf, Sequence, Transaction, TxIn, TxMerkleNode,
        Witness,
    };

    fn tx(inputs: &[OutPoint], outputs: usize, tag: i64) -> Transaction {
        Transaction {
            version: TxVersion::TWO,
            lock_time: LockTime::ZERO,
            input: if inputs.is_empty() {
                vec![TxIn {
                    previous_output: OutPoint::null(),
                    script_sig: Builder::new().push_int(tag).into_script(),
                    sequence: Sequence::MAX,
                    witness: Witness::new(),
                }]
            } else {
                inputs
                    .iter()
                    .map(|&previous_output| TxIn {
                        previous_output,
                        script_sig: ScriptBuf::new(),
                        sequence: Sequence::MAX,
                        witness: Witness::new(),
                    })
                    .collect()
            },
            output: (0..outputs)
                .map(|i| TxOut {
                    value: Amount::from_sat(1000 + i as u64),
                    script_pubkey: Builder::new().push_int(tag).into_script(),
                })
                .chain(std::iter::once(TxOut {
                    value: Amount::ZERO,
                    script_pubkey: ScriptBuf::new_op_return([1, 2, 3]),
                }))
                .collect(),
        }
    }

    fn block(txdata: Vec<Transaction>) -> Block {
        Block {
            header: Header {
                version: Version::TWO,
                prev_blockhash: BlockHash::all_zeros(),
                merkle_root: TxMerkleNode::all_zeros(),
                time: 0,
                bits: CompactTarget::from_consensus(0x207f_ffff),
                nonce: 0,
            },
            txdata,
        }
    }

    fn out(tx: &Transaction, vout: u32) -> OutPoint {
        OutPoint {
            txid: tx.compute_txid(),
            vout,
        }
    }

    #[test]
    fn a_block_spends_what_it_names_adds_its_outputs_and_disconnects_back() {
        let mut utxos = Utxos::new();
        let first = tx(&[], 2, 1);
        let one = block(vec![first.clone()]);
        utxos.connect(&one, 1).unwrap();
        assert_eq!(utxos.len(), 2, "the OP_RETURN is not kept");
        let before = utxos.clone();

        // The second block spends the first coinbase, then a transaction of its own.
        let spend = tx(&[out(&first, 0)], 2, 2);
        let chained = tx(&[out(&spend, 1)], 1, 3);
        let two = block(vec![tx(&[], 1, 4), spend.clone(), chained.clone()]);
        let undo = utxos.connect(&two, 2).unwrap();
        assert_eq!(undo.spent.len(), 2);
        assert_eq!(undo.spent[0].0, out(&first, 0));
        assert_eq!(undo.spent[0].1.height, 1);
        assert!(undo.spent[0].1.coinbase);
        assert!(utxos.get(&out(&first, 0)).is_none());
        assert!(utxos.get(&out(&spend, 1)).is_none());
        assert_eq!(utxos.get(&out(&chained, 0)).unwrap().height, 2);
        assert_eq!(utxos.len(), 1 + 1 + 1 + 1);

        utxos.disconnect(&two, &undo);
        assert_eq!(utxos, before);
    }

    #[test]
    fn a_block_that_spends_a_missing_output_leaves_the_table_as_it_was() {
        let mut utxos = Utxos::new();
        let first = tx(&[], 1, 1);
        utxos.connect(&block(vec![first.clone()]), 1).unwrap();
        let before = utxos.clone();
        let good = tx(&[out(&first, 0)], 1, 2);
        let missing = OutPoint {
            txid: first.compute_txid(),
            vout: 7,
        };
        let bad = tx(&[missing], 1, 3);
        let result = utxos.connect(&block(vec![tx(&[], 1, 4), good, bad]), 2);
        assert_eq!(result, Err(UtxoError::MissingInput(missing)));
        assert_eq!(utxos, before);
    }

    #[test]
    fn an_output_spent_twice_in_one_block_is_missing_the_second_time() {
        let mut utxos = Utxos::new();
        let first = tx(&[], 1, 1);
        utxos.connect(&block(vec![first.clone()]), 1).unwrap();
        let a = tx(&[out(&first, 0)], 1, 2);
        let b = tx(&[out(&first, 0)], 1, 3);
        assert_eq!(
            utxos.connect(&block(vec![tx(&[], 1, 4), a, b]), 2),
            Err(UtxoError::MissingInput(out(&first, 0)))
        );
    }
}
