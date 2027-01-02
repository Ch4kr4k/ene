//! Runs the model's tool calls for the CLI: permission and allowed-list
//! checks, deferred-tool loading through ToolSearch, MCP and plugin tools, and
//! the progress and result display of each call.

#[allow(clippy::wildcard_imports)]
use crate::*;
use front_end::Activity;

pub struct CliToolExecutor {
    pub emit_output: bool,
    pub allowed_tools: Option<AllowedToolSet>,
    pub tool_registry: GlobalToolRegistry,
    pub mcp_state: Option<Arc<Mutex<RuntimeMcpState>>>,
    /// The previous call (name, input, result) and how many times in a row
    /// it came back unchanged, so a model stuck repeating it gets told.
    pub last_call: Mutex<Option<(String, String, String, usize)>>,
    /// The model the results go to; sizes `read_file` pages to its window.
    pub model: Option<String>,
    /// Tools it refuses are not found by `ToolSearch`.
    pub policy: Option<runtime::PermissionPolicy>,
}

impl CliToolExecutor {
    pub fn new(
        allowed_tools: Option<AllowedToolSet>,
        emit_output: bool,
        tool_registry: GlobalToolRegistry,
        mcp_state: Option<Arc<Mutex<RuntimeMcpState>>>,
    ) -> Self {
        Self {
            emit_output,
            allowed_tools,
            tool_registry,
            mcp_state,
            last_call: Mutex::new(None),
            model: None,
            policy: None,
        }
    }

