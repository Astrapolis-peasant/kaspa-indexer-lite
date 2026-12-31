use sqlx::types::{Decimal, JsonValue};

// PostgreSQL composite types (field order must match CREATE TYPE).
// NUMERIC(20,0) preserves unsigned RPC values including u64::MAX (final sequence).

#[derive(sqlx::Type, Clone)]
#[sqlx(type_name = "transactions_inputs")]
pub struct TransactionInput {
    pub index:                    i16,
    pub previous_outpoint_hash:   Option<Vec<u8>>,
    pub previous_outpoint_index:  Option<i16>,
    pub sig_op_count:             Option<i16>,
    pub previous_outpoint_script: Option<Vec<u8>>,
    pub previous_outpoint_amount: Option<i64>,
    pub covenant_id:              Option<Vec<u8>>,
    pub compute_budget:           Option<i32>,
    pub sequence:                 Option<Decimal>,
    pub signature_script:         Option<Vec<u8>>,
}

#[derive(sqlx::Type, Clone)]
#[sqlx(type_name = "transactions_outputs")]
pub struct TransactionOutput {
    pub index:                     i16,
    pub amount:                    Option<i64>,
    pub script_public_key:         Option<Vec<u8>>,
    pub script_public_key_address: Option<String>,
    pub covenant_id:               Option<Vec<u8>>,
    pub authorizing_input:         Option<i32>,
}

// DB row structs

/// DAG block row — written exclusively by the DAG consumer.
pub struct DagBlockRow {
    pub hash:                    Vec<u8>,
    pub selected_parent:         Option<Vec<u8>>,
    pub parents:                 Option<Vec<Vec<u8>>>,
    pub tx_count:                Option<i16>,
    pub accepted_id_merkle_root: Option<Vec<u8>>,
    pub bits:                    Option<i64>,
    pub blue_score:              Option<i64>,
    pub blue_work:               Option<Vec<u8>>,
    pub daa_score:               Option<i64>,
    pub hash_merkle_root:        Option<Vec<u8>>,
    pub nonce:                   Option<Vec<u8>>,
    pub pruning_point:           Option<Vec<u8>>,
    pub timestamp:               Option<i64>,
    pub utxo_commitment:         Option<Vec<u8>>,
    pub version:                 Option<i16>,
}

/// Chain block row — written exclusively by the VCP consumer.
/// Carries full header fields (mirrors DagBlockRow minus the DAG-only
/// `tx_count` field, which is body size and best sourced from dag_blocks).
pub struct ChainBlockRow {
    pub hash:                    Vec<u8>,
    pub selected_parent:         Option<Vec<u8>>,
    pub parents:                 Option<Vec<Vec<u8>>>,
    pub tx_count:                i16,
    pub accepted_id_merkle_root: Option<Vec<u8>>,
    pub bits:                    Option<i64>,
    pub blue_score:              Option<i64>,
    pub blue_work:               Option<Vec<u8>>,
    pub daa_score:               Option<i64>,
    pub hash_merkle_root:        Option<Vec<u8>>,
    pub nonce:                   Option<Vec<u8>>,
    pub pruning_point:           Option<Vec<u8>>,
    pub timestamp:               Option<i64>,
    pub utxo_commitment:         Option<Vec<u8>>,
    pub version:                 Option<i16>,
}

pub struct TransactionRow {
    pub transaction_id: Vec<u8>,
    pub subnetwork_id:  Option<Vec<u8>>,
    pub hash:           Option<Vec<u8>>,
    pub mass:           Option<i32>,
    pub payload:        Option<Vec<u8>>,
    pub block_time:     Option<i64>,
    pub version:        Option<i16>,
    pub block_hash:     Option<Vec<u8>>,
    pub accepted_by:    Vec<u8>,
    pub is_spam:        bool,
    pub inputs:         Option<Vec<TransactionInput>>,
    pub outputs:        Option<Vec<TransactionOutput>>,
    pub storage_mass:   Option<Decimal>,
    pub lock_time:      Option<Decimal>,
    pub gas:            Option<Decimal>,
    pub extra:          Option<JsonValue>,
}

pub struct AddressTransactionRow {
    pub address:        String,
    pub transaction_id: Vec<u8>,
    pub block_time:     i64,
}

pub struct IndexBatch {
    pub token_states:            Vec<crate::kcc20::Proof>,
    pub token_movements:         Vec<crate::tokens::Movement>,
    pub chain_blocks:            Vec<ChainBlockRow>,
    pub transactions:            Vec<TransactionRow>,
    pub address_transactions:    Vec<AddressTransactionRow>,
}
