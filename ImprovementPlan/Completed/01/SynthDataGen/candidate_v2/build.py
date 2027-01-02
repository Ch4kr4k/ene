"""Build and independently regenerate the data-only release from the bundle root."""
import argparse
import hashlib
import json
import random
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory

from generate import CLASSES, PROFILES, SCHEMA, save, teacher
from .checks import ROOT, check_features, reject_invalid, require, validate_rows
from .fixtures import INVALID, challenges
from .simulator import HELD_OUT, RESERVE, SLOTS, trajectory

SEED = 63057
DEV = tuple(name for name in PROFILES if name not in HELD_OUT)
SPLITS = {'train': (DEV, 210), 'validation': (DEV, 45), 'test': (HELD_OUT, 225)}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def record(task, family, step, features):
    scores, label = teacher(features)
    return dict(task_id=task, scenario=family, step=step, features=features,
                teacher_scores=scores, label=label)


def write_rows(path, rows):
    counts = Counter()
    groups = set()
    with path.open('x', encoding='utf-8', newline='\n') as out:
        for row in rows:
            out.write(json.dumps(row, separators=(',', ':'), allow_nan=False) + '\n')
            counts[row['label']] += 1
            groups.add(row['task_id'])
    return dict(tasks=len(groups), rows=sum(counts.values()), labels=dict(counts),
                sha256=digest(path))


def samples(split, families, count):
    for family in families:
        for i in range(count):
            task = f'v2-{family}-{split}-{i:03}'
            rng = random.Random(f'{SEED}/{task}')
            for step, features in enumerate(trajectory(rng, family)):
                yield record(task, family, step, features)


def branch(f, needed):
    """Dry-run the same numeric fixture in isolated copies, one per strategy."""
    state = f.copy()
    reasons = []
    if needed:
        if state['independent_subtasks'] < needed:
            reasons.append('insufficient_ready_work')
        if state['active_workers'] + needed > SLOTS:
            reasons.append('worker_limit')
        q = state['remaining_quota']
        if q is None:
            reasons.append('unknown_quota')
        elif round(q * 360000) < RESERVE * (state['active_workers'] + needed):
            reasons.append('insufficient_quota')
        if state['context_utilization'] >= .99:
            reasons.append('context_reserve')
    if reasons:
        return dict(denied=reasons)
    state['active_workers'] += needed
    state['independent_subtasks'] -= needed
    return dict(denied=[], workers_after=state['active_workers'],
                ready_after=state['independent_subtasks'],
                reserved_tokens=state['active_workers'] * RESERVE)


def probes():
    for family, cases in challenges():
        for step, f in enumerate(cases):
            check_features(f)
            yield record('probe-' + family, family, step, f)


def build(out):
    out.mkdir(parents=True, exist_ok=False)
    save(out / 'schema.json', SCHEMA)
    summary = dict(release='ene.synthetic.v2', schema=SCHEMA['version'], seed=SEED,
                   source='synthetic only', teacher='frozen generate.py::teacher',
                   shadow_only=True, held_out=list(HELD_OUT), splits={})
    for name, (families, count) in SPLITS.items():
        info = write_rows(out / (name + '.jsonl'), samples(name, families, count))
        summary['splits'][name] = dict(info, families=list(families), tasks_per_family=count)
    rows = list(probes())
    summary['challenge'] = write_rows(out / 'challenge.jsonl', rows)
    save(out / 'invalid.json', INVALID)
    save(out / 'admission.json', [
        dict(decision_id=f"{row['task_id']}/{row['step']}",
             branches={c: branch(row['features'], i) for i, c in enumerate(CLASSES)},
             selected_action=None, verification=None, additional_tokens=None,
             latency_ms=None, retries=None) for row in rows])
    summary['checksums'] = {p.name: digest(p) for p in sorted(out.iterdir())}
    save(out / 'manifest.json', summary)


def validate(out):
    with TemporaryDirectory() as tmp:
        fresh = Path(tmp) / 'fresh'
        build(fresh)
        require({p.name for p in fresh.iterdir()} == {p.name for p in out.iterdir()}, 'file set')
        for p in fresh.iterdir():
            require(p.read_bytes() == (out / p.name).read_bytes(), p.name)
    require((out / 'schema.json').read_bytes() == (ROOT / 'data/schema.json').read_bytes(),
            'schema changed')
    groups, vectors = set(), set()
    require(set(HELD_OUT).isdisjoint(DEV), 'family leakage')
    for name, (families, count) in SPLITS.items():
        before = len(groups)
        validate_rows(out / (name + '.jsonl'), groups, vectors, families)
        require(len(groups) - before == count * len(families), name)
    invalid = json.loads((out / 'invalid.json').read_text())
    rows = list(probes())
    reject_invalid(invalid, rows[0]['features'])
    print(f'Byte-identical regeneration. {len(groups)} groups, {len(vectors)} unique FP32 inputs, '
          f'{len(rows)} probes, {len(invalid)} invalid mutations rejected.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['build', 'validate'])
    parser.add_argument('directory', type=Path)
    args = parser.parse_args()
    if args.action == 'build':
        build(args.directory)
    validate(args.directory)
