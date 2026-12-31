//! Issuance does not contribute to transfer deltas. These decoders only
//! produce immutable script proofs. The confirmed stats worker resolves
//! outpoints and derives balances from those proofs.
use super::{
    Decoded, Input, Output, Proof, ProofState, Result, WIDTHS, check_commitment, pushes,
    state_delta,
};
use sha2::{Digest, Sha256};

fn pinned_issuer(code: &[u8]) -> bool {
    // Pin code on both sides of the state. The two older public-mint
    // TokenSeed artifacts also have a fixed first constructor argument.
    let (widths, end, digest, seed_key): (&[u8], _, _, _) = match code.len() {
        8499 => (
            &[8, 8, 8, 8, 8, 8, 8, 1, 32, 32, 32, 8, 8, 1, 32, 32],
            284,
            "d6e7f52db3fce995d8b33d2b028912671497851a5a73f63b19ccd1b2005a781d",
            None,
        ),
        1473 => (
            &[32; 3],
            133,
            "928235f6f3a4c827b93d1a6d0c33ad809e00d1b6a5c7010b502514c5f984590b",
            None,
        ),
        1408 => (
            &[32; 3],
            133,
            "bdfb73075fc9b2c078a8667e80fd9b07fcb967f35029d48466c965b0cad2a452",
            Some("6ea2c53a45cc4dcd6156bc7d135ca9b6466bd691465206d660d0ef29ebc6c2ec"),
        ),
        1355 => (
            &[32; 3],
            133,
            "65db6b1cd69b7abcec4fa72c69661f7adefb67265609bf3ed29bdbdc1e99c018",
            Some("f79a3fccf6f87d7076662410a17e54d1531889d9b60f630f9fbb8465a384e62d"),
        ),
        _ => return false,
    };
    let mut offset = 34;
    for &width in widths {
        if code[offset] != width {
            return false;
        }
        offset += 1 + usize::from(width);
    }
    offset == end
        && seed_key.is_none_or(|k| hex::encode(&code[35..67]) == k)
        && hex::encode(
            Sha256::new()
                .chain_update(&code[..34])
                .chain_update(&code[end..])
                .finalize(),
        ) == digest
}

// Called after pinning the program, push widths and the full commitment.
// The first counter is the remaining lifetime allowance. Counters 1–3
// describe the replenishing rate limit. A pause does not consume supply.
// BridgeMint field order: https://kaspador.github.io/kusdt-docs/contracts/bridge-mint/
// Restrict allowances to the reviewed default class and empty optional fields.
fn issuer_state(code: &[u8]) -> ProofState {
    match code.len() {
        1355 | 1408 => ProofState::Seed,
        8499 => {
            let remaining = i64::from_le_bytes(code[35..43].try_into().unwrap());
            if remaining >= 0
                && code[98] <= 1
                && code[166..198] == [0; 32]
                && code[219..251] == [0; 32]
                && code[252..284] == [0; 32]
            {
                ProofState::Minter(remaining)
            } else {
                ProofState::UnknownIssuer
            }
        }
        // The reviewed 1473-byte issuer has no proven lifetime counter.
        _ => ProofState::UnknownIssuer,
    }
}

pub fn issuer_proof(code: &[u8], script: &[u8]) -> Result<Proof> {
    if !pinned_issuer(code) {
        return Err("unrecognized KCC-20 issuer");
    }
    check_commitment(script, code)?;
    Ok(Proof {
        script: script.try_into().unwrap(),
        template: code[2..34].try_into().unwrap(),
        state: issuer_state(code),
    })
}

/// A public-mint genesis may lock its second output to a TokenSeed.
/// Only accept the exact script for a pinned program and the funding key.
pub fn seed_proof(previous: &[u8], output: &[u8]) -> Option<Proof> {
    let [0x20, authority @ .., 0xac] = previous else {
        return None;
    };
    if authority.len() != 32 {
        return None;
    }
    for template in [
        include_bytes!("../../backfill/seed/b7824660.bin").as_slice(),
        include_bytes!("../../backfill/seed/c8a08711.bin").as_slice(),
    ] {
        let mut candidate = template.to_vec();
        candidate[68..100].copy_from_slice(authority);
        if let Ok(proof) = issuer_proof(&candidate, output) {
            return Some(proof);
        }
    }
    None
}

