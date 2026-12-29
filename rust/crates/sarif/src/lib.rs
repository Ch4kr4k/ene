//! Map security findings to a SARIF 2.1.0 report — the format GitHub
//! code-scanning and most ASPM tools ingest.
//!
//! The value here is the mapping decisions, not the plumbing; they are a
//! re-implementation of Strix's `report/sarif.py` (Apache-2.0) against the
//! SARIF 2.1.0 schema:
//!
//! - CWE values are normalised to one canonical `CWE-NNN` form, so the same
//!   weakness does not split into several rules across runs.
//! - Five severity labels collapse to the three SARIF levels
//!   (`error`/`warning`/`note`).
//! - `security-severity` is a GitHub-compatible `0.0`–`10.0` string (the CVSS
//!   score when there is one, otherwise a per-label default).
//! - Only repo-relative paths become locations; absolute, drive-letter and
//!   `..`-escaping paths are rejected.
//!
//! The crate is standalone (only `serde_json`): callers map their own finding
//! type into [`SarifFinding`].

use serde_json::{json, Map, Value};

/// A finding to place in a SARIF report.
#[derive(Debug, Clone, Default)]
pub struct SarifFinding {
    /// The caller's finding id (used as the rule id when there is no CWE/CVE).
    pub id: String,
    pub title: String,
    pub description: String,
    /// `CWE-306`, `cwe: 306` or `306` — normalised to `CWE-306`.
    pub cwe: Option<String>,
    pub cve: Option<String>,
    /// `critical`, `high`, `medium`, `low` or `info` (case-insensitive).
    pub severity: String,
    /// A CVSS base score, if known; it takes precedence for `security-severity`.
    pub cvss_score: Option<f64>,
    /// A source location, if the finding has one in the repository.
    pub location: Option<SarifLocation>,
}

/// A repo-relative source location.
#[derive(Debug, Clone)]
pub struct SarifLocation {
    pub file: String,
    pub start_line: Option<u32>,
}

/// Builds a SARIF 2.1.0 document for `findings`.
#[must_use]
pub fn build_report(tool_name: &str, tool_version: &str, findings: &[SarifFinding]) -> Value {
    let mut rules: Vec<Value> = Vec::new();
    let mut seen_rules: Vec<String> = Vec::new();
    let mut results: Vec<Value> = Vec::new();

    for finding in findings {
        let rule_id = rule_id(finding);
        if !seen_rules.contains(&rule_id) {
            seen_rules.push(rule_id.clone());
            rules.push(build_rule(&rule_id, finding));
        }
        results.push(build_result(&rule_id, finding));
    }

    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": { "driver": {
                "name": tool_name,
                "version": tool_version,
                "rules": rules,
            }},
            "results": results,
        }],
    })
}

/// [`build_report`] as pretty JSON text.
#[must_use]
pub fn to_string_pretty(tool_name: &str, tool_version: &str, findings: &[SarifFinding]) -> String {
    serde_json::to_string_pretty(&build_report(tool_name, tool_version, findings))
        .unwrap_or_else(|_| "{}".to_string())
}

fn build_rule(rule_id: &str, finding: &SarifFinding) -> Value {
    let mut tags = vec![Value::String("security".into())];
    if let Some(cwe) = normalise_cwe_opt(finding.cwe.as_deref()) {
        tags.push(Value::String(format!(
            "external/cwe/{}",
            cwe.to_lowercase()
        )));
    }
    let mut properties = Map::new();
    properties.insert("tags".into(), Value::Array(tags));
    properties.insert(
        "security-severity".into(),
        Value::String(security_severity(&finding.severity, finding.cvss_score)),
    );
    json!({
        "id": rule_id,
        "name": rule_name(finding),
        "shortDescription": { "text": short_text(&finding.title) },
        "properties": Value::Object(properties),
    })
}

