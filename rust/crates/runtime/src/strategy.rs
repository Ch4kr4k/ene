//! Whether a task is better done alone or with helpers, judged from sixteen
//! numbers: fixed rules ([`rules`]) and a small network trained to imitate
//! them ([`Network`]). Pure: nothing here runs, asks or spends anything;
//! [`crate::execution`] measures the numbers and acts on the advice.
//!
//! The numbers, their order and their caps are the contract
//! `ene.strategy.v1`. The network only ever observes: its weights say
//! `shadow_only`, and it agrees with rules that cost nothing, so there is
//! no reason yet to follow it.

use serde::Deserialize;
use serde_json::Value;

pub const VERSION: &str = "ene.strategy.v1";
pub const FEATURES: usize = 16;

/// Each number's name and the value it is cut at.
pub const FIELDS: [(&str, f64); FEATURES] = [
    ("context_utilization", 1.0),
    ("files_touched", 64.0),
    ("independent_subtasks", 8.0),
    ("tool_calls", 128.0),
    ("repeated_calls", 16.0),
    ("compilation_failures", 8.0),
    ("error_recurrence", 1.0),
    ("tokens_consumed", 131_072.0),
    ("remaining_quota", 1.0),
    ("active_workers", 3.0),
    ("dependency_depth", 10.0),
    ("execution_seconds", 3600.0),
    ("progress_rate", 1.0),
    ("compactions", 4.0),
    ("verification_failures", 8.0),
    ("estimated_complexity", 1.0),
];

/// From working alone to several helpers at a time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Strategy {
    #[default]
    Direct,
    Coordinated,
    Orchestrated,
}

impl Strategy {
    pub const ALL: [Self; 3] = [Self::Direct, Self::Coordinated, Self::Orchestrated];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Coordinated => "coordinated",
            Self::Orchestrated => "orchestrated",
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Direct => Self::Coordinated,
            _ => Self::Orchestrated,
        }
    }
}

/// The measured numbers, in the order of [`FIELDS`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub context_utilization: f64,
    pub files_touched: u64,
    pub independent_subtasks: u64,
    pub tool_calls: u64,
    pub repeated_calls: u64,
    pub compilation_failures: u64,
    pub error_recurrence: f64,
    pub tokens_consumed: u64,
    /// `None`: the provider does not say.
    pub remaining_quota: Option<f64>,
    pub active_workers: u64,
    pub dependency_depth: u64,
    pub execution_seconds: u64,
    pub progress_rate: f64,
    pub compactions: u64,
    pub verification_failures: u64,
    pub estimated_complexity: f64,
}

impl Snapshot {
    /// The numbers as measured; an unknown quota is `None`.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn raw(&self) -> [Option<f64>; FEATURES] {
        let count = |value: u64| Some(value as f64);
        [
            Some(self.context_utilization),
            count(self.files_touched),
            count(self.independent_subtasks),
            count(self.tool_calls),
            count(self.repeated_calls),
            count(self.compilation_failures),
            Some(self.error_recurrence),
            count(self.tokens_consumed),
            self.remaining_quota,
            count(self.active_workers),
            count(self.dependency_depth),
            count(self.execution_seconds),
            Some(self.progress_rate),
            count(self.compactions),
            count(self.verification_failures),
            Some(self.estimated_complexity),
        ]
    }

    /// Cut at the caps and scaled to 0..1; an unknown quota is -1. An error
    /// for what cannot have been measured.
    pub fn normalized(&self) -> Result<[f64; FEATURES], String> {
        normalize(&self.raw())
    }
}

fn normalize(raw: &[Option<f64>; FEATURES]) -> Result<[f64; FEATURES], String> {
    let mut scaled = [0.0; FEATURES];
    for (at, ((name, cap), value)) in FIELDS.iter().zip(raw).enumerate() {
        scaled[at] = match value {
            None if *name == "remaining_quota" => -1.0,
            None => return Err(format!("{name} is missing")),
            Some(value) if !value.is_finite() || *value < 0.0 => {
                return Err(format!("{name} cannot be {value}"))
            }
            // Counts may pass their cap; shares of something may not.
            Some(value) if *cap == 1.0 && *value > 1.0 => {
                return Err(format!("{name} cannot be {value}"))
            }
            Some(value) => (value / cap).min(1.0),
        };
    }
    Ok(scaled)
}