fn number(bytes: &[u8]) -> Result<u64> {
    let mut raw = [0; 8];
    raw.get_mut(..bytes.len())
        .ok_or("invalid issuer field width")?
        .copy_from_slice(bytes);
    Ok(u64::from_le_bytes(raw))
}

// The pinned minter has seven fixed-width counters followed by a pause flag.
// Decode known paths only. A candidate is usable only after matching the
// complete successor commitment, including every other byte of the program.
fn successor(
    args: &[&[u8]],
    code: &[u8],
    tag: &[u8],
    quantity: u64,
    count: u64,
) -> Result<Vec<u8>> {
    let mut next = code.to_vec();
    let field = |i: usize| 35 + 9 * i..43 + 9 * i;
    let read = |i| number(&code[field(i)]);
    let failed = "invalid minter counter";
    match (code.len(), tag, args.len()) {
        (1473, [0xe3, 0x50, 0x51, 0x80], 10) => {}
        (8499, [0xd6, 0xab, 0x26, 0x4c], 16) => {
            let path = match args[0] {
                [1] => 4,
                [2] => 5,
                _ => return Err("unknown minter path"),
            };
            if number(args[1])? != read(path)? {
                return Err("invalid mint sequence");
            }
            let refill = read(3)?.checked_mul(number(args[2])?).ok_or(failed)?;
            let available = read(1)?.checked_add(refill).ok_or(failed)?.min(read(2)?);
            for (index, value) in [
                (0, read(0)?.checked_sub(quantity)),
                (1, available.checked_sub(quantity)),
                (path, read(path)?.checked_add(count)),
            ] {
                next[field(index)].copy_from_slice(&value.ok_or(failed)?.to_le_bytes());
            }
        }
        (8499, [0x35, 0x0b, 0x11, 0x49], 3) | (8499, [0x71, 0xc1, 0xf9, 0x60], 8) => {
            if args.len() == 8 && (args[0] != [1] || !args[1].is_empty() || !args[2].is_empty()) {
                return Err("invalid issuer resume command");
            }
            next[field(6)].copy_from_slice(&read(6)?.checked_add(1).ok_or(failed)?.to_le_bytes());
            next[98] = u8::from(args.len() == 3);
        }
        _ => return Err("unknown issuer entrypoint"),
    }
    Ok(next)
}

fn token_proof(template: &[u8], fields: &[&[u8]], body: &[u8], script: &[u8]) -> Result<Proof> {
    if template.len() != 32 || fields.len() != 6 || body.len() > 11458 {
        return Err("invalid token constructor");
    }
    let mut code = Vec::with_capacity(146 + body.len());
    code.extend([0x6b, 0x20]);
    code.extend(template);
    for (value, width) in fields.iter().zip(WIDTHS) {
        if value.len() != width {
            return Err("invalid token state field");
        }
        code.push(width as u8);
        code.extend(*value);
    }
    code.extend(body);
    let state = state_delta(&code, script)?;
    Ok(Proof {
        script: script.try_into().unwrap(),
        template: template.try_into().unwrap(),
        state: ProofState::Token(state),
    })
}

