//! ToolSearch: finds tools whose definitions were left out of the prompt.

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "ToolSearch",
        description: "Search for deferred or specialized tools by exact name or keywords.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "max_results": { "type": "integer", "minimum": 1 }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        required_permission: PermissionMode::ReadOnly,
    }]
}

pub(crate) fn execute(name: &str, input: &Value) -> Option<Result<String, String>> {
    Some(match name {
        "ToolSearch" => from_value::<ToolSearchInput>(input).and_then(run_tool_search),
        _ => return None,
    })
}

#[derive(Debug, Deserialize)]
pub(crate) struct ToolSearchInput {
    pub(crate) query: String,
    pub(crate) max_results: Option<usize>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ToolSearchOutput {
    pub matches: Vec<String>,
    /// Tools the query names that this session may not use, when it finds
    /// nothing else.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_enabled: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) note: Option<String>,
    pub(crate) query: String,
    pub(crate) normalized_query: String,
    #[serde(rename = "total_deferred_tools")]
    pub(crate) total_deferred_tools: usize,
    #[serde(rename = "pending_mcp_servers")]
    pub(crate) pending_mcp_servers: Option<Vec<String>>,
    #[serde(rename = "mcp_degraded", skip_serializing_if = "Option::is_none")]
    pub(crate) mcp_degraded: Option<McpDegradedReport>,
}

#[derive(Debug, Clone)]
pub(crate) struct SearchableToolSpec {
    pub(crate) name: String,
    pub(crate) description: String,
}

pub(crate) fn run_tool_search(input: ToolSearchInput) -> Result<String, String> {
    to_pretty_json(execute_tool_search(input))
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn execute_tool_search(input: ToolSearchInput) -> ToolSearchOutput {
    GlobalToolRegistry::builtin().search(
        &input.query,
        input.max_results.unwrap_or(5),
        None,
        None,
        None,
    )
}

pub(crate) fn deferred_tool_specs() -> Vec<ToolSpec> {
    mvp_tool_specs()
        .into_iter()
        .filter(|spec| {
            !matches!(
                spec.name,
                "bash" | "read_file" | "write_file" | "edit_file" | "glob_search" | "grep_search"
            )
        })
        .collect()
}

/// The MCP tool called `wanted` by its server (`list_documents` for
/// `mcp__rea__list_documents`), when only one server has such a tool.
fn only_mcp_tool_named<'a>(
    wanted: &str,
    specs: &'a [SearchableToolSpec],
) -> Option<&'a SearchableToolSpec> {
    let mut named = specs.iter().filter(|spec| {
        spec.name
            .strip_prefix("mcp__")
            .and_then(|rest| rest.split_once("__"))
            .is_some_and(|(_, name)| canonical_tool_token(name) == wanted)
    });
    let first = named.next()?;
    named.next().is_none().then_some(first)
}

pub(crate) fn search_tool_specs(
    query: &str,
    max_results: usize,
    specs: &[SearchableToolSpec],
) -> Vec<String> {
    let lowered = query.to_lowercase();
    if let Some(selection) = lowered.strip_prefix("select:") {
        return selection
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .filter_map(|wanted| {
                let wanted = canonical_tool_token(wanted);
                specs
                    .iter()
                    .find(|spec| canonical_tool_token(&spec.name) == wanted)
                    .or_else(|| only_mcp_tool_named(&wanted, specs))
                    .map(|spec| spec.name.clone())
            })
            .collect();
    }

    let mut required = Vec::new();
    let mut optional = Vec::new();
    for term in lowered.split_whitespace() {
        if let Some(rest) = term.strip_prefix('+') {
            if !rest.is_empty() {
                required.push(rest);
            }
        } else {
            optional.push(term);
        }
    }
    let terms = if required.is_empty() {
        optional.clone()
    } else {
        required.iter().chain(optional.iter()).copied().collect()
    };

    let mut scored = specs
        .iter()
        .filter_map(|spec| {
            let name = spec.name.to_lowercase();
            let canonical_name = canonical_tool_token(&spec.name);
            let normalized_description = normalize_tool_search_query(&spec.description);
            let haystack = format!(
                "{name} {} {canonical_name}",
                spec.description.to_lowercase()
            );
            let normalized_haystack = format!("{canonical_name} {normalized_description}");
            if required.iter().any(|term| !haystack.contains(term)) {
                return None;
            }

            let mut score = 0_i32;
            for term in &terms {
                let canonical_term = canonical_tool_token(term);
                if haystack.contains(term) {
                    score += 2;
                }
                if name == *term {
                    score += 8;
                }
                if name.contains(term) {
                    score += 4;
                }
                if canonical_name == canonical_term {
                    score += 12;
                }
                if normalized_haystack.contains(&canonical_term) {
                    score += 3;
                }
            }

            if score == 0 && !lowered.is_empty() {
                return None;
            }
            Some((score, spec.name.clone()))
        })
        .collect::<Vec<_>>();

    scored.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    scored
        .into_iter()
        .map(|(_, name)| name)
        .take(max_results)
        .collect()
}

pub(crate) fn normalize_tool_search_query(query: &str) -> String {
    query
        .trim()
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|term| !term.is_empty())
        .map(canonical_tool_token)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn canonical_tool_token(value: &str) -> String {
    let mut canonical = value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect::<String>();
    if let Some(stripped) = canonical.strip_suffix("tool") {
        canonical = stripped.to_string();
    }
    canonical
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_takes_an_mcp_tools_own_name_when_it_is_the_only_one() {
        let specs = ["mcp__a__list_docs", "mcp__a__search", "mcp__b__search"].map(|name| {
            SearchableToolSpec {
                name: name.to_string(),
                description: String::new(),
            }
        });
        let select = |query: &str| search_tool_specs(query, 5, &specs);
        assert_eq!(select("select:list_docs"), ["mcp__a__list_docs"]);
        assert!(select("select:search").is_empty());
        assert_eq!(select("select:mcp__b__search"), ["mcp__b__search"]);
    }
}