fn build_result(rule_id: &str, finding: &SarifFinding) -> Value {
    let mut result = Map::new();
    result.insert("ruleId".into(), Value::String(rule_id.to_string()));
    result.insert(
        "level".into(),
        Value::String(severity_to_level(&finding.severity).into()),
    );
    let message = if finding.description.trim().is_empty() {
        finding.title.clone()
    } else {
        format!("{}\n\n{}", finding.title, finding.description)
    };
    result.insert("message".into(), json!({ "text": message }));

    // Only a safe repo-relative path becomes a location; an unsafe one is
    // dropped and the result is emitted without a location.
    if let Some(location) = &finding.location {
        if let Some(uri) = sarif_uri(&location.file) {
            let mut physical = Map::new();
            physical.insert("artifactLocation".into(), json!({ "uri": uri }));
            if let Some(line) = location.start_line {
                physical.insert("region".into(), json!({ "startLine": line }));
            }
            result.insert(
                "locations".into(),
                json!([{ "physicalLocation": Value::Object(physical) }]),
            );
        }
    }
    Value::Object(result)
}

/// A stable SARIF rule id: CWE → CVE → finding id → slug(title).
#[must_use]
pub fn rule_id(finding: &SarifFinding) -> String {
    if let Some(cwe) = normalise_cwe_opt(finding.cwe.as_deref()) {
        return cwe;
    }
    if let Some(cve) = non_empty(finding.cve.as_deref()) {
        return cve.to_string();
    }
    if !finding.id.trim().is_empty() {
        return finding.id.clone();
    }
    let title = if finding.title.trim().is_empty() {
        "finding"
    } else {
        &finding.title
    };
    slugify(title)
}