pub(super) fn decode(inputs: &[Input<'_>], outputs: &[Output<'_>]) -> Result<Option<Decoded>> {
    let [input] = inputs else { return Ok(None) };
    if input.signature.len() < 1355 {
        return Ok(None);
    }
    let Ok(args) = pushes(input.signature, 16) else {
        return Ok(None);
    };
    let [.., tag, code] = args.as_slice() else {
        return Ok(None);
    };
    if !pinned_issuer(code) {
        return Ok(None);
    }
    let mut proofs = vec![issuer_proof(code, input.script)?];
    if outputs.is_empty()
        || outputs
            .iter()
            .any(|o| o.authorizing_input != i32::from(input.index))
    {
        return Err("wrong issuer authorization");
    }
    let mut ordered: Vec<_> = outputs.iter().collect();
    ordered.sort_unstable_by_key(|o| o.index);
    if ordered
        .windows(2)
        .any(|pair| pair[0].index == pair[1].index)
    {
        return Err("duplicate issuer output");
    }
    let issued = &ordered[1..];
    let mut total = 0u64;
    let start = match (*tag, args.len()) {
        ([0xe3, 0x50, 0x51, 0x80], 10) => Some(0),
        ([0xd6, 0xab, 0x26, 0x4c], 16) => Some(3),
        _ => None,
    };
    if let Some(start) = start {
        let columns = &args[start..start + 6];
        if issued.is_empty()
            || columns
                .iter()
                .zip(WIDTHS)
                .any(|(v, w)| v.len() != w * issued.len())
        {
            return Err("wrong issuance state count");
        }
        for (position, output) in issued.iter().enumerate() {
            let fields: [&[u8]; 6] = std::array::from_fn(|j| {
                let w = WIDTHS[j];
                &columns[j][position * w..(position + 1) * w]
            });
            total = total
                .checked_add(number(fields[0])?)
                .ok_or("issuance overflow")?;
            proofs.push(token_proof(
                &code[2..34],
                &fields,
                args[args.len() - 3],
                output.script,
            )?);
        }
    } else if !issued.is_empty() {
        return Err("unexpected admin outputs");
    }
    let next = successor(&args, code, tag, total, issued.len() as u64)?;
    proofs.push(issuer_proof(&next, ordered[0].script)?);
    Ok(Some(Decoded {
        proofs,
        changes: Vec::new(),
    }))
}

fn covenant_proof(
    key: &[u8],
    body: &[u8],
    owner: &[u8],
    quantity: u64,
    script: &[u8],
) -> Result<Proof> {
    token_proof(
        key,
        &[
            &quantity.to_le_bytes(),
            owner,
            &[4],
            &[0],
            &[0; 32],
            &[0; 32],
        ],
        body,
        script,
    )
}

fn quantity(data: &[u8]) -> Result<u64> {
    if data.last().is_some_and(|b| b & 0x80 != 0) {
        return Err("negative launch amount");
    }
    number(data)
}

