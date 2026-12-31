//! Decode one accepted KCC-20 family at a time. Consensus supplies acceptance,
//! including owner/borrow authorization and native KAS constraints. Independently
//! bind every old and new token state to its actual P2SH output before indexing.
//! See https://github.com/kaspanet/kccs/blob/main/kcc-0020.md

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

mod issuance;
pub use issuance::{issuer_proof, launch_proofs, seed_proof};

pub struct Input<'a> {
    pub index: i16,
    pub script: &'a [u8],
    pub signature: &'a [u8],
}

pub struct Output<'a> {
    pub index: i16,
    pub script: &'a [u8],
    pub authorizing_input: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Delta {
    pub owner_scheme: i16,
    pub owner: [u8; 32],
    pub class: [u8; 32],
    pub amount: i64,
}

/// A reviewed issuer has no token balance. An unknown allowance must
/// block the entire cap, even if another issuer has a proven amount.
#[derive(Debug, PartialEq, Eq)]
pub enum ProofState {
    Token(Delta),
    Minter(i64),
    Seed,
    UnknownIssuer,
}

impl ProofState {
    pub fn token(&self) -> Option<&Delta> {
        match self {
            Self::Token(delta) => Some(delta),
            _ => None,
        }
    }
}

/// A verified immutable script. Zero-amount tokens retain their owner.
#[derive(Debug, PartialEq, Eq)]
pub struct Proof {
    pub script: [u8; 35],
    pub template: [u8; 32],
    pub state: ProofState,
}

#[derive(Debug)]
pub struct Decoded {
    pub proofs: Vec<Proof>,
    pub changes: Vec<Delta>,
}

type Result<T> = std::result::Result<T, &'static str>;
const TRANSFER: &[u8] = &[0x79, 0xc7, 0x1c, 0x23];
const DELEGATE: &[u8] = &[0xfd, 0x3e, 0xf1, 0x4a];
const WIDTHS: [usize; 6] = [8, 32, 1, 1, 32, 32];
const STATE: std::ops::Range<usize> = 34..146;

// Each fingerprint pins all script bytes except the fixed 112-byte state.
// A template hash in the header or dispatch tag alone does not identify code.
const TEMPLATES: &[(usize, [u8; 32])] = &[
    // 9703112ee6e3555107cd168858992b77d3b74f655205b2b463b1f9ec2ec73cf7
    (
        4031,
        [
            0xe8, 0x74, 0x05, 0xef, 0x5a, 0x22, 0x71, 0x67, 0xe3, 0x73, 0xf9, 0x49, 0x68, 0x43,
            0x2c, 0xce, 0xc6, 0xd7, 0x92, 0xc4, 0x7d, 0xce, 0x78, 0x3a, 0x41, 0xf4, 0x5c, 0x00,
            0x95, 0xa9, 0x71, 0x37,
        ],
    ),
    // 3c1a50add31375a61341f0e041c5eb35ba122684894d37fea8270441088c8564
    (
        7214,
        [
            0xea, 0xa6, 0x12, 0x88, 0xe9, 0xf6, 0x88, 0x85, 0x8a, 0x14, 0x24, 0xe1, 0xc4, 0xdb,
            0x2c, 0x99, 0x29, 0xd0, 0x4e, 0x05, 0x3e, 0x96, 0x02, 0xdb, 0xa8, 0xcb, 0xc6, 0x6f,
            0x2c, 0x27, 0x03, 0x3d,
        ],
    ),
    // ff3ae732e3a2819bf9181f5aed6b1e9d0f7abea70a1dd655b8e777cbcbd2422b
    (
        11458,
        [
            0xc8, 0x69, 0xcf, 0x58, 0x0c, 0x55, 0xc4, 0x09, 0x9f, 0x37, 0xa2, 0x37, 0xc1, 0x92,
            0x8b, 0x53, 0x90, 0xcb, 0x10, 0xba, 0x8c, 0x08, 0xb5, 0xb4, 0x43, 0x7c, 0xfa, 0xd7,
            0xaa, 0x3f, 0xf3, 0x62,
        ],
    ),
];