/// What the rules give each strategy (rounded to six places), and the one
/// with the most; the first wins a tie. The figures are judgement, not
/// measured benefit.
#[must_use]
pub fn rules(scaled: &[f64; FEATURES]) -> ([f64; 3], Strategy) {
    let [context, files, width, calls, repeated, builds, errors, tokens, quota, workers, depth, seconds, progress, compactions, checks, complexity] =
        *scaled;
    let quota = if quota < 0.0 { 0.45 } else { quota };
    let pressure = 0.45 * repeated + 0.18 * errors + 0.17 * checks + 0.10 * builds + 0.10 * context;
    let load = 0.6 * complexity
        + 0.15 * files
        + 0.10 * calls
        + 0.05 * seconds
        + 0.05 * tokens
        + 0.05 * compactions;
    let cost = (0.4 - quota).max(0.0);
    let ready = width * 8.0;
    let direct = 0.70 + 0.20 * progress - 0.35 * load - 0.32 * pressure;
    let coordinated = if ready == 0.0 {
        -1.0
    } else {
        0.18 + 0.46 * load + 0.46 * pressure + 0.12 * ready.min(1.0) - 0.47 * cost - 0.08 * depth
            + 0.06 * workers
    };
    let orchestrated = if ready < 2.0 {
        -1.0
    } else {
        -0.08 + 0.66 * load + 0.92 * width + 0.16 * pressure - 0.38 * depth - 1.08 * cost
            + 0.08 * workers
    };
    let scores = [direct, coordinated, orchestrated].map(six_places);
    (scores, first_highest(&scores))
}

/// Rounded as Python's `round(x, 6)`: to the nearest, a tie to the even.
fn six_places(value: f64) -> f64 {
    format!("{value:.6}").parse().unwrap_or(value)
}

fn first_highest<T: PartialOrd + Copy>(scores: &[T; 3]) -> Strategy {
    let mut best = 0;
    for at in 1..3 {
        if scores[at] > scores[best] {
            best = at;
        }
    }
    Strategy::ALL[best]
}

/// What the network says: shares that add up to 1, not chances of success.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Advice {
    pub logits: [f32; 3],
    pub shares: [f32; 3],
    pub preferred: Strategy,
}

/// Three layers, 16 → 32 → 16 → 3.
#[derive(Debug, Clone)]
pub struct Network {
    layers: [Layer; 3],
}

#[derive(Debug, Clone)]
struct Layer {
    weights: Vec<Vec<f32>>,
    bias: Vec<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WeightFile {
    version: String,
    classes: Vec<String>,
    shadow_only: bool,
    w1: Vec<Vec<f32>>,
    b1: Vec<f32>,
    w2: Vec<Vec<f32>>,
    b2: Vec<f32>,
    w3: Vec<Vec<f32>>,
    b3: Vec<f32>,
}

/// Far more than the weights take.
const MAX_WEIGHT_BYTES: usize = 200_000;
/// No trained weight comes near this.
const MAX_WEIGHT: f32 = 1_000.0;

impl Network {
    /// The weights ene ships; nothing from a project is ever loaded.
    pub fn shipped() -> Result<Self, String> {
        Self::parse(include_str!("strategy/weights-v1.json"))
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_WEIGHT_BYTES {
            return Err("the weights are too large".to_string());
        }
        let file: WeightFile = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if file.version != VERSION {
            return Err(format!("weights for {}, not {VERSION}", file.version));
        }
        if file.classes != Strategy::ALL.map(Strategy::name) {
            return Err("the weights name other strategies".to_string());
        }
        if !file.shadow_only {
            return Err("only weights that just observe are known".to_string());
        }
        let layer = |weights: Vec<Vec<f32>>, bias: Vec<f32>, outputs: usize, inputs: usize| {
            let shaped = weights.len() == outputs
                && bias.len() == outputs
                && weights.iter().all(|row| row.len() == inputs);
            let sane = |value: &f32| value.is_finite() && value.abs() <= MAX_WEIGHT;
            if !shaped {
                Err("the weights have another shape".to_string())
            } else if weights.iter().flatten().chain(&bias).all(sane) {
                Ok(Layer { weights, bias })
            } else {
                Err("a weight is out of range".to_string())
            }
        };
        Ok(Self {
            layers: [
                layer(file.w1, file.b1, 32, FEATURES)?,
                layer(file.w2, file.b2, 16, 32)?,
                layer(file.w3, file.b3, 3, 16)?,
            ],
        })
    }

