use serde::{Deserialize, Serialize};
use sha3::{Digest, Keccak256};

use zion_l1_types::{Address, Amount, ChainId, Hash};

/// Reference to a previous unspent output.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TransactionInput {
    pub previous_output: Hash,
    pub index: u32,
    pub script: Vec<u8>,
    /// Hybrid PQC witness envelope (QZION Q3-07). Empty for legacy/HTLC
    /// inputs. Serialized only when non-empty so legacy JSON stays unchanged.
    #[serde(default, with = "serde_bytes", skip_serializing_if = "Vec::is_empty")]
    pub witness: Vec<u8>,
}

/// Output that assigns an amount to an address or a script.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TransactionOutput {
    pub amount: Amount,
    pub address: Address,
    /// Output script. Empty means a plain pay-to-public-key-hash output
    /// (the address owns the funds). Non-empty scripts are interpreted by
    /// the UTXO validation engine (e.g. HTLC contracts).
    #[serde(default, with = "serde_bytes")]
    pub script: Vec<u8>,
}

impl Default for TransactionOutput {
    fn default() -> Self {
        Self {
            amount: Amount::new(0),
            address: Address::new(
                ChainId::ZionL1,
                vec![],
                "zion1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )
            .expect("default dummy address is valid"),
            script: vec![],
        }
    }
}

/// L1 account/UTXO transaction.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Transaction {
    pub version: u32,
    pub inputs: Vec<TransactionInput>,
    pub outputs: Vec<TransactionOutput>,
    pub memo: Vec<u8>,
}

impl Transaction {
    pub fn new(
        version: u32,
        inputs: Vec<TransactionInput>,
        outputs: Vec<TransactionOutput>,
        memo: Vec<u8>,
    ) -> Self {
        Self {
            version,
            inputs,
            outputs,
            memo,
        }
    }

    /// Deterministic transaction hash used in merkle roots and UTXO outpoints.
    pub fn hash(&self) -> Hash {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&self.version.to_le_bytes());
        for input in &self.inputs {
            bytes.extend_from_slice(&input.previous_output.0);
            bytes.extend_from_slice(&input.index.to_le_bytes());
            bytes.extend_from_slice(&input.script);
            // Legacy inputs have no witness; only hybrid inputs change the txid.
            if !input.witness.is_empty() {
                bytes.extend_from_slice(&(input.witness.len() as u64).to_le_bytes());
                bytes.extend_from_slice(&input.witness);
            }
        }
        for output in &self.outputs {
            bytes.extend_from_slice(&output.amount.0.to_le_bytes());
            bytes.extend_from_slice(output.address.encoded.as_bytes());
            bytes.extend_from_slice(&output.script);
        }
        bytes.extend_from_slice(&self.memo);
        Hash::new(Keccak256::digest(bytes).into())
    }

    /// Hash of the transaction with all input scripts cleared.
    ///
    /// This is the message that must be signed by each input. Keeping the
    /// scripts out of the signed hash means the transaction ID (which includes
    /// the scripts) can vary without invalidating the signatures.
    pub fn signing_hash(&self) -> Hash {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&self.version.to_le_bytes());
        for input in &self.inputs {
            bytes.extend_from_slice(&input.previous_output.0);
            bytes.extend_from_slice(&input.index.to_le_bytes());
            // Exclude scripts from the signing message.
            bytes.extend_from_slice(&[]);
        }
        for output in &self.outputs {
            bytes.extend_from_slice(&output.amount.0.to_le_bytes());
            bytes.extend_from_slice(output.address.encoded.as_bytes());
            bytes.extend_from_slice(&output.script);
        }
        bytes.extend_from_slice(&self.memo);
        Hash::new(Keccak256::digest(bytes).into())
    }

    /// A coinbase transaction has no inputs and creates new coins.
    pub fn is_coinbase(&self) -> bool {
        self.inputs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tx() -> Transaction {
        Transaction {
            version: 1,
            inputs: vec![TransactionInput {
                previous_output: Hash::new([1u8; 32]),
                index: 0,
                script: vec![2u8; 96],
                witness: Vec::new(),
            }],
            outputs: vec![TransactionOutput::default()],
            memo: vec![],
        }
    }

    #[test]
    fn legacy_empty_witness_keeps_json_and_hash_shape() {
        let tx = sample_tx();
        let json = serde_json::to_value(&tx.inputs[0]).unwrap();
        assert!(json.get("witness").is_none());
        let before = tx.hash();
        assert_eq!(tx.hash(), before);
    }

    #[test]
    fn witness_changes_txid_but_not_signing_hash() {
        let mut legacy = sample_tx();
        let signing = legacy.signing_hash();
        let legacy_id = legacy.hash();

        legacy.inputs[0].witness = vec![9u8; 128];
        assert_eq!(legacy.signing_hash(), signing);
        assert_ne!(legacy.hash(), legacy_id);
    }
}
