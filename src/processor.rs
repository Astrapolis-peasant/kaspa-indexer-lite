use std::collections::HashSet;

use kaspa_hashes::Hash;
use kaspa_rpc_core::{RpcBlock, RpcChainBlockAcceptedTransactions, RpcOptionalTransaction};

use crate::models::*;

fn map_inputs(rpc_tx: &RpcOptionalTransaction) -> Result<Option<Vec<TransactionInput>>, &'static str> {
    let mut inputs = Vec::with_capacity(rpc_tx.inputs.len());
    for (i, input) in rpc_tx.inputs.iter().enumerate() {
        let outpoint = input.previous_outpoint.as_ref().ok_or("missing previous outpoint")?;
        let prev_tx = outpoint.transaction_id.ok_or("missing previous transaction id")?;
        let prev_index = outpoint.index.ok_or("missing previous output index")?;
        // A full VCP response supplies each spent UTXO, even when its creator
        // predates the local history. Missing UTXOs cannot be treated as unbound.
        let utxo = input.verbose_data.as_ref()
            .and_then(|vd| vd.utxo_entry.as_ref())
            .ok_or("missing spent UTXO in full VCP response")?;
        inputs.push(TransactionInput {
            index:                    i16::try_from(i).map_err(|_| "input index exceeds smallint")?,
            previous_outpoint_hash:   Some(hash_to_bytes(prev_tx)),
            previous_outpoint_index:  Some(i16::try_from(prev_index).map_err(|_| "previous output index exceeds smallint")?),
            sig_op_count:             input.sig_op_count.map(i16::from),
            previous_outpoint_script: utxo.script_public_key.as_ref().map(|spk| spk.script().to_vec()),
            previous_outpoint_amount: utxo.amount.map(|v| v as i64),
            covenant_id:              utxo.covenant_id.map(hash_to_bytes),
        });
    }
    Ok((!inputs.is_empty()).then_some(inputs))
}

fn map_outputs(rpc_tx: &RpcOptionalTransaction) -> Result<Option<Vec<TransactionOutput>>, &'static str> {
    let mut outputs = Vec::with_capacity(rpc_tx.outputs.len());
    for (i, output) in rpc_tx.outputs.iter().enumerate() {
        // The RPC wraps an optional binding in an optional verbosity field.
        let binding = output.covenant.as_ref().and_then(|value| value.0);
        if let Some(binding) = binding {
            if rpc_tx.version.unwrap_or_default() == 0 {
                return Err("covenant output requires transaction version >= 1");
            }
            if usize::from(binding.0.authorizing_input) >= rpc_tx.inputs.len() {
                return Err("covenant authorizing input out of range");
            }
        }
        outputs.push(TransactionOutput {
            index:                     i16::try_from(i).map_err(|_| "output index exceeds smallint")?,
            amount:                    output.value.map(|v| v as i64),
            script_public_key:         output.script_public_key.as_ref().map(|spk| spk.script().to_vec()),
            script_public_key_address: output.verbose_data.as_ref()
                .and_then(|vd| vd.script_public_key_address.as_ref())
                .map(|a| a.payload_to_string()),
            covenant_id:               binding.map(|b| hash_to_bytes(b.0.covenant_id)),
            authorizing_input:         binding.map(|b| i32::from(b.0.authorizing_input)),
        });
    }
    Ok((!outputs.is_empty()).then_some(outputs))
}

pub fn hash_to_bytes(h: Hash) -> Vec<u8> {
    h.as_bytes().to_vec()
}

fn is_likely_spam(
    subnetwork_id: &Option<Vec<u8>>,
    mass: Option<i32>,
    inputs: &Option<Vec<TransactionInput>>,
    outputs: &Option<Vec<TransactionOutput>>,
) -> bool {
    let is_coinbase = subnetwork_id.as_deref() == Some(&[0x01]);
    if is_coinbase { return false; }
    let ins = match inputs { Some(v) if v.len() == 1 => v, _ => return false };
    let outs = match outputs { Some(v) if v.len() == 1 => v, _ => return false };
    if ins[0].covenant_id.is_some() || outs[0].covenant_id.is_some() { return false; }
    if mass != Some(1624) { return false; }
    let in_amount = ins[0].previous_outpoint_amount.unwrap_or(0);
    let out_amount = outs[0].amount.unwrap_or(0);
    out_amount < 100_000_000 && in_amount - out_amount == 2036
}