fn recognized(signature: &[u8]) -> Option<&[u8]> {
    for &(size, fingerprint) in TEMPLATES {
        let Some(start) = signature.len().checked_sub(size) else {
            continue;
        };
        let code = &signature[start..];
        if code.starts_with(&[0x6b, 0x20])
            && Sha256::new()
                .chain_update(&code[..STATE.start])
                .chain_update(&code[STATE.end..])
                .finalize()[..]
                == fingerprint
        {
            return Some(code);
        }
    }
    None
}

fn check_commitment(output: &[u8], redeem: &[u8]) -> Result<()> {
    let hash = blake2b_simd::Params::new().hash_length(32).hash(redeem);
    match output {
        [0xaa, 0x20, digest @ .., 0x87] if digest == hash.as_bytes() => Ok(()),
        _ => Err("KCC-20 P2SH mismatch"),
    }
}

// Read only pushes. A single output often encodes its scheme as OP_1..OP_16.
fn stack(data: &[u8]) -> Result<Vec<&[u8]>> {
    pushes(data, 9)
}

fn pushes(mut data: &[u8], limit: usize) -> Result<Vec<&[u8]>> {
    const SMALL: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    let mut args = Vec::with_capacity(limit);
    while let Some((&opcode, rest)) = data.split_first() {
        if args.len() == limit {
            return Err("too many KCC-20 pushes");
        }
        data = rest;
        let len = match opcode {
            0..=75 => usize::from(opcode),
            76..=78 => {
                let width = 1 << (opcode - 76);
                let (size, rest) = data.split_at_checked(width).ok_or("short push length")?;
                let mut bytes = [0; 4];
                bytes[..width].copy_from_slice(size);
                data = rest;
                u32::from_le_bytes(bytes) as usize
            }
            79 => {
                args.push(&[0x81][..]);
                continue;
            }
            81..=96 => {
                let n = usize::from(opcode - 81);
                args.push(&SMALL[n..=n]);
                continue;
            }
            _ => return Err("non-push KCC-20 argument"),
        };
        let (value, rest) = data.split_at_checked(len).ok_or("truncated KCC-20 push")?;
        args.push(value);
        data = rest;
    }
    Ok(args)
}

struct State {
    amount: i64,
    owner: [u8; 32],
    scheme: u8,
    borrow: u8,
    guard: [u8; 32],
    class: [u8; 32],
}

impl State {
    fn read(script: &[u8]) -> Result<Self> {
        let mut fields = &script[STATE];
        fn field<const N: usize>(data: &mut &[u8]) -> Result<[u8; N]> {
            let (width, rest) = data.split_first().ok_or("missing state field")?;
            if usize::from(*width) != N {
                return Err("invalid KCC-20 field width");
            }
            let (value, rest) = rest.split_first_chunk().ok_or("short state field")?;
            *data = rest;
            Ok(*value)
        }
        let state = Self {
            amount: i64::from_le_bytes(field(&mut fields)?),
            owner: field(&mut fields)?,
            scheme: field::<1>(&mut fields)?[0],
            borrow: field::<1>(&mut fields)?[0],
            guard: field(&mut fields)?,
            class: field(&mut fields)?,
        };
        if state.amount < 0 || state.scheme > 4 || state.borrow > 3 {
            return Err("invalid KCC-20 quantity or scheme");
        }
        Ok(state)
    }

    fn delta(&self) -> Delta {
        Delta {
            owner_scheme: i16::from(self.scheme),
            owner: self.owner,
            class: self.class,
            amount: self.amount,
        }
    }

    fn proof(&self, template: [u8; 32], script: &[u8]) -> Result<Proof> {
        Ok(Proof {
            script: script
                .try_into()
                .map_err(|_| "invalid KCC-20 script length")?,
            template,
            state: ProofState::Token(self.delta()),
        })
    }

    fn owner_witness(&self, witness: &[u8]) -> Result<()> {
        if witness.len() != [65, 97, 98, 1, 0][self.scheme as usize] {
            return Err("invalid KCC-20 owner witness length");
        }
        Ok(())
    }