    /// `None` when the numbers do not come out finite.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn predict(&self, scaled: &[f64; FEATURES]) -> Option<Advice> {
        let mut values = scaled.map(|value| value as f32).to_vec();
        for (number, layer) in self.layers.iter().enumerate() {
            values = layer
                .weights
                .iter()
                .zip(&layer.bias)
                .map(|(row, bias)| {
                    let sum = row
                        .iter()
                        .zip(&values)
                        .fold(*bias, |sum, (weight, value)| sum + weight * value);
                    if number < 2 {
                        sum.max(0.0)
                    } else {
                        sum
                    }
                })
                .collect();
        }
        let logits: [f32; 3] = values.try_into().ok()?;
        if !logits.iter().all(|value| value.is_finite()) {
            return None;
        }
        let highest = logits.iter().copied().fold(f32::MIN, f32::max);
        let powers = logits.map(|value| (value - highest).exp());
        let sum: f32 = powers.iter().sum();
        Some(Advice {
            logits,
            shares: powers.map(|power| power / sum),
            preferred: first_highest(&logits),
        })
    }
}

/// How many times in a row the same direction must be advised.
const STEADY: u32 = 2;

/// Keeps advice that swings from starting and stopping helpers: one level
/// at a time, and only what was advised twice in a row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hysteresis {
    pub current: Strategy,
    higher: u32,
    lower: u32,
}

impl Hysteresis {
    /// Takes `advised` at a boundary; `barred` when a limit rules helpers
    /// out, which holds at once.
    pub fn step(&mut self, advised: Strategy, barred: bool) -> Strategy {
        if barred {
            *self = Self::default();
            return self.current;
        }
        match advised.cmp(&self.current) {
            std::cmp::Ordering::Greater => {
                self.higher += 1;
                self.lower = 0;
            }
            std::cmp::Ordering::Less => {
                self.lower += 1;
                self.higher = 0;
            }
            std::cmp::Ordering::Equal => (self.higher, self.lower) = (0, 0),
        }
        if self.higher >= STEADY {
            self.current = self.current.next();
            self.higher = 0;
        } else if self.lower >= STEADY {
            self.current = advised;
            self.lower = 0;
        }
        self.current
    }
}

