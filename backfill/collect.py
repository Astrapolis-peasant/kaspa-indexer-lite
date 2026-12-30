"""Collect small, replayable KIP-20 pages. No database access."""
import argparse
import fcntl
import json
import os
import time
from pathlib import Path

from archive import archive_pages
from node import node_pages, node_tip


def save(path, value):
    tmp = path.with_suffix('.tmp')
    with tmp.open('w') as f:
        json.dump(value, f, separators=(',', ':'))
        f.flush()
        os.fsync(f.fileno())
    tmp.replace(path)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('source', choices=['node', 'archive'])
    p.add_argument('directory', type=Path, help='dedicated local spool, reused to resume')
    p.add_argument('--end-daa', type=int, required=True, help='inclusive cutoff')
    p.add_argument('--node', default='ws://127.0.0.1:18110')
    p.add_argument('--after-hash', help='exclusive starting hash, defaults to pruning point')
    p.add_argument('--after-daa', type=int, help='DAA of starting hash, or first archive DAA')
    p.add_argument('--events-base', help='KasCov-compatible history endpoint')
    p.add_argument('--rest-base', help='Kaspa transaction search endpoint')
    p.add_argument('--delay', type=float, help='minimum pause in seconds between requests')
    p.add_argument('--page-size', type=int, default=250)
    p.add_argument('--max-pages', type=int, help='bound this invocation for a smoke test')
    a = p.parse_args()
    if a.end_daa < 0 or (a.max_pages is not None and a.max_pages < 1):
        p.error('expected a nonnegative cutoff and a positive page limit')
    if a.source == 'archive' and (not a.rest_base or not a.events_base or a.after_hash):
        p.error('archive needs --events-base and --rest-base, without --after-hash')
    if a.source == 'node' and bool(a.after_hash) != (a.after_daa is not None):
        p.error('specify both --after-hash and --after-daa or neither')
    a.directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock = (a.directory / '.lock').open('a')
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    manifest = a.directory / 'source.json'
    identity = dict(source=a.source, network='mainnet', end_daa=a.end_daa,
                    after_hash=a.after_hash, after_daa=a.after_daa,
                    node=a.node, events=a.events_base, rest=a.rest_base)
    if manifest.exists():
        existing = json.loads(manifest.read_text())
        if existing['request'] != identity:
            p.error('different replay parameters, use the original values or a new directory')
        start = existing['start']
    else:
        if any(a.directory.glob('page-*.json')):
            p.error('missing source metadata for existing pages')
        if a.source == 'node':
            pp, daa, tip = node_tip(a.node)
            start = dict(hash=a.after_hash or pp, daa=daa if a.after_daa is None else a.after_daa)
            if not 0 <= start['daa'] < a.end_daa <= tip:
                p.error('expected start < end <= node tip')
        else:
            start = dict(after_daa=474165565 if a.after_daa is None else a.after_daa, after_seq=0)
            if not 0 <= start['after_daa'] <= a.end_daa:
                p.error('expected first archive DAA <= cutoff')
        save(manifest, dict(request=identity, start=start))
    cursor = start
    completed = sorted(a.directory.glob('page-*.json'))
    for n, path in enumerate(completed):
        last = json.loads(path.read_text())
        if path.name != f'page-{n:08d}.json' or last['start'] != cursor:
            raise ValueError(f'broken page sequence at {path}')
        cursor = last['next']
    if cursor.get('done') or cursor.get('after_daa', 0) > a.end_daa:
        print('already collected through', a.end_daa)
        return
    if a.source == 'node':
        pages = node_pages(a.node, cursor, a.end_daa, 0.05 if a.delay is None else a.delay)
    else:
        pages = archive_pages(a.events_base, a.rest_base, cursor, a.end_daa, a.page_size,
                              1.0 if a.delay is None else a.delay)
    t0 = time.monotonic()
    total = 0
    for i, (records, next_cursor) in enumerate(pages, 1):
        n = i + len(completed) - 1
        save(a.directory / f'page-{n:08d}.json',
             dict(start=cursor, next=next_cursor, transactions=records))
        cursor = next_cursor
        total += len(records)
        print(f'page={n} rows={len(records)} collected={total} elapsed={time.monotonic()-t0:.1f}s',
              cursor, flush=True)
        if i == a.max_pages:
            break


if __name__ == '__main__':
    main()