fn compress_subnetwork(bytes: &[u8; 20]) -> Option<Vec<u8>> {
    let len = bytes.iter().rposition(|&b| b != 0).map(|i| i + 1).unwrap_or(0);
    if len == 0 { None } else { Some(bytes[..len].to_vec()) }
}

pub fn build_index_batches(
    chain: &[RpcChainBlockAcceptedTransactions],
    page_size: usize,
    mut prev_hash: Option<Hash>,
) -> Result<Vec<IndexBatch>, String> {
    let mut batches = vec![];
    let mut seen_transactions:  HashSet<Hash> = HashSet::new();
    let mut seen_addr_tx:       HashSet<(String, Hash)> = HashSet::new();

    for chunk in chain.chunks(page_size) {
        let mut chain_blocks:            Vec<ChainBlockRow>           = vec![];
        let mut transactions:            Vec<TransactionRow>          = vec![];
        let mut address_transactions:    Vec<AddressTransactionRow>   = vec![];

        for entry in chunk {
            let header     = &entry.chain_block_header;
            let block_hash = header.hash.expect("chain_block_header.hash");

            // selected_parent on the virtual chain = previous chain block
            // in VCP's added_chain_block_hashes order.
            let selected_parent = prev_hash.map(hash_to_bytes);
            prev_hash = Some(block_hash);

            // Level-0 DAG parents (first level of parents_by_level).
            let parents = header.parents_by_level.as_ref()
                .and_then(|pbl| pbl.get(0))
                .map(|level0| level0.iter().map(|h| hash_to_bytes(*h)).collect::<Vec<_>>());

            chain_blocks.push(ChainBlockRow {
                hash:                    hash_to_bytes(block_hash),
                selected_parent,
                parents,
                tx_count:                entry.accepted_transactions.len() as i16,
                accepted_id_merkle_root: header.accepted_id_merkle_root.map(hash_to_bytes),
                bits:                    header.bits.map(|v| v as i64),
                blue_score:              header.blue_score.map(|v| v as i64),
                blue_work:               header.blue_work.map(|bw| bw.to_be_bytes_var()),
                daa_score:               header.daa_score.map(|v| v as i64),
                hash_merkle_root:        header.hash_merkle_root.map(hash_to_bytes),
                nonce:                   header.nonce.map(|n| n.to_be_bytes().to_vec()),
                pruning_point:           header.pruning_point.map(hash_to_bytes),
                timestamp:               header.timestamp.map(|v| v as i64),
                utxo_commitment:         header.utxo_commitment.map(hash_to_bytes),
                version:                 header.version.map(|v| v as i16),
            });

            // ── Transactions ─────────────────────────────────────────────────
            for rpc_tx in &entry.accepted_transactions {
                let verbose_data   = rpc_tx.verbose_data.as_ref().expect("missing verbose_data");
                let transaction_id = verbose_data.transaction_id.expect("missing transaction_id");
                let block_time     = verbose_data.block_time.expect("missing block_time") as i64;
                let included_in    = verbose_data.block_hash.expect("missing block_hash");

                if seen_transactions.insert(transaction_id) {
                    let subnetwork_id = rpc_tx.subnetwork_id.as_ref().and_then(|s| compress_subnetwork(s.as_ref()));
                    let mass = verbose_data.compute_mass.and_then(|m| (m != 0).then_some(m as i32));
                    let inputs = map_inputs(rpc_tx).map_err(|e| format!("tx {transaction_id}: {e}"))?;
                    let outputs = map_outputs(rpc_tx).map_err(|e| format!("tx {transaction_id}: {e}"))?;
                    let is_spam = is_likely_spam(&subnetwork_id, mass, &inputs, &outputs);
                    transactions.push(TransactionRow {
                        transaction_id: hash_to_bytes(transaction_id),
                        subnetwork_id,
                        hash:           verbose_data.hash.map(hash_to_bytes),
                        mass,
                        payload:        rpc_tx.payload.as_ref().filter(|p| !p.is_empty()).map(|p| p.to_vec()),
                        block_time:     Some(block_time),
                        version:        rpc_tx.version.and_then(|v| (v != 0).then_some(v as i16)),
                        block_hash:     Some(hash_to_bytes(included_in)),
                        accepted_by:    hash_to_bytes(block_hash),
                        is_spam,
                        inputs,
                        outputs,
                    });

                    for output in &rpc_tx.outputs {
                        if let Some(address) = output
                            .verbose_data.as_ref()
                            .and_then(|vd| vd.script_public_key_address.as_ref())
                            .map(|a| a.payload_to_string())
                        {
                            if seen_addr_tx.insert((address.clone(), transaction_id)) {
                                address_transactions.push(AddressTransactionRow {
                                    address,
                                    transaction_id: hash_to_bytes(transaction_id),
                                    block_time,
                                });
                            }
                        }
                    }

                    for input in &rpc_tx.inputs {
                        if let Some(address) = input
                            .verbose_data.as_ref()
                            .and_then(|ivd| ivd.utxo_entry.as_ref())
                            .and_then(|utxo| utxo.verbose_data.as_ref())
                            .and_then(|uvd| uvd.script_public_key_address.as_ref())
                            .map(|a| a.payload_to_string())
                        {
                            if seen_addr_tx.insert((address.clone(), transaction_id)) {
                                address_transactions.push(AddressTransactionRow {
                                    address,
                                    transaction_id: hash_to_bytes(transaction_id),
                                    block_time,
                                });
                            }
                        }
                    }
                }
            }
        }

        batches.push(IndexBatch {
            chain_blocks,
            transactions,
            address_transactions,
        });
    }

    Ok(batches)
}