/// Reads a snapshot written with the names of [`FIELDS`].
pub fn scaled_from_json(features: &Value) -> Result<[f64; FEATURES], String> {
    let object = features.as_object().ok_or("the features are no object")?;
    if object.len() != FEATURES {
        return Err(format!("{} features, not {FEATURES}", object.len()));
    }
    let mut raw = [None; FEATURES];
    for (at, (name, _)) in FIELDS.iter().enumerate() {
        raw[at] = match object.get(*name) {
            None => return Err(format!("{name} is missing")),
            Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_f64()
                    .ok_or_else(|| format!("{name} is no number"))?,
            ),
        };
    }
    normalize(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn golden() -> Vec<Value> {
        serde_json::from_str(include_str!("strategy/golden-v1.json")).unwrap()
    }

    fn numbers(value: &Value) -> Vec<f64> {
        let values = value.as_array().unwrap().iter();
        values.map(|value| value.as_f64().unwrap()).collect()
    }

    fn close(ours: &[f64], theirs: &Value, tolerance: f64) {
        let theirs = numbers(theirs);
        assert_eq!(ours.len(), theirs.len());
        for (a, b) in ours.iter().zip(&theirs) {
            assert!((a - b).abs() <= tolerance, "{ours:?} {theirs:?}");
        }
    }

    /// The six cases of the plan and the 21 of the second data package,
    /// computed there in Python.
    #[test]
    fn the_network_matches_its_reference() {
        let network = Network::shipped().unwrap();
        let cases = golden();
        assert_eq!(cases.len(), 27);
        for case in &cases {
            let scaled = scaled_from_json(&case["features"]).unwrap();
            close(&scaled, &case["x"], 1e-6);
            let advice = network.predict(&scaled).unwrap();
            close(&advice.logits.map(f64::from), &case["logits"], 1e-4);
            close(&advice.shares.map(f64::from), &case["softmax"], 1e-5);
            assert_eq!(advice.preferred.name(), case["predicted"]);
        }
    }

    /// Against every row of the generated data, when `ENE_STRATEGY_DATA`
    /// names its `.jsonl` files (they are not in the repository).
    #[test]
    fn the_rules_match_the_teacher() {
        let Ok(files) = std::env::var("ENE_STRATEGY_DATA") else {
            return;
        };
        let (mut rows, mut agreed) = (0, 0);
        let network = Network::shipped().unwrap();
        for file in files.split(':') {
            for line in std::fs::read_to_string(file).unwrap().lines() {
                let row: Value = serde_json::from_str(line).unwrap();
                let scaled = scaled_from_json(&row["features"]).unwrap();
                let (scores, best) = rules(&scaled);
                assert_eq!(scores.to_vec(), numbers(&row["teacher_scores"]), "{line}");
                assert_eq!(best.name(), row["label"]);
                rows += 1;
                agreed += usize::from(network.predict(&scaled).unwrap().preferred == best);
            }
        }
        println!("{rows} rows, the network agreed on {agreed}");
    }

    #[test]
    fn the_rules_need_work_that_can_be_handed_on() {
        let mut task = Snapshot {
            estimated_complexity: 1.0,
            compilation_failures: 10,
            verification_failures: 10,
            repeated_calls: 9,
            error_recurrence: 1.0,
            ..Snapshot::default()
        };
        let best = |task: &Snapshot| rules(&task.normalized().unwrap()).1;
        // Ten failing builds and nothing independent: still alone.
        assert_eq!(best(&task), Strategy::Direct);
        task.independent_subtasks = 1;
        assert_eq!(best(&task), Strategy::Coordinated);
        let mut eight_ready = [0.0; FEATURES];
        (eight_ready[2], eight_ready[8]) = (1.0, 1.0);
        let (scores, best) = rules(&eight_ready);
        assert_eq!(scores, [0.7, 0.3, 0.84]);
        assert_eq!(best, Strategy::Orchestrated);
        // A tie goes to the first.
        assert_eq!(
            first_highest(&[0.559_565, 0.559_565, 0.1]),
            Strategy::Direct
        );
    }

    #[test]
    fn what_cannot_be_measured_is_refused() {
        let good = golden()[0]["features"].clone();
        for (name, value) in [
            ("tool_calls", json!(-1)),
            ("tool_calls", json!("3")),
            ("tool_calls", Value::Null),
            ("progress_rate", json!(1.5)),
            ("remaining_quota", json!(1.01)),
        ] {
            let mut bad = good.clone();
            bad[name] = value;
            assert!(scaled_from_json(&bad).is_err(), "{name}");
        }
        let mut more = good.clone();
        more["label"] = json!("direct");
        assert!(scaled_from_json(&more).is_err());
        let mut unknown = good;
        unknown["remaining_quota"] = Value::Null;
        unknown["tool_calls"] = json!(5000);
        let scaled = scaled_from_json(&unknown).unwrap();
        assert_eq!((scaled[3], scaled[8]), (1.0, -1.0));
        let nan = Snapshot {
            progress_rate: f64::NAN,
            ..Snapshot::default()
        };
        assert!(nan.normalized().is_err());
    }

    #[test]
    fn damaged_weights_are_refused() {
        let good: Value = serde_json::from_str(include_str!("strategy/weights-v1.json")).unwrap();
        for (name, value) in [
            ("version", json!("ene.strategy.v2")),
            ("shadow_only", json!(false)),
            ("classes", json!(["orchestrated", "coordinated", "direct"])),
            ("b1", json!([0.0])),
            ("b3", json!([0.0, 1e9, 0.0])),
            ("extra", json!(1)),
        ] {
            let mut bad = good.clone();
            bad[name] = value;
            assert!(Network::parse(&bad.to_string()).is_err(), "{name}");
        }
        assert!(Network::parse("{").is_err());
    }

    #[test]
    fn swinging_advice_changes_nothing() {
        use Strategy::{Coordinated, Direct, Orchestrated};
        let mut policy = Hysteresis::default();
        for _ in 0..10 {
            assert_eq!(policy.step(Orchestrated, false), Direct);
            assert_eq!(policy.step(Direct, false), Direct);
        }
        // One level at a time.
        policy.step(Orchestrated, false);
        assert_eq!(policy.step(Orchestrated, false), Coordinated);
        policy.step(Orchestrated, false);
        assert_eq!(policy.step(Orchestrated, false), Orchestrated);
        assert_eq!(policy.step(Direct, false), Orchestrated);
        assert_eq!(policy.step(Direct, false), Direct);
        for _ in 0..4 {
            policy.step(Orchestrated, false);
        }
        assert_eq!(policy.step(Orchestrated, true), Direct);
    }
}
