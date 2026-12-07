# Merges the pipeline lists of the cache folders given, in turn, into OUT: each entry once,
# where first listed (tools/bench/collect-pipelines.sh). Optional `--first-run NAME:CACHE` args
# write OUT/first-run.txt with each named ruleset's indices in the merged lists.
#
#   python3 -I tools/bench/merge-pipelines.py OUT [--first-run NAME:CACHE ...] CACHE...
#
# pipelines.bin holds 8-word keys; specialized-pipelines.bin a mark, then entries of 8 + UID_WORDS
# words (melee_gpu::Renderer::specialized_key_format; checked against tev::UID_WORDS by cargo test).
import os, sys

UBER_ENTRY_BYTES = 4 * 8
UID_WORDS = 78
SPEC_ENTRY_BYTES = 4 * (8 + UID_WORDS)

out = sys.argv[1]
first_runs, folders = [], []
i = 2
while i < len(sys.argv):
    if sys.argv[i] == '--first-run':
        name, folder = sys.argv[i + 1].split(':', 1)
        first_runs.append((name, folder))
        i += 2
    else:
        folders.append(sys.argv[i])
        i += 1
if not folders:
    sys.exit("merge-pipelines.py: at least one input cache folder is required")

def read_entries(folder, name, head, size):
    path = os.path.join(folder, name)
    with open(path, 'rb') as f:
        b = f.read()
    if len(b) < head:
        sys.exit(f"merge-pipelines.py: {path} is shorter than its {head}-byte header ({len(b)} bytes)")
    mark = b[:head] if head else b''
    b = b[head:]
    if len(b) % size != 0:
        sys.exit(f"merge-pipelines.py: {path} payload length {len(b)} is not a multiple of {size}")
    return mark, [b[j:j + size] for j in range(0, len(b), size)]

def merge(name, head, size):
    seen, entries, mark = set(), [], None
    for f in folders:
        m, items = read_entries(f, name, head, size)
        if head:
            if mark is None:
                mark = m
            elif m != mark:
                sys.exit(f"merge-pipelines.py: {os.path.join(f, name)} header {m!r} does not match {mark!r}")
        for e in items:
            if e not in seen:
                seen.add(e)
                entries.append(e)
    data = (mark or b'') + b''.join(entries)
    return data, {e: idx for idx, e in enumerate(entries)}, len(entries), mark

def write_atomic(path, data):
    tmp = f"{path}.{os.getpid()}.tmp"
    try:
        with open(tmp, 'wb') as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    except BaseException:
        try:
            os.remove(tmp)
        except OSError:
            pass
        raise

uber_bytes, uber_idx, uber_n, _ = merge('pipelines.bin', 0, UBER_ENTRY_BYTES)
spec_bytes, spec_idx, spec_n, spec_mark = merge('specialized-pipelines.bin', 4, SPEC_ENTRY_BYTES)

first_run_bytes = None
if first_runs:
    lines = ["# Shipped list indices for each ruleset's idle power-on (tools/bench/collect-pipelines.sh)."]
    for name, folder in first_runs:
        m, items = read_entries(folder, 'specialized-pipelines.bin', 4, SPEC_ENTRY_BYTES)
        if m != spec_mark:
            sys.exit(f"merge-pipelines.py: --first-run {name} specialized header {m!r} does not match {spec_mark!r}")
        idxs = []
        for e in items:
            if e not in spec_idx:
                sys.exit(f"merge-pipelines.py: --first-run {name} specialized entry missing from merged list")
            idxs.append(str(spec_idx[e]))
        lines.append(f"{name} {' '.join(idxs)}")
    for name, folder in first_runs:
        _, items = read_entries(folder, 'pipelines.bin', 0, UBER_ENTRY_BYTES)
        idxs = []
        for e in items:
            if e not in uber_idx:
                sys.exit(f"merge-pipelines.py: --first-run {name} uber entry missing from merged list")
            idxs.append(str(uber_idx[e]))
        lines.append(f"{name}_uber {' '.join(idxs)}")
    first_run_bytes = ('\n'.join(lines) + '\n').encode('utf-8')

write_atomic(os.path.join(out, 'pipelines.bin'), uber_bytes)
print(f'pipelines.bin: {uber_n} entries')
write_atomic(os.path.join(out, 'specialized-pipelines.bin'), spec_bytes)
print(f'specialized-pipelines.bin: {spec_n} entries')
if first_run_bytes is not None:
    write_atomic(os.path.join(out, 'first-run.txt'), first_run_bytes)
    print(f'first-run.txt: {len(first_runs)} rulesets')