/// Turn `get_blocks` response entries into DagBlockRow. `RpcBlock` (from
/// `get_blocks`) uses direct (non-Option) header fields, unlike VCP's
/// `RpcOptionalHeader`.
pub fn build_dag_block_rows(blocks: &[RpcBlock]) -> Vec<DagBlockRow> {
    blocks.iter().map(|b| {
        let header = &b.header;
        let vd     = b.verbose_data.as_ref();

        let parents: Option<Vec<Vec<u8>>> = header.parents_by_level
            .get(0)
            .map(|level0| level0.iter().map(|h| hash_to_bytes(*h)).collect());

        let selected_parent = vd.map(|v| hash_to_bytes(v.selected_parent_hash));
        let tx_count = vd.map(|v| v.transaction_ids.len() as i16);

        DagBlockRow {
            hash:                    hash_to_bytes(header.hash),
            selected_parent,
            parents,
            tx_count,
            accepted_id_merkle_root: Some(hash_to_bytes(header.accepted_id_merkle_root)),
            bits:                    Some(header.bits as i64),
            blue_score:              Some(header.blue_score as i64),
            blue_work:               Some(header.blue_work.to_be_bytes_var()),
            daa_score:               Some(header.daa_score as i64),
            hash_merkle_root:        Some(hash_to_bytes(header.hash_merkle_root)),
            nonce:                   Some(header.nonce.to_be_bytes().to_vec()),
            pruning_point:           Some(hash_to_bytes(header.pruning_point)),
            timestamp:               Some(header.timestamp as i64),
            utxo_commitment:         Some(hash_to_bytes(header.utxo_commitment)),
            version:                 Some(header.version as i16),
        }
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_rpc_core::{
        RpcCovenantBinding, RpcNullableCovenantBinding, RpcOptionalTransactionInput,
        RpcOptionalTransactionInputVerboseData, RpcOptionalTransactionOutpoint,
        RpcOptionalTransactionOutput, RpcOptionalUtxoEntry,
    };

    fn output(binding: Option<(u16, Hash)>) -> RpcOptionalTransactionOutput {
        RpcOptionalTransactionOutput {
            value: Some(10_000_000),
            script_public_key: None,
            verbose_data: None,
            covenant: binding.map(|(i, id)| RpcCovenantBinding::new(i, id).into()),
        }
    }

    fn sample(spent: Option<Hash>) -> RpcOptionalTransaction {
        RpcOptionalTransaction {
            version: Some(1),
            inputs: vec![RpcOptionalTransactionInput {
                previous_outpoint: Some(RpcOptionalTransactionOutpoint {
                    transaction_id: Some(Hash::from_bytes([7; 32])),
                    index: Some(1),
                }),
                signature_script: None,
                sequence: None,
                sig_op_count: Some(0),
                compute_budget: Some(0),
                verbose_data: Some(RpcOptionalTransactionInputVerboseData {
                    utxo_entry: Some(RpcOptionalUtxoEntry::new(
                        Some(10_002_036), None, None, Some(false), None, spent,
                    )),
                }),
            }],
            outputs: vec![output(None)],
            lock_time: None,
            subnetwork_id: None,
            gas: None,
            payload: None,
            storage_mass: None,
            verbose_data: None,
        }
    }

    #[test]
    fn split_and_mixed_bindings_preserve_positions() {
        let id = Hash::from_bytes([1; 32]);
        let other = Hash::from_bytes([2; 32]);
        let mut tx = sample(Some(id));
        tx.inputs.extend(sample(None).inputs);
        tx.outputs = vec![
            output(Some((0, id))),
            output(None),
            output(Some((0, id))),
            output(Some((1, other))),
        ];
        let inputs = map_inputs(&tx).unwrap().unwrap();
        let outputs = map_outputs(&tx).unwrap().unwrap();
        assert_eq!(inputs[0].covenant_id, Some(vec![1; 32]));
        assert_eq!(inputs[0].previous_outpoint_index, Some(1));
        assert_eq!(inputs[1].covenant_id, None);
        for i in [0, 2] {
            assert_eq!(outputs[i].index as usize, i);
            assert_eq!(outputs[i].authorizing_input, Some(0));
            assert_eq!(outputs[i].covenant_id, inputs[0].covenant_id);
        }
        assert_eq!(outputs[1].authorizing_input, None);
        assert_eq!(outputs[1].covenant_id, None);
        assert_eq!(outputs[3].authorizing_input, Some(1));
        assert_eq!(outputs[3].covenant_id, Some(vec![2; 32]));
    }

    #[test]
    fn spam_pattern_excludes_genesis_and_spend_without_successor() {
        let spam = |tx: &RpcOptionalTransaction| {
            is_likely_spam(&None, Some(1624), &map_inputs(tx).unwrap(), &map_outputs(tx).unwrap())
        };
        let mut tx = sample(None);
        assert!(spam(&tx));
        tx.outputs[0].covenant = Some(RpcNullableCovenantBinding(None));
        assert!(spam(&tx));
        tx.version = Some(0);
        assert!(spam(&tx));

        let id = Hash::from_bytes([3; 32]);
        let mut genesis = sample(None);
        genesis.outputs[0] = output(Some((0, id)));
        assert!(!spam(&genesis));
        let mut spend = sample(Some(id));
        spend.version = Some(0);
        assert!(!spam(&spend));
    }

    #[test]
    fn rejects_invalid_bindings_and_incomplete_spent_data() {
        let mut tx = sample(None);
        let id = Hash::from_bytes([9; 32]);
        tx.outputs[0] = output(Some((1, id)));
        assert!(map_outputs(&tx).is_err());
        tx.outputs[0] = output(Some((0, id)));
        tx.version = Some(0);
        assert!(map_outputs(&tx).is_err());
        tx.inputs[0].verbose_data.as_mut().unwrap().utxo_entry = None;
        assert!(map_inputs(&tx).is_err());
    }
}