    fn check_leader(&self, witness: &[u8], next: &State) -> Result<()> {
        let auth = match witness {
            [0, auth @ ..] => return self.owner_witness(auth),
            [1, auth @ ..] => auth,
            _ => return Err("invalid KCC-20 transfer path"),
        };
        let (threshold, guard) = match (self.borrow, auth.len()) {
            (1, 0) => {
                let bytes = self.guard.first_chunk::<8>().ok_or("short threshold")?;
                (i64::from_le_bytes(*bytes).max(0), &self.guard[..])
            }
            (2, 65) => (0, &self.guard[..]),
            (3, 129) => (0, &auth[..32]),
            _ => return Err("invalid KCC-20 borrow witness"),
        };
        if self.owner != next.owner
            || self.scheme != next.scheme
            || self.borrow != next.borrow
            || next.guard != guard
            || next.amount - self.amount <= threshold
        {
            return Err("invalid KCC-20 borrowed successor");
        }
        Ok(())
    }
}

/// Verify an individual archived state. The positive (or zero) quantity
/// belongs to this outpoint. The caller must account for its direction.
pub fn state_delta(redeem: &[u8], script: &[u8]) -> Result<Delta> {
    if recognized(redeem) != Some(redeem) {
        return Err("unsupported KCC-20 redeem script");
    }
    check_commitment(script, redeem)?;
    Ok(State::read(redeem)?.delta())
}

/// None = unsupported program. Some(empty) = valid transfer without a net
/// movement. The caller groups by covenant ID and must include every family
/// input and output. Never assign pairwise flows for a many-to-many transfer.
pub fn decode(inputs: &[Input<'_>], outputs: &[Output<'_>]) -> Result<Option<Vec<Delta>>> {
    Ok(transfer(inputs, outputs)?.map(|decoded| decoded.changes))
}

/// Return proofs even for zero-net transfers and issuer transitions. Never
/// return a partial batch if any output or conservation check fails.
pub fn decode_with_states(inputs: &[Input<'_>], outputs: &[Output<'_>]) -> Result<Option<Decoded>> {
    match transfer(inputs, outputs)? {
        Some(decoded) => Ok(Some(decoded)),
        None => issuance::decode(inputs, outputs),
    }
}

