"""Export candidate outpoints or turn a fixed snapshot into a transfer manifest."""
import argparse
import gzip
import json
from pathlib import Path
import re
import subprocess


SQL = """
SET jit = off;
SET enable_seqscan = off;
COPY (
    SELECT encode(t.transaction_id,'hex'), encode(t.accepted_by,'hex'), t.block_time,
      (SELECT json_agg(json_build_array(i.index,encode(i.covenant_id,'hex'),
         encode(i.previous_outpoint_script,'hex'),encode(i.previous_outpoint_hash,'hex'),
         i.previous_outpoint_index)) FROM unnest(t.inputs) i WHERE i.covenant_id IS NOT NULL),
      (SELECT json_agg(json_build_array(o.index,encode(o.covenant_id,'hex'),
         encode(o.script_public_key,'hex'),o.authorizing_input))
         FROM unnest(t.outputs) o WHERE o.covenant_id IS NOT NULL)
    FROM public.transactions t
    WHERE t.accepted_by IS NOT NULL
      AND public.covenant_ids(t.inputs,t.outputs)<>'{}'::bytea[]
      AND public.covenant_ids(t.inputs,t.outputs) && ARRAY(SELECT decode(id,'hex') FROM wanted)
) TO STDOUT;
"""


def snapshot(ids, target):
    if not ids or not all(re.fullmatch('[a-f0-9]{64}', i) for i in ids):
        raise ValueError("invalid token IDs")
    sql = ("CREATE TEMP TABLE wanted(id text PRIMARY KEY);\nCOPY wanted FROM STDIN;\n"
           + "\n".join(sorted(ids)) + "\n\\.\n" + SQL)
    tmp = target.with_suffix(".part")
    with subprocess.Popen(["psql", "-XqAt", "-v", "ON_ERROR_STOP=1"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        process.stdin.write(sql.encode())
        process.stdin.close()
        with gzip.open(tmp, "wb", compresslevel=3) as output:
            for line in process.stdout:
                output.write(line)
        if process.wait():
            raise RuntimeError("failed to export snapshot")
    tmp.replace(target)


def manifest(ids, path, output):
    rows = []
    with gzip.open(path, "rt") as f:
        for line in f:
            tx, block, _, inputs, outputs = line.rstrip("\n").split("\t")
            groups = [{i[1] for i in json.loads(data)} if data != r"\N" else set()
                      for data in (inputs, outputs)]
            for cid in ids.intersection(*groups):
                rows.append((tx, block, cid))
    if not rows:
        raise ValueError("empty snapshot")
    output.write_text("".join("\t".join(row)+"\n" for row in sorted(rows)))
    print(len(rows), "continuing transaction/token pairs", len({r[2] for r in rows}), "token IDs")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ids", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--reuse-snapshot", action="store_true")
    args = parser.parse_args()
    tokens = set(args.ids.read_text().split())
    args.directory.mkdir(parents=True, exist_ok=True)
    source = args.directory / "candidates.tsv.gz"
    if not args.reuse_snapshot:
        snapshot(tokens, source)
    manifest(tokens, source, args.directory / "manifest.tsv")
