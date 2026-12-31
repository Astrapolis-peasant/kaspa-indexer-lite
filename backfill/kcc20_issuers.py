"""Reverify issuer evidence against an accepted local KCC-20 snapshot offline."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
from kcc20_states import load, pushes, p2sh, templates, raw_states, encode

LAYOUTS = {
    1473: (133, (32,)*3, '928235f6f3a4c827b93d1a6d0c33ad809e00d1b6a5c7010b502514c5f984590b'),
    8499: (284, (8,)*7+(1,32,32,32,8,8,1,32,32), 'd6e7f52db3fce995d8b33d2b028912671497851a5a73f63b19ccd1b2005a781d'),
}


def check(ok, message):
    if not ok:
        raise ValueError(message)


def number(data):
    return int.from_bytes(data, 'little')


def successor(code, args):
    end, widths, fingerprint = LAYOUTS[len(code)]
    check(hashlib.sha256(code[:34] + code[end:]).hexdigest() == fingerprint,
          'issuer body is not recognized')
    fields = list(pushes(code[34:end]))
    check(tuple(map(len, fields)) == widths, 'invalid issuer field widths')
    tag = args[-2].hex()
    check(args[-1] == code, 'witness mismatch')
    if len(code) == 1473:
        check((tag,len(args)) == ('e3505180',10), 'unsupported bridge call')
        return code
    # The mint allowance replenishes up to the cap. Only the selected
    # mint lane advances. These are issuer controls, never holder balances.
    if (tag,len(args)) == ('d6ab264c',16):
        lane, seq, elapsed = map(number,args[:3])
        n, rem = divmod(len(args[3]),8)
        check(lane in (1,2) and n and not rem and seq == number(fields[3+lane]),
              'invalid mint input')
        total = sum(number(args[3][j:j+8]) for j in range(0,len(args[3]),8))
        remaining, allowance, cap, rate = map(number,fields[:4])
        fields[0] = (remaining - total).to_bytes(8,'little')
        fields[1] = (min(cap, allowance + rate * elapsed) - total).to_bytes(8,'little')
        fields[3+lane] = (seq + n).to_bytes(8,'little')
    else:
        pause = (tag,len(args)) == ('350b1149',3)
        resume = (tag,len(args)) == ('71c1f960',8) and args[:3] == [b'\x01',b'',b'']
        check(pause or resume, 'unsupported issuer update')
        fields[6] = (number(fields[6]) + 1).to_bytes(8,'little')
        fields[7] = bytes([int(pause)])
    return code[:34] + b''.join(bytes([len(f)])+f for f in fields) + code[end:]


def recover(root, output):
    records = {}
    for line in (root/'import/issuance.tsv').read_text().splitlines():
        tx, cid, tag, raw = line.split('\t')
        check((tx,cid) not in records, 'duplicate issuance record')
        records[tx,cid] = tag,bytes.fromhex(raw)
    raw_txs = {t['transaction_id']:t for path in (root/'raw').glob('*.json.gz') for t in load(path)}
    verified = {}
    programs = templates()
    txids = {tx for tx,_ in records}
    with gzip.open(root/'candidates.tsv.gz','rt') as snapshot:
        for line in snapshot:
            tx, accepting, _, inputs, outputs = line.rstrip('\n').split('\t')
            if tx not in txids:
                continue
            raw = raw_txs[tx]
            check(raw['accepting_block_hash'] == accepting, 'acceptance changed')
            ins, outs = json.loads(inputs), json.loads(outputs)
            for i in raw['inputs']:
                cid = i.get('covenant_id')
                if (tx,cid) not in records:
                    continue
                tag,code = records.pop((tx,cid))
                args = list(pushes(bytes.fromhex(i['signature_script'])))
                check(args[-2].hex()==tag, 'incorrect dispatch')
                spent = [x for x in ins if x[1]==cid]
                check(spent == [[i['index'],cid,p2sh(code),i['previous_outpoint_hash'],
                                 int(i['previous_outpoint_index'])]], 'spent output mismatch')
                made = [x for x in outs if x[1]==cid]
                next_code = successor(code,args)
                lock = p2sh(next_code)
                check(made and made[0][2:] == [lock,i['index']], 'mismatched issuer successor')
                # Each remaining output must be the committed fungible
                # token state supplied by this exact issuance call.
                actual = []
                for key, fields, _ in raw_states({'inputs':[i]},programs):
                    if fields:
                        program = programs[key]
                        actual.append(p2sh(program[:34]+encode(fields)+program[146:]))
                check([x[2:] for x in made[1:]] == [[s,i['index']] for s in actual],
                      'incorrect token states')
                verified[p2sh(code)] = code
                verified[lock] = next_code
    check(not records and verified, 'incomplete local evidence')
    with output.open('w') as out:
        for lock,code in sorted(verified.items()):
            print(lock,code.hex(),sep='\t',file=out)
    print(f'Verified {len(txids)} issuance transactions and {len(verified)} distinct issuer scripts.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root',type=Path)
    parser.add_argument('output',type=Path)
    args = parser.parse_args()
    recover(args.root,args.output)