fn transfer(inputs: &[Input<'_>], outputs: &[Output<'_>]) -> Result<Option<Decoded>> {
    let Some(reference) = inputs.iter().find_map(|i| recognized(i.signature)) else {
        return Ok(None);
    };
    let template = reference[2..34].try_into().unwrap();
    let mut proofs = Vec::with_capacity(inputs.len() + outputs.len());
    if outputs.is_empty() {
        return Err("invalid reference KCC-20 family size");
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut leader = None;
    let mut class = None;
    let mut net = BTreeMap::<(u8, [u8; 32]), i64>::new();
    let mut total = 0i64;
    for input in inputs {
        if input.index < 0 || !seen.insert(input.index) {
            return Err("invalid KCC-20 input index");
        }
        let mut args = stack(input.signature)?;
        let redeem = args.pop().ok_or("missing KCC-20 redeem script")?;
        if redeem.len() != reference.len()
            || redeem[..STATE.start] != reference[..STATE.start]
            || redeem[STATE.end..] != reference[STATE.end..]
        {
            return Err("mixed KCC-20 programs");
        }
        check_commitment(input.script, redeem)?;
        let old = State::read(redeem)?;
        proofs.push(old.proof(template, input.script)?);
        if *class.get_or_insert(old.class) != old.class {
            return Err("mixed KCC-20 input classes");
        }
        total = total
            .checked_add(old.amount)
            .ok_or("KCC-20 quantity overflow")?;
        *net.entry((old.scheme, old.owner)).or_default() -= old.amount;
        let tag = args.pop().ok_or("missing KCC-20 entrypoint")?;
        let witness = args.pop().ok_or("missing KCC-20 witness")?;
        match tag {
            TRANSFER if args.len() == 6 && leader.is_none() => {
                leader = Some((input.index, args, witness, redeem, old))
            }
            DELEGATE if args.is_empty() => old.owner_witness(witness)?,
            _ => return Err("unexpected KCC-20 entrypoint or arguments"),
        }
    }

    let (index, columns, witness, redeem, old) = leader.ok_or("no KCC-20 leader")?;
    if columns
        .iter()
        .zip(WIDTHS)
        .any(|(c, w)| c.len() != w * outputs.len())
    {
        return Err("KCC-20 state count mismatch");
    }
    let mut ordered: Vec<_> = outputs.iter().collect();
    ordered.sort_unstable_by_key(|o| o.index);
    let mut previous = -1;
    let mut next_script = redeem.to_vec();
    for (position, output) in ordered.into_iter().enumerate() {
        if output.index <= previous || output.authorizing_input != i32::from(index) {
            return Err("invalid KCC-20 output order or authorization");
        }
        previous = output.index;
        // KCC-1 arrays of records are column-major. Keep the six length
        // prefixes and replace only each field's bytes in the redeem script.
        let mut cursor = STATE.start;
        for (column, width) in columns.iter().zip(WIDTHS) {
            cursor += 1;
            next_script[cursor..cursor + width]
                .copy_from_slice(&column[position * width..(position + 1) * width]);
            cursor += width;
        }
        check_commitment(output.script, &next_script)?;
        let next = State::read(&next_script)?;
        proofs.push(next.proof(template, output.script)?);
        if position == 0 {
            old.check_leader(witness, &next)?;
        }
        if next.class != old.class || next.amount > total {
            return Err("KCC-20 class or supply changed");
        }
        total -= next.amount;
        *net.entry((next.scheme, next.owner)).or_default() += next.amount;
    }
    if total != 0 {
        return Err("KCC-20 supply changed");
    }
    Ok(Some(Decoded {
        proofs,
        changes: net
            .into_iter()
            .filter(|(_, amount)| *amount != 0)
            .map(|((scheme, owner), amount)| Delta {
                owner_scheme: i16::from(scheme),
                owner,
                class: old.class,
                amount,
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SWAP: &[u8] = include_bytes!("../tests/fixtures/kcc20-516103fe.sig");

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn split(
        signature: &[u8],
        prev: &str,
        a: &str,
        b: &str,
        first: i16,
    ) -> Result<Option<Vec<Delta>>> {
        let old = bytes(prev);
        let (one, two) = (bytes(a), bytes(b));
        // Intentionally reversed. The encoded states refer to output-index order.
        decode(
            &[Input {
                index: 1,
                script: &old,
                signature,
            }],
            &[
                Output {
                    index: first + 1,
                    script: &two,
                    authorizing_input: 1,
                },
                Output {
                    index: first,
                    script: &one,
                    authorizing_input: 1,
                },
            ],
        )
    }

    #[test]
    fn mainnet_programs_match_both_commitments_and_exclude_change() {
        // Mainnet input #1 for each of the three deployed KCC-20 builds.
        // 516103fe18b9c130aa8f7208b8100b8f9175197f84a7825abd19a55f29c9fd0b
        let swaps = [
            (
                SWAP,
                "aa20e93b1b958284696c1956fd2a510c07f7c8c7c0cc1cf90b98ba674b38f6e9da1087",
                "aa2038c134ce4389ed65686e6a0db9cfe618976feb1a6fed7d9186415525f2e57d3987",
                "aa20b270e811a3e27d3f20bf58d9c90e9f9bf306f7e2d59af762d412364bc7abbe8187",
                1,
                30_965_592,
            ),
            // b65a25861d6d8ecbb5fe98bc7b6eeb31fb44d838af9ea1a49abb9aa0c6b7b367
            (
                include_bytes!("../tests/fixtures/kcc20-b65a2586.sig").as_slice(),
                "aa209259c766d04b792e2cb8a4efc238f363cec4822b7e9009e77a201968b167d1a187",
                "aa20be93a3412ff8eee9da5a734f91c8a4f660286e9c038af4a44ac44c1b6a77048d87",
                "aa20306dbc63afc6745c1641b1e5f34e4a77f1c074a2e89b34b3389cead3ae31d00387",
                1,
                94_133,
            ),
            // 0269fd5f01f1d0382344010b872172a82f5005870cab3dc2b9bcf50110ff5451
            (
                include_bytes!("../tests/fixtures/kcc20-0269fd5f.sig").as_slice(),
                "aa20a6434b1813c991030a49b81bb2de16d27b3a939ee50147db3e290aa6de8c1db087",
                "aa205b0f89818fcc37ddbd342f19934512329dc8880f1b5e5cf7b0ad61717439f76087",
                "aa20ed281c2bfdc3a8a97c4687f77e8a359a9f74b78c37212d12822214b17fe22f0987",
                3,
                769_357,
            ),
        ];
        for (signature, prev, a, b, first, quantity) in swaps {
            let movement = split(signature, prev, a, b, first).unwrap().unwrap();
            assert_eq!(movement.len(), 2);
            assert_eq!(
                (movement[0].owner_scheme, movement[0].amount),
                (0, quantity)
            );
            assert_eq!(
                (movement[1].owner_scheme, movement[1].amount),
                (4, -quantity)
            );
            assert!(split(signature, a, a, b, first).is_err());
            assert!(split(signature, prev, b, a, first).is_err());
            let mut changed = signature.to_vec();
            changed[1] ^= 1;
            assert!(split(&changed, prev, a, b, first).is_err());
            // Copying the template header and tags with different bytecode
            // does not qualify an unrelated covenant as a token.
            *changed.last_mut().unwrap() ^= 1;
            assert!(split(&changed, prev, a, b, first).unwrap().is_none());
        }
    }

    fn p2sh(script: &[u8]) -> Vec<u8> {
        let hash = blake2b_simd::Params::new().hash_length(32).hash(script);
        [&[0xaa, 0x20][..], hash.as_bytes(), &[0x87]].concat()
    }

    #[test]
    fn archive_state_requires_exact_script_and_commitment() {
        let script =
            bytes("aa20e93b1b958284696c1956fd2a510c07f7c8c7c0cc1cf90b98ba674b38f6e9da1087");
        let mut redeem = recognized(SWAP).unwrap().to_vec();
        let state = state_delta(&redeem, &script).unwrap();
        assert_eq!(state.amount, 6_166_124_916);
        assert_eq!(state.owner_scheme, 4);
        assert_eq!(state.class, [0; 32]);
        assert_eq!(
            state.owner.as_slice(),
            bytes("28e7758e6fc0e2054cceb7f87f9da44a53accfa0a1795c8075c80fb99c83aaad")
        );
        assert!(state_delta(SWAP, &p2sh(SWAP)).is_err());
        assert!(state_delta(&[], &[]).is_err());
        redeem[35..43].fill(0);
        assert!(state_delta(&redeem, &script).is_err());
        assert_eq!(state_delta(&redeem, &p2sh(&redeem)).unwrap().amount, 0);
        for index in [34, 42, 77, 79, 146] {
            redeem[index] ^= 0x80;
            assert!(state_delta(&redeem, &p2sh(&redeem)).is_err());
            redeem[index] ^= 0x80;
        }
    }

    fn push(out: &mut Vec<u8>, value: &[u8]) {
        out.push(77);
        out.extend((value.len() as u16).to_le_bytes());
        out.extend(value);
    }

    // Construct a 2 -> 1 transfer based on the pinned reference program.
    // No actual signatures are required for offline state decoding.
    fn merge(old: &[u8], other: &[u8], next: &[u8], witness: &[u8]) -> Result<Option<Vec<Delta>>> {
        let mut leader = Vec::new();
        let mut delegator = Vec::new();
        for field in stack(&next[STATE])? {
            if field == [4] {
                leader.push(0x54);
            } else {
                push(&mut leader, field);
            }
        }
        for field in [witness, TRANSFER, old] {
            push(&mut leader, field);
        }
        for field in [&[][..], DELEGATE, other] {
            push(&mut delegator, field);
        }
        decode(
            &[
                Input {
                    index: 1,
                    script: &p2sh(old),
                    signature: &leader,
                },
                Input {
                    index: 4,
                    script: &p2sh(other),
                    signature: &delegator,
                },
            ],
            &[Output {
                index: 3,
                script: &p2sh(next),
                authorizing_input: 1,
            }],
        )
    }

    #[test]
    fn unchanged_transfer_retains_both_verified_outpoints() {
        let old = recognized(SWAP).unwrap();
        let mut witness = Vec::new();
        for field in stack(&old[STATE]).unwrap() {
            push(&mut witness, field);
        }
        for data in [&[0][..], TRANSFER, old] {
            push(&mut witness, data);
        }
        let script = p2sh(old);
        let inputs = [Input {
            index: 0,
            script: &script,
            signature: &witness,
        }];
        let mut outputs = [Output {
            index: 0,
            script: &script,
            authorizing_input: 0,
        }];
        let result = decode_with_states(&inputs, &outputs).unwrap().unwrap();
        assert!(result.changes.is_empty());
        assert_eq!(result.proofs.len(), 2);
        assert_eq!(result.proofs[0], result.proofs[1]);
        assert_eq!(
            result.proofs[0].state.token().unwrap().amount,
            6_166_124_916
        );
        outputs[0].script = &[0; 35];
        assert!(decode_with_states(&inputs, &outputs).is_err());
    }

    #[test]
    fn merge_self_borrow_and_conservation() {
        let mut old = recognized(SWAP).unwrap().to_vec();
        old[35..43].copy_from_slice(&10i64.to_le_bytes());
        old[114..146].fill(2);
        let mut next = old.clone();
        next[35..43].copy_from_slice(&20i64.to_le_bytes());
        assert!(merge(&old, &old, &next, &[0]).unwrap().unwrap().is_empty());
        let mut other = old.clone();
        other[44..76].fill(0);
        assert!(merge(&old, &other, &next, &[1]).is_err()); // Borrow disabled.
        old[79] = 1;
        old[81] = 9;
        next[79] = 1;
        next[81] = 9;
        let result = merge(&old, &other, &next, &[1]).unwrap().unwrap();
        assert_eq!(
            result[0],
            Delta {
                owner: [0; 32],
                owner_scheme: 4,
                amount: -10,
                class: [2; 32]
            }
        );
        assert_eq!(result[1].amount, 10);
        old[81] = 10;
        next[81] = 10;
        assert!(merge(&old, &other, &next, &[1]).is_err()); // Strict threshold.
        next[35] = 21;
        assert!(merge(&old, &other, &next, &[0]).is_err());
        next[35] = 19;
        assert!(merge(&old, &other, &next, &[0]).is_err());
        next[35] = 20;
        other[114] ^= 1;
        assert!(merge(&old, &other, &next, &[0]).is_err());
        other[114] ^= 1;
        other[35..43].copy_from_slice(&i64::MAX.to_le_bytes());
        assert!(merge(&old, &other, &next, &[0]).is_err());
    }

    #[test]
    fn owner_and_borrow_paths() {
        let template = recognized(SWAP).unwrap();
        let mut old = State::read(template).unwrap();
        let mut next = State::read(template).unwrap();
        for (scheme, size) in [65, 97, 98, 1, 0].into_iter().enumerate() {
            old.scheme = scheme as u8;
            assert!(old.owner_witness(&vec![0; size]).is_ok());
            assert!(old.check_leader(&vec![0; size + 1], &next).is_ok());
            assert!(old.check_leader(&vec![0; size + 2], &next).is_err());
        }
        old.borrow = 2;
        next.borrow = 2;
        next.amount += 1;
        assert!(old.check_leader(&[1; 66], &next).is_ok());
        next.scheme = 0;
        assert!(old.check_leader(&[1; 66], &next).is_err());
        next.scheme = old.scheme;
        old.borrow = 3;
        next.borrow = 3;
        assert!(old.check_leader(&[1; 130], &next).is_err());
        next.guard = [1; 32];
        assert!(old.check_leader(&[1; 130], &next).is_ok());
        assert!(old.check_leader(&[1; 129], &next).is_err());
    }

    #[test]
    fn bounded_push_parsing() {
        for bad in [
            &[76][..],
            &[77, 1],
            &[78, 255, 255, 255, 255],
            &[3, 1, 2],
            &[97],
            &[0; 10],
        ] {
            assert!(stack(bad).is_err());
        }
        assert_eq!(stack(&[81, 84, 96]).unwrap(), [&[1], &[4], &[16]]);
    }
}
