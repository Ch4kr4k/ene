//! Standalone fixture check only. No Ene runtime linkage or model activation.
use serde_json::Value;

const CLASSES: [&str; 3] = ["direct", "coordinated", "orchestrated"];

#[test]
fn frozen_reference() {
    verify(include_str!("../../../reference/golden.json"), 6);
}

#[test]
fn boundary_probes() {
    verify(include_str!("../../evidence/golden.json"), 21);
}

fn argmax(values: &[f64]) -> usize {
    (1..values.len()).fold(0, |best, i| if values[i] > values[best] { i } else { best })
}

fn teacher(x: [f64; 16]) -> [f64; 3] {
    let [ctx, files, width, calls, rep, build, err, tokens, q, workers, depth, secs, progress, comp, fail, cx] =
        x;
    let pressure = 0.45 * rep + 0.18 * err + 0.17 * fail + 0.10 * build + 0.10 * ctx;
    let load = 0.6 * cx + 0.15 * files + 0.10 * calls + 0.05 * secs + 0.05 * tokens + 0.05 * comp;
    let cost = if q < 0.0 { 0.0 } else { (0.40 - q).max(0.0) };
    let d = 0.70 + 0.20 * progress - 0.35 * load - 0.32 * pressure;
    let c = if width == 0.0 {
        -1.0
    } else {
        0.18 + 0.46 * load + 0.46 * pressure + 0.12 * (width * 8.0).min(1.0)
            - 0.47 * cost
            - 0.08 * depth
            + 0.06 * workers
    };
    let o = if width < 0.25 {
        -1.0
    } else {
        -0.08 + 0.66 * load + 0.92 * width + 0.16 * pressure - 0.38 * depth - 1.08 * cost
            + 0.08 * workers
    };
    [d, c, o].map(|v| format!("{v:.6}").parse().unwrap())
}

fn compare(actual: &[f32], expected: &Value, tolerance: f64) -> f64 {
    let values = expected.as_array().unwrap();
    assert_eq!(actual.len(), values.len());
    actual
        .iter()
        .zip(values)
        .map(|(&a, b)| {
            let delta = (f64::from(a) - b.as_f64().unwrap()).abs();
            assert!(delta <= tolerance, "{a} vs {b}");
            delta
        })
        .fold(0.0, f64::max)
}

fn verify(json: &str, count: usize) {
    let cases: Vec<Value> = serde_json::from_str(json).unwrap();
    let schema: Value = serde_json::from_str(include_str!("../../../data/schema.json")).unwrap();
    let model: Value =
        serde_json::from_str(include_str!("../../../reference/weights.json")).unwrap();
    assert_eq!(cases.len(), count);
    assert_eq!(model["shadow_only"], true);
    assert_eq!(model["version"], "ene.strategy.v1");
    assert_eq!(model["version"], schema["version"]);
    assert_eq!(model["classes"], serde_json::json!(CLASSES));
    let mut worst = [0.0_f64; 3];
    for case in cases {
        let mut x = [0.0; 16];
        for field in schema["fields"].as_array().unwrap() {
            let name = field["name"].as_str().unwrap();
            let raw = case["features"].get(name).unwrap();
            x[field["index"].as_u64().unwrap() as usize] = if raw.is_null() {
                assert_eq!(name, "remaining_quota");
                -1.0
            } else {
                (raw.as_f64().unwrap() / field["cap"].as_f64().unwrap()).min(1.0)
            };
        }
        let scores = teacher(x);
        assert_eq!(case["teacher"], CLASSES[argmax(&scores)]);
        if let Some(expected) = case.get("teacher_scores") {
            assert_eq!(serde_json::json!(scores), *expected);
        }
        let mut layer = x.map(|v| v as f32).to_vec();
        worst[0] = worst[0].max(compare(&layer, &case["x"], 1e-6));
        for (i, size) in [(1, 32), (2, 16), (3, 3)] {
            let w = model[format!("w{i}")].as_array().unwrap();
            let b = model[format!("b{i}")].as_array().unwrap();
            assert_eq!((w.len(), b.len()), (size, size));
            layer = w
                .iter()
                .zip(b)
                .map(|(row, bias)| {
                    let row = row.as_array().unwrap();
                    assert_eq!(row.len(), layer.len());
                    let sum = row
                        .iter()
                        .zip(&layer)
                        .map(|(a, v)| a.as_f64().unwrap() as f32 * v)
                        .sum::<f32>()
                        + bias.as_f64().unwrap() as f32;
                    if i < 3 {
                        sum.max(0.0)
                    } else {
                        sum
                    }
                })
                .collect();
        }
        let best = argmax(&layer.iter().copied().map(f64::from).collect::<Vec<_>>());
        assert_eq!(case["predicted"], CLASSES[best]);
        worst[1] = worst[1].max(compare(&layer, &case["logits"], 1e-4));
        let max = layer[best];
        let mut probs: Vec<_> = layer.iter().map(|v| (v - max).exp()).collect();
        let total = probs.iter().sum::<f32>();
        probs.iter_mut().for_each(|p| *p /= total);
        worst[2] = worst[2].max(compare(&probs, &case["softmax"], 1e-5));
    }
    println!("{count} cases, max absolute errors [input, logits, probabilities] {worst:?}");
}
