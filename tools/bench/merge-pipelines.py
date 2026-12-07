# Merges the pipeline lists of the cache folders given, in turn, into OUT: each entry once,
# where first listed (tools/bench/collect-pipelines.sh). Optional `--first-run NAME:CACHE` args
# write OUT/first-run.txt with each named ruleset's indices in the merged lists.
#
#   python3 -I tools/bench/merge-pipelines.py OUT [--first-run NAME:CACHE ...] CACHE...
#
# pipelines.bin holds 8-word keys; specialized-pipelines.bin a mark, then entries of 8 + 84
# words (melee_gpu::Renderer::specialized_key_format).
import os, sys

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
    b = open(os.path.join(folder, name), 'rb').read()
    mark = b[:head] if head else b''
    b = b[head:]
    assert len(b) % size == 0, folder
    return mark, [b[j:j + size] for j in range(0, len(b), size)]

def merge(name, head, size):
    seen, entries, mark = set(), [], None
    for f in folders:
        m, items = read_entries(f, name, head, size)
        if head:
            if mark is None:
                mark = m
            assert m == mark, f
        for e in items:
            if e not in seen:
                seen.add(e)
                entries.append(e)
    open(os.path.join(out, name), 'wb').write((mark or b'') + b''.join(entries))
    print(f'{name}: {len(entries)} entries')
    return {e: idx for idx, e in enumerate(entries)}

uber_idx = merge('pipelines.bin', 0, 32)
spec_idx = merge('specialized-pipelines.bin', 4, 4 * (8 + 84))

if first_runs:
    lines = ["# Shipped list indices for each ruleset's idle power-on (tools/bench/collect-pipelines.sh)."]
    for name, folder in first_runs:
        _, items = read_entries(folder, 'specialized-pipelines.bin', 4, 4 * (8 + 84))
        idxs = [str(spec_idx[e]) for e in items if e in spec_idx]
        lines.append(f"{name} {' '.join(idxs)}")
    for name, folder in first_runs:
        _, items = read_entries(folder, 'pipelines.bin', 0, 32)
        idxs = [str(uber_idx[e]) for e in items if e in uber_idx]
        lines.append(f"{name}_uber {' '.join(idxs)}")
    open(os.path.join(out, 'first-run.txt'), 'w', encoding='utf-8').write('\n'.join(lines) + '\n')
    print(f'first-run.txt: {len(first_runs)} rulesets')