/// These launches supply the token body and initial allocations in a
/// market input. Each candidate must reproduce a pinned token program and
/// its output P2SH. Never classify the market itself as a token or issuer.
pub fn launch_proofs(
    signature: &[u8],
    previous: &[u8],
    market_id: &[u8],
    outputs: &[&[u8]],
) -> Result<Option<Vec<Proof>>> {
    let Ok(args) = pushes(signature, 34) else {
        return Ok(None);
    };
    let [.., tag, market] = args.as_slice() else {
        return Ok(None);
    };
    let proofs = match (*tag, market.len(), args.len(), outputs) {
        ([0xa6, 0x51, 0xf2, 0x78], 8008 | 8080, 4, [lots, reserve]) if args[0] == [0x6b] => {
            if hex::encode(Sha256::digest(&market[412..956]))
                != "4433f2c4e57f3252899bff8f5b129fbf4755f54106e3697f693be2cf6f8167f2"
            {
                return Ok(None);
            }
            let key = &market[413..445];
            let inventory = number(&market[446..449])? * number(&market[450..452])?;
            vec![
                covenant_proof(key, args[1], market_id, inventory, lots)?,
                covenant_proof(key, args[1], market_id, number(&market[581..585])?, reserve)?,
            ]
        }
        ([0x21, 0xd8, 0xcc, 0xbf], 17519, 18, [lots, buyer])
            if args[14] == [0x6b] && args[0] == args[7] =>
        {
            let mut proofs = Vec::with_capacity(2);
            for (n, script) in [(0, lots), (7, buyer)] {
                let amount = quantity(args[n + 1])?.to_le_bytes();
                proofs.push(token_proof(
                    args[0],
                    &[
                        &amount,
                        args[n + 2],
                        args[n + 3],
                        args[n + 4],
                        args[n + 5],
                        args[n + 6],
                    ],
                    args[15],
                    script,
                )?);
            }
            proofs
        }
        ([0x90, 0x1f, 0x9b, 0x88], 29868, 34, [lots, buyer, reserve]) if args[17] == [0x6b] => {
            let (key, body) = (args[20], args[18]);
            vec![
                covenant_proof(key, body, market_id, quantity(args[1])?, lots)?,
                token_proof(key, &args[21..27], body, buyer)?,
                covenant_proof(key, body, args[8], number(&market[3462..3466])?, reserve)?,
            ]
        }
        _ => return Ok(None),
    };
    check_commitment(previous, market)?;
    Ok(Some(proofs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kcc20::decode_with_states;

    #[test]
    fn allowance_requires_an_exact_default_class_bridge_minter() {
        let witness = include_bytes!("../../tests/fixtures/issue-026636ac.witness");
        let mut code = pushes(witness, 16).unwrap().pop().unwrap().to_vec();
        let lock = |code: &[u8]| {
            let hash = blake2b_simd::Params::new().hash_length(32).hash(code);
            [&[0xaa, 0x20][..], hash.as_bytes(), &[0x87]].concat()
        };
        let original = lock(&code);
        let read = |code: &[u8]| issuer_proof(code, &lock(code)).unwrap().state;
        assert_eq!(read(&code), ProofState::Minter(999_991_693_587_617));
        // A drained bucket and pause do not change the lifetime budget.
        code[44..52].fill(0);
        code[98] = 1;
        assert!(issuer_proof(&code, &original).is_err());
        assert_eq!(read(&code), ProofState::Minter(999_991_693_587_617));
        code[35..43].fill(0);
        assert_eq!(read(&code), ProofState::Minter(0));
        for index in [166, 219, 252] {
            code[index] = 1;
            assert_eq!(read(&code), ProofState::UnknownIssuer);
            code[index] = 0;
        }
        code[35..43].copy_from_slice(&(-1i64).to_le_bytes());
        assert_eq!(read(&code), ProofState::UnknownIssuer);
        *code.last_mut().unwrap() ^= 1;
        assert!(issuer_proof(&code, &lock(&code)).is_err());
    }

    #[test]
    fn genesis_seed_needs_exact_authority_and_commitment() {
        for (prev, output) in [
            (
                "208e7000db9269caa117be46c96ab6259550d83944a507ddc74c10bc581e4f02ecac",
                "aa20007964ad067844907c7851f18d2c75c2716fbfa1ed71517ed37ba56df2608a6d87",
            ),
            (
                "20cd9f067e36ba72c3549c0d25f619600b4c3bced5a20d11112dd62d257a422b60ac",
                "aa20a47c33741ded5eb493da4765438ac631c260e14a38fb066d54692c17b6c04fa887",
            ),
        ] {
            let mut prev = hex::decode(prev).unwrap();
            let script = hex::decode(output).unwrap();
            assert_eq!(seed_proof(&prev, &script).unwrap().state, ProofState::Seed);
            assert!(seed_proof(&prev, &[0; 35]).is_none());
            prev[1] ^= 1;
            assert!(seed_proof(&prev, &script).is_none());
        }
    }

    #[test]
    fn launches_verify_market_and_every_allocated_token_script() {
        let fixtures = [
            (
                include_bytes!("../../tests/fixtures/market-02dac2ea.witness").as_slice(),
                "aa20e0380992c5e5c15caf820b9b1c9fcc4caa55743f4408acdfe39fcd6efc11a18587",
                "ce112beb018d7dcae3b72a5db53fa10ccd6548cfce98c4578846c2bdd9d363c0",
                &[
                    "aa206aea8bd022e9b3fc4249a5d06ec97f3e3364b0c4490988abc13344ee70a574b887",
                    "aa201bd5272feac04a380c56b32a496d631b71bf5f54902f5394971bbf41fb9c91d987",
                ][..],
            ),
            (
                include_bytes!("../../tests/fixtures/market-15c89398.witness").as_slice(),
                "aa2017f61112fc6c5ca7fc6acaf63e15c678c853a40acb9bd5562a970d304c94a71087",
                "3e0c28e1c7e0be1a1bf44773430559f68af6e778c719289a2e7a2864cc85eded",
                &[
                    "aa2050a31ef7fd2e8cb94d84bcfcce2e6ebdecba45fffc747449c1aa618eb4dab0f687",
                    "aa204e147a25cbbbec1b57f6bed2f8e1509f1b4bf18222f153215eb773c357ea185387",
                ][..],
            ),
            (
                include_bytes!("../../tests/fixtures/market-79fdfb9d.witness").as_slice(),
                "aa20646434f98b61441b1acfb8b4fa7be0cb8ec9dd489a1722213a7db4261377f9e387",
                "14ccc03c1866ba8ccf8424f1dfa093bba67b191ed005d7849c32922ef02bdd1f",
                &[
                    "aa20b252fd220b46c341011c13c8f0617f0626727cd782e99642783936ad6fb9070887",
                    "aa202f17cac397575a8bc8419d68c7265938f07770fd221d130159d34a7bbff6849387",
                    "aa201e2f94e10892c454bebe7713a27b21311ee9407dddfbfbf9c2ec95e5f09ce71787",
                ][..],
            ),
        ];
        for (witness, prev, owner, outs) in fixtures {
            let prev = hex::decode(prev).unwrap();
            let owner = hex::decode(owner).unwrap();
            let scripts: Vec<_> = outs.iter().map(|s| hex::decode(s).unwrap()).collect();
            let mut outputs: Vec<_> = scripts.iter().map(|s| s.as_slice()).collect();
            let proofs = launch_proofs(witness, &prev, &owner, &outputs)
                .unwrap()
                .unwrap();
            assert_eq!(proofs.len(), outputs.len());
            assert!(proofs.iter().all(|p| p.state.token().unwrap().amount > 0));
            assert!(launch_proofs(witness, &[0; 35], &owner, &outputs).is_err());
            outputs.swap(0, 1);
            assert!(launch_proofs(witness, &prev, &owner, &outputs).is_err());
        }
    }

    #[test]
    fn issuers_and_tokens_have_disjoint_verified_states_without_transfers() {
        for (witness, prev, issuer, token) in [
            (
                include_bytes!("../../tests/fixtures/issue-026636ac.witness").as_slice(),
                "aa20424d99ccaf8574fd77040c2e1302235d9210a1a9aed093ee1cfd3263fc5d311b87",
                "aa20abadb61eef75f4cc6072ee81e6013b299daffe52d81e29262ea07dede004742187",
                "aa20ab3438d030e91eb2cff217eba59f9084be7ee6a45b5a26863daa257dfae1edf287",
            ),
            (
                include_bytes!("../../tests/fixtures/issue-02aaaec4.witness").as_slice(),
                "aa201c3048ea2959917f7f4557dc2f432eac81a56437a71a28c024f7d96a8ce61c1187",
                "aa201c3048ea2959917f7f4557dc2f432eac81a56437a71a28c024f7d96a8ce61c1187",
                "aa20e36c5a89845338e95a3dd45ba96b03a8af4fbd1f5ba6160fcd0f44c9d6bdd2d987",
            ),
        ] {
            let prev = hex::decode(prev).unwrap();
            let issuer = hex::decode(issuer).unwrap();
            let token = hex::decode(token).unwrap();
            let i = [Input {
                index: 0,
                script: &prev,
                signature: witness,
            }];
            let mut outs = [
                Output {
                    index: 0,
                    script: &issuer,
                    authorizing_input: 0,
                },
                Output {
                    index: 1,
                    script: &token,
                    authorizing_input: 0,
                },
            ];
            let decoded = decode_with_states(&i, &outs).unwrap().unwrap();
            assert!(decoded.changes.is_empty());
            assert_eq!(decoded.proofs.len(), 3);
            let mut amounts = decoded
                .proofs
                .iter()
                .filter_map(|p| p.state.token().map(|s| s.amount));
            let issued = amounts.next().unwrap();
            assert!(issued > 0);
            assert!(amounts.next().is_none());
            if prev != issuer {
                assert_eq!(
                    decoded.proofs[0].state,
                    ProofState::Minter(999_991_693_587_617)
                );
                assert_eq!(
                    decoded.proofs[2].state,
                    ProofState::Minter(999_991_693_587_617 - issued)
                );
            } else {
                assert_eq!(decoded.proofs[0].state, ProofState::UnknownIssuer);
                assert_eq!(decoded.proofs[2].state, ProofState::UnknownIssuer);
            }
            outs[0].script = &token;
            assert!(decode_with_states(&i, &outs).is_err());
            let mut code = pushes(witness, 16).unwrap().pop().unwrap().to_vec();
            assert!(issuer_proof(&code, &prev).is_ok());
            code[34] ^= 1;
            assert!(!pinned_issuer(&code));
            code[34] ^= 1;
            *code.last_mut().unwrap() ^= 1;
            assert!(!pinned_issuer(&code));
        }
    }
}
