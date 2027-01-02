"""Score the frozen shadow on development data only. Never load candidate test here."""
import json
import math
import random
import struct
from collections import defaultdict
from pathlib import Path

from generate import CLASSES, save, teacher, vector
from .checks import ROOT, load_model, require

HERE = Path(__file__).resolve().parent
FLOAT = struct.Struct('<f')


def fp32(x):
    return FLOAT.unpack(FLOAT.pack(x))[0]


def predict(model, raw):
    x = list(map(fp32, vector(raw)))
    layer = x
    for i in range(1, 4):
        outputs = []
        for weights, bias in zip(model[f'w{i}'], model[f'b{i}'], strict=True):
            value = 0.
            for u, v in zip(weights, layer, strict=True):
                value = fp32(value + fp32(u * v))
            value = fp32(value + bias)
            outputs.append(max(0., value) if i < 3 else value)
        layer = outputs
    ex = [fp32(math.exp(fp32(z - max(layer)))) for z in layer]
    probs = [fp32(v / fp32(sum(ex))) for v in ex]
    return dict(features=raw, x=x, logits=layer, softmax=probs,
                predicted=CLASSES[layer.index(max(layer))], teacher=teacher(raw)[1],
                teacher_scores=teacher(raw)[0])


def metrics(results, bootstrap=False):
    matrix = [[0] * 3 for _ in CLASSES]
    errors = defaultdict(int)
    for task, true, pred in results:
        matrix[true][pred] += 1
        errors[task] += int(true != pred)
    n = len(results)
    misses = sum(errors.values())
    higher = sum(t < p for _, t, p in results)
    f1 = [2 * row[i] / max(1, sum(row) + sum(r[i] for r in matrix))
          for i, row in enumerate(matrix)]
    report = dict(tasks=len(errors), rows=n, confusion_true_rows=matrix,
                  agreement=round(1 - misses / n, 6), macro_f1=round(sum(f1) / 3, 6),
                  disagreements=misses, disagreement_rate=round(misses / n, 6),
                  false_escalations=higher, tasks_with_errors=sum(x > 0 for x in errors.values()))
    if bootstrap:
        rng = random.Random(63058)
        values = list(errors.values())
        trials = sorted(1 - sum(rng.choices(values, k=len(values))) / n for _ in range(2000))
        report['task_bootstrap_agreement_95'] = [round(trials[i], 6) for i in [49, 1949]]
    return report


def compare(rows, predictions, bootstrap):
    policies = {}
    for policy, labels in [('rules', [teacher(r['features'])[1] for r in rows]),
                           ('direct_only', ['direct'] * len(rows)),
                           ('v1_shadow', [p['predicted'] for p in predictions])]:
        by_family = defaultdict(list)
        for row, label in zip(rows, labels, strict=True):
            by_family[row['scenario']].append((row['task_id'], CLASSES.index(row['label']),
                                               CLASSES.index(label)))
        policies[policy] = dict(overall=metrics([v for vs in by_family.values() for v in vs],
                                               bootstrap),
                                scenarios={k: metrics(v, bootstrap) for k, v in by_family.items()})
    return policies


def read(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def audit(rows):
    features = [row['features'] for row in rows]
    return dict(rows=len(rows), unknown_quota=sum(f['remaining_quota'] is None for f in features),
                zero_quota=sum(f['remaining_quota'] == 0 for f in features),
                active_unknown_or_zero=sum(bool(f['active_workers']) and not f['remaining_quota']
                                           for f in features),
                token_increases_after_zero=sum(
                    b['step'] > 0 and a['features']['remaining_quota'] == 0
                    and b['features']['tokens_consumed'] > a['features']['tokens_consumed']
                    for a, b in zip(rows, rows[1:])),
                full_or_near_context=sum(f['context_utilization'] >= .99 for f in features),
                workers_observed=sum(bool(f['active_workers']) for f in features))


def report(out):
    model = load_model()
    for case in json.loads((ROOT / 'reference/golden.json').read_text()):
        prediction = predict(model, case['features'])
        for field, tol in [('x', 1e-6), ('logits', 1e-4), ('softmax', 1e-5)]:
            require(all(abs(a-b) <= tol for a, b in zip(prediction[field], case[field], strict=True)),
                    field)
        require(prediction['predicted'] == case['predicted'], 'prediction')
    result = dict(scope='synthetic imitation only', classes=CLASSES, trained_candidate=None,
                  measured_utility=None, v1_validation_audit=audit(read(ROOT / 'data/validation.jsonl')))
    out.mkdir(exist_ok=False)
    for split in ['validation', 'challenge']:
        rows = read(HERE / 'data' / (split + '.jsonl'))
        preds = [predict(model, r['features']) for r in rows]
        if split == 'challenge':
            save(out / 'golden.json', preds)
        else:
            result['v2_validation_audit'] = audit(rows)
        result[split] = compare(rows, preds, split == 'validation')
    save(out / 'metrics.json', result)


if __name__ == '__main__':
    import sys
    report(Path(sys.argv[1]))