    pub fn with_policy(mut self, policy: runtime::PermissionPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    pub fn with_model(mut self, model: &str) -> Self {
        self.model = Some(model.to_string());
        self
    }

    /// A `read_file` of a file with no `offset`, right after a read of the
    /// same file whose page was cut: the offset of the next page and the
    /// input asking for it. Qwen re-sent the same call six times in a row,
    /// thinking "it always returns lines 1-465, let me read from 465" but
    /// never adding the offset.
    pub fn next_page_instead(&self, tool_name: &str, input: &str) -> Option<(usize, String)> {
        if tool_name != "read_file" {
            return None;
        }
        let mut value = serde_json::from_str::<serde_json::Value>(input).ok()?;
        let object = value.as_object_mut()?;
        if ["offset", "limit"]
            .iter()
            .any(|key| object.contains_key(*key))
        {
            return None;
        }
        let path = object.get("path")?.as_str()?.to_string();
        let last = self.last_call.lock().ok()?;
        let (last_name, last_input, last_output, _) = last.as_ref()?;
        let last_path = serde_json::from_str::<serde_json::Value>(last_input)
            .ok()?
            .get("path")?
            .as_str()?
            .to_string();
        if last_name != "read_file" || last_path != path {
            return None;
        }
        let offset = last_output
            .rsplit_once("Continue with read_file offset=")?
            .1
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse::<usize>()
            .ok()?;
        object.insert("offset".to_string(), json!(offset));
        Some((offset, value.to_string()))
    }

    /// Appends a note when this exact call returned this exact result last
    /// time too. Small local models otherwise re-issue a call whose output
    /// they misread (e.g. a truncated file) until the turn runs out.
    pub fn note_repeated_call(&self, tool_name: &str, input: &str, output: String) -> String {
        let Ok(mut last) = self.last_call.lock() else {
            return output;
        };
        let repeats = match last.as_ref() {
            Some((name, last_input, last_output, count))
                if name == tool_name && last_input == input && *last_output == output =>
            {
                count + 1
            }
            _ => 0,
        };
        *last = Some((
            tool_name.to_string(),
            input.to_string(),
            output.clone(),
            repeats,
        ));
        if repeats == 0 {
            return output;
        }
        // The identical output is already in the conversation, right above:
        // sending it again (a 16k-character file page, six times over) only
        // filled a small window until old tool output was pruned to make
        // room, the file the model needed with it.
        let shown = if output.chars().count() > 600 {
            "[The output is identical to your previous call's, shown above; not repeated.]"
                .to_string()
        } else {
            output
        };
        format!(
            "{shown}\n\n{}{repeats} call(s). Repeating it will not return anything new: use what you already have, \
             change the arguments (e.g. offset/limit), or try a different approach.]",
            runtime::turn_guards::SAME_RESULT_MARK
        )
    }

    /// [`read_file_outline_for_model`], unless the previous call was this
    /// same read and got the outline: asked again, the model gets the page.
    pub fn outline_instead(
        &self,
        input: &str,
        output: &str,
        budget: Option<usize>,
    ) -> Option<String> {
        let asked_again = self.last_call.lock().ok().is_some_and(|last| {
            last.as_ref()
                .is_some_and(|(name, last_input, last_output, _)| {
                    matches!(name.as_str(), "read_file" | "Read")
                        && last_input == input
                        && last_output.contains(READ_OUTLINE_NOTE)
                })
        });
        if asked_again {
            return None;
        }
        read_file_outline_for_model(input, output, budget)
    }

    pub fn execute_search_tool(&self, value: serde_json::Value) -> Result<String, ToolError> {
        let input: ToolSearchRequest = serde_json::from_value(value)
            .map_err(|error| ToolError::new(format!("invalid tool input JSON: {error}")))?;
        let (pending_mcp_servers, mcp_degraded) =
            self.mcp_state.as_ref().map_or((None, None), |state| {
                let state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (state.pending_servers(), state.degraded_report())
            });
        let usable = self.policy.as_ref().map(|policy| {
            self.tool_registry
                .definitions(self.allowed_tools.as_ref())
                .iter()
                .filter(|tool| !policy.refuses_every_call(&tool.name))
                .map(|tool| canonical_allowed_tool_name(&tool.name))
                .collect::<AllowedToolSet>()
        });
        let found = self.tool_registry.search(
            &input.query,
            input.max_results.unwrap_or(5),
            usable.as_ref().or(self.allowed_tools.as_ref()),
            pending_mcp_servers,
            mcp_degraded,
        );
        // The matches are loaded: sent in full from the
        // next request on, and described here so they can be called now.
        let usable = found
            .matches
            .iter()
            .map(|name| canonical_allowed_tool_name(name))
            .collect::<AllowedToolSet>();
        let loaded = if usable.is_empty() {
            Vec::new()
        } else {
            LOADED_TOOLS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend(usable.iter().cloned());
            self.tool_registry.definitions(Some(&usable))
        };
        let mut result =
            serde_json::to_value(&found).map_err(|error| ToolError::new(error.to_string()))?;
        if !loaded.is_empty() {
            result["loaded"] = json!(loaded
                .iter()
                .map(|tool| json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                }))
                .collect::<Vec<_>>());
        }
        serde_json::to_string_pretty(&result).map_err(|error| ToolError::new(error.to_string()))
    }

    pub fn execute_runtime_tool(
        &self,
        tool_name: &str,
        value: serde_json::Value,
    ) -> Result<String, ToolError> {
        let Some(mcp_state) = &self.mcp_state else {
            return Err(ToolError::new(format!(
                "runtime tool `{tool_name}` is unavailable without configured MCP servers"
            )));
        };
        run_mcp_tool(mcp_state, tool_name, value)
    }
}

/// Runs one MCP runtime tool (a server tool or the MCP wrapper tools) on
/// the session's MCP state.
pub fn run_mcp_tool(
    mcp_state: &Mutex<RuntimeMcpState>,
    tool_name: &str,
    value: serde_json::Value,
) -> Result<String, ToolError> {
    {
        let mut mcp_state = mcp_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        match tool_name {
            "MCPTool" => {
                let input: McpToolRequest = serde_json::from_value(value)
                    .map_err(|error| ToolError::new(format!("invalid tool input JSON: {error}")))?;
                let qualified_name = input
                    .qualified_name
                    .or(input.tool)
                    .ok_or_else(|| ToolError::new("missing required field `qualifiedName`"))?;
                mcp_state.call_tool(&qualified_name, input.arguments)
            }
            "ListMcpResourcesTool" => {
                let input: ListMcpResourcesRequest = serde_json::from_value(value)
                    .map_err(|error| ToolError::new(format!("invalid tool input JSON: {error}")))?;
                match input.server {
                    Some(server_name) => mcp_state.list_resources_for_server(&server_name),
                    None => mcp_state.list_resources_for_all_servers(),
                }
            }
            "SubscribeMcpResource" => {
                let server = value
                    .get("server")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| ToolError::new("missing required field `server`"))?;
                let uri = value
                    .get("uri")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| ToolError::new("missing required field `uri`"))?;
                let unsubscribe = value
                    .get("unsubscribe")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                mcp_state.subscribe_resource(server, uri, unsubscribe)
            }
            "ReadMcpResourceTool" => {
                let input: ReadMcpResourceRequest = serde_json::from_value(value)
                    .map_err(|error| ToolError::new(format!("invalid tool input JSON: {error}")))?;
                mcp_state.read_resource(&input.server, &input.uri)
            }
            _ => mcp_state.call_tool(tool_name, Some(value)),
        }
    }
}