fn rule_name(finding: &SarifFinding) -> String {
    if finding.title.trim().is_empty() {
        rule_id(finding)
    } else {
        finding.title.clone()
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

fn normalise_cwe_opt(value: Option<&str>) -> Option<String> {
    normalise_cwe(non_empty(value)?)
}

/// `CWE-306`, `cwe: 306`, `306` → `CWE-306`. `None` when there is no number.
#[must_use]
pub fn normalise_cwe(value: &str) -> Option<String> {
    let digits: String = value.chars().filter(char::is_ascii_digit).collect();
    (!digits.is_empty()).then(|| format!("CWE-{digits}"))
}

/// Collapse a severity label to a SARIF level.
#[must_use]
pub fn severity_to_level(severity: &str) -> &'static str {
    match severity.trim().to_ascii_lowercase().as_str() {
        "critical" | "high" => "error",
        "medium" => "warning",
        _ => "note",
    }
}

/// GitHub-compatible `security-severity` in `0.0`–`10.0`. The CVSS score wins
/// when present; otherwise a per-label default.
#[must_use]
pub fn security_severity(severity: &str, cvss_score: Option<f64>) -> String {
    if let Some(score) = cvss_score {
        if score.is_finite() {
            return format!("{score:.1}");
        }
    }
    let score = match severity.trim().to_ascii_lowercase().as_str() {
        "critical" => "9.5",
        "high" => "8.0",
        "medium" => "5.5",
        "low" => "3.0",
        _ => "1.0",
    };
    score.to_string()
}

/// A safe repo-relative SARIF URI, or `None` for an unsafe path (absolute,
/// drive-letter, or `..`-escaping).
#[must_use]
pub fn sarif_uri(file_path: &str) -> Option<String> {
    let uri = file_path.replace('\\', "/");
    if uri.is_empty() || uri.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = uri.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    if parts[0].contains(':') || parts.contains(&"..") {
        return None;
    }
    Some(uri)
}

fn short_text(title: &str) -> String {
    if title.trim().is_empty() {
        "Finding".to_string()
    } else {
        title.to_string()
    }
}

fn slugify(value: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let slug = out.trim_matches('-').to_string();
    if slug.is_empty() {
        "finding".to_string()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cwe_variants_normalise_to_one_form() {
        for value in ["CWE-306", "cwe: 306", "306", "  cwe306 "] {
            assert_eq!(normalise_cwe(value).as_deref(), Some("CWE-306"), "{value}");
        }
        assert_eq!(normalise_cwe("no-number"), None);
        assert_eq!(normalise_cwe(""), None);
    }

    #[test]
    fn severities_collapse_to_three_levels() {
        assert_eq!(severity_to_level("critical"), "error");
        assert_eq!(severity_to_level("High"), "error");
        assert_eq!(severity_to_level("medium"), "warning");
        assert_eq!(severity_to_level("low"), "note");
        assert_eq!(severity_to_level("info"), "note");
        assert_eq!(severity_to_level("whatever"), "note");
    }

    #[test]
    fn security_severity_prefers_cvss_then_label() {
        assert_eq!(security_severity("low", Some(9.8)), "9.8");
        assert_eq!(security_severity("critical", None), "9.5");
        assert_eq!(security_severity("medium", None), "5.5");
        assert_eq!(security_severity("info", None), "1.0");
        assert_eq!(security_severity("bogus", None), "1.0");
        // A non-finite score falls back to the label.
        assert_eq!(security_severity("high", Some(f64::NAN)), "8.0");
    }

    #[test]
    fn only_repo_relative_paths_become_uris() {
        assert_eq!(sarif_uri("src/app.rs").as_deref(), Some("src/app.rs"));
        assert_eq!(sarif_uri("a\\b\\c.rs").as_deref(), Some("a/b/c.rs"));
        assert_eq!(sarif_uri("/etc/passwd"), None);
        assert_eq!(sarif_uri("../secret"), None);
        assert_eq!(sarif_uri("a/../b"), None);
        assert_eq!(sarif_uri("C:/win"), None);
        assert_eq!(sarif_uri(""), None);
    }

    #[test]
    fn rule_id_prefers_cwe_then_cve_then_id_then_slug() {
        let base = SarifFinding {
            id: "F-1".into(),
            title: "SQL Injection in login".into(),
            cve: Some("CVE-2026-1".into()),
            cwe: Some("cwe 89".into()),
            ..Default::default()
        };
        assert_eq!(rule_id(&base), "CWE-89");
        let no_cwe = SarifFinding {
            cwe: None,
            ..base.clone()
        };
        assert_eq!(rule_id(&no_cwe), "CVE-2026-1");
        let id_only = SarifFinding {
            cwe: None,
            cve: None,
            ..base.clone()
        };
        assert_eq!(rule_id(&id_only), "F-1");
        let slug_only = SarifFinding {
            id: String::new(),
            cwe: None,
            cve: None,
            ..base
        };
        assert_eq!(rule_id(&slug_only), "sql-injection-in-login");
    }

    #[test]
    fn report_has_the_sarif_shape_and_dedups_rules() {
        let findings = vec![
            SarifFinding {
                id: "F-1".into(),
                title: "SQLi".into(),
                cwe: Some("89".into()),
                severity: "high".into(),
                location: Some(SarifLocation {
                    file: "src/a.rs".into(),
                    start_line: Some(10),
                }),
                ..Default::default()
            },
            SarifFinding {
                id: "F-2".into(),
                title: "SQLi elsewhere".into(),
                cwe: Some("CWE-89".into()),
                severity: "critical".into(),
                location: Some(SarifLocation {
                    file: "../escape".into(),
                    start_line: None,
                }),
                ..Default::default()
            },
        ];
        let doc = build_report("ene", "0.1.3", &findings);
        assert_eq!(doc["version"], "2.1.0");
        let run = &doc["runs"][0];
        // Both findings share CWE-89 → one rule.
        assert_eq!(run["tool"]["driver"]["rules"].as_array().unwrap().len(), 1);
        assert_eq!(run["tool"]["driver"]["rules"][0]["id"], "CWE-89");
        assert_eq!(
            run["tool"]["driver"]["rules"][0]["properties"]["security-severity"],
            "8.0"
        );
        let results = run["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["level"], "error");
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/a.rs"
        );
        // The unsafe `../escape` path is dropped: no locations on the second.
        assert!(results[1].get("locations").is_none());
    }
}
