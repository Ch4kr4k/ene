"""Strict raw contract and negative probes independent of the training files."""
import json
import math
import struct
from copy import deepcopy
from pathlib import Path

from generate import CLASSES, FIELDS, NAMES, SCHEMA, teacher, vector

ROOT = Path(__file__).resolve().parent.parent


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def check_features(raw):
    require(set(raw) == set(NAMES), 'feature set')
    for name, cap, _ in FIELDS:
        v = raw[name]
        if name == 'remaining_quota' and v is None:
            continue
        require(type(v) in (float, int) and math.isfinite(v) and v >= 0, name)
        require(v <= 1 if cap == 1 else type(v) is int, name)
    window = min(16, raw['tool_calls'])
    require(raw['compilation_failures'] <= raw['verification_failures'] <= window, 'failures')
    require(raw['repeated_calls'] <= max(0, window - 1), 'repeats')
    require(raw['active_workers'] <= 3, 'workers')
    require(raw['files_touched'] <= raw['tool_calls'], 'synthetic single-path edits')
    if not window:
        require(raw['progress_rate'] == raw['error_recurrence'] == 0, 'empty window')


def check_model(model):
    require(model.get('version') == SCHEMA['version'] and model.get('classes') == CLASSES
            and model.get('shadow_only') is True, 'metadata')
    for i, (inputs, outputs) in enumerate([(16, 32), (32, 16), (16, 3)], 1):
        w, b = model.get(f'w{i}'), model.get(f'b{i}')
        require(isinstance(w, list) and isinstance(b, list) and len(w) == len(b) == outputs,
                'layer shape')
        require(all(isinstance(row, list) and len(row) == inputs for row in w), 'weight row')
        require(all(type(x) in (int, float) and abs(x) <= 3.4028234663852886e38
                    for row in [*w, b] for x in row), 'finite FP32')


def load_model():
    model = json.loads((ROOT / 'reference/weights.json').read_text())
    check_model(model)
    return model


def reject_invalid(cases, features):
    originals = dict(features=features, schema=SCHEMA, weights=load_model())
    for target, operation, key in cases:
        obj = deepcopy(originals[target])
        if operation == 'drop':
            del obj[key]
        elif operation == 'short':
            obj[key][0].pop()
        elif operation == 'nan' and target == 'weights':
            obj[key][0] = math.nan
        else:
            obj[key] = dict(unknown='future', nan=math.nan, negative=-1, null=None,
                            fraction=1.1, extra='leak', boolean=True, enable=False)[operation]
        try:
            if target == 'schema':
                require(obj == SCHEMA, 'unsupported schema')
            elif target == 'weights':
                check_model(obj)
            else:
                check_features(obj)
        except ValueError:
            continue
        raise ValueError(f'invalid case accepted: {target} {operation} {key}')


def validate_rows(path, groups, vectors, families):
    previous = None
    for index, line in enumerate(path.read_text().splitlines()):
        row = json.loads(line)
        require(set(row) == {'task_id', 'scenario', 'step', 'features', 'teacher_scores', 'label'},
                'row keys')
        task, f = row['task_id'], row['features']
        check_features(f)
        require(row['step'] == index % 4 and row['scenario'] in families, task)
        require(teacher(f) == (row['teacher_scores'], row['label']), task)
        packed = struct.pack('<16f', *vector(f))
        require(packed not in vectors, f'duplicate FP32 vector: {task}')
        vectors.add(packed)
        if not row['step']:
            require(task not in groups and not f['tool_calls'] and not f['active_workers'], task)
            groups.add(task)
        else:
            old = previous['features']
            require((task, row['scenario']) == (previous['task_id'], previous['scenario']), task)
            require(all(f[k] >= old[k] for k in ('tool_calls', 'tokens_consumed', 'files_touched',
                                                  'execution_seconds', 'compactions')), task)
            require(f['dependency_depth'] <= old['dependency_depth']
                    and f['estimated_complexity'] == old['estimated_complexity'], task)
            q = f['remaining_quota']
            require((q is None) == (old['remaining_quota'] is None), task)
            if q is not None:
                spent = round((old['remaining_quota'] - q) * 360000)
                require(spent == f['tokens_consumed'] - old['tokens_consumed'], task)
        if f['remaining_quota'] is None:
            require(not f['active_workers'], task)
        else:
            require(round(f['remaining_quota'] * 360000) >= 1024 * f['active_workers'], task)
        previous = row
    require(previous and previous['step'] == 3, 'incomplete group')