impl CliToolExecutor {
    /// The Skill tool on `server:name`, when `server` is an MCP server: the
    /// server's prompt is the skill.
    fn mcp_skill(
        &self,
        tool_name: &str,
        value: &serde_json::Value,
    ) -> Option<Result<String, ToolError>> {
        if tool_name != "Skill" {
            return None;
        }
        let skill = value.get("skill")?.as_str()?;
        let (server, name) = skill.trim_start_matches('/').split_once(':')?;
        let mcp_state = self.mcp_state.as_ref()?;
        let mut state = mcp_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.server_names().iter().any(|known| known == server) {
            return None;
        }
        let args = value
            .get("args")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        Some(state.get_prompt(server, name, args).map(|prompt| {
            serde_json::to_string_pretty(&json!({
                "skill": skill,
                "source": format!("mcp server {server}"),
                "args": args,
                "prompt": prompt,
            }))
            .unwrap_or(prompt)
        }))
    }
}

impl ToolExecutor for CliToolExecutor {
    fn execute(&mut self, tool_name: &str, input: &str) -> Result<String, ToolError> {
        self.run_call(tool_name, input)
    }
}

impl CliToolExecutor {
    /// One call, as [`ToolExecutor::execute`] runs it; through a shared
    /// reference so the engine can run calls at the same time.
    pub fn run_call(&self, tool_name: &str, input: &str) -> Result<String, ToolError> {
        let _timer = self.emit_output.then(step_stats::ToolTimer::start);
        let tool_name = &self.resolve_tool_name(tool_name);
        self.check_allowed(tool_name)?;
        if let Some((offset, next_input)) = self.next_page_instead(tool_name, input) {
            let page = self.run_call(tool_name, &next_input)?;
            return Ok(format!(
                "[You asked for this file from the start again, right after reading a page \
                 of it that was cut. This is the next page (offset={offset}); pass `offset` \
                 yourself to read a particular part, or offset=0 for the start.]\n{page}"
            ));
        }
        let value: serde_json::Value = serde_json::from_str(input)
            .map_err(|error| ToolError::new(format!("invalid tool input JSON: {error}")))?;
        if let Some(result) = self.mcp_skill(tool_name, &value) {
            return self.report_result(tool_name, input, result);
        }
        if tool_name == "AskUserQuestion" && runtime::is_autonomous() {
            return self.report_result(tool_name, input, Ok(runtime::NOBODY_ANSWERS.to_string()));
        }
        if tool_name == "AskUserQuestion" && front().is_app() {
            return self.report_result(
                tool_name,
                input,
                front().ask_user(&value).map_err(ToolError::new),
            );
        }
        if tool_name == "AskUserQuestion" && self.emit_output {
            return front().ask_user(&value).map_err(ToolError::new);
        }
        if self.emit_output {
            front().activity(Activity::Tool {
                name: tool_name,
                input,
            });
            front().working(&format!("running {tool_name}"));
        }
        let result = if tool_name == "ToolSearch" {
            self.execute_search_tool(value)
        } else if self.tool_registry.has_runtime_tool(tool_name) {
            self.execute_runtime_tool(tool_name, value)
        } else {
            self.tool_registry
                .execute(tool_name, &value)
                .map_err(ToolError::new)
        };
        front().working_done();
        front().activity_done();
        self.report_result(tool_name, input, result)
    }
}
