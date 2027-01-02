//! One ene chat without a terminal: what the terminal REPL, `ene
//! desktop-agent` (the web app) and `ene acp serve` (editors) share.
//!
//! [`Chat`] is the session with its runtime and settings; [`turns`] runs
//! its turns on `ene-engine`. Nothing here may draw or read keys: what has
//! to reach the user goes through [`front_end::FrontEnd`], which each front
//! end implements and [`front_end::set`]s before it makes a chat.

#![allow(
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::too_many_lines,
    clippy::uninlined_format_args,
    clippy::unnecessary_wraps
)]

pub mod approvals;
pub mod background;
pub mod chat;
pub mod config;
pub mod cost;
pub mod execution;
pub mod front_end;
mod hook_judge;
pub mod inspect;
pub mod learning;
pub mod limits;
pub mod mcp_state;
pub mod model_routing;
pub mod output_style;
mod project_approvals;
pub mod provider_client;
pub mod provider_recovery;
mod quiet_progress;
pub mod runtime_build;
pub mod session_hooks;
pub mod sessions;
pub mod side_questions;
pub mod spending;
pub mod step_stats;
pub mod tool_executor;
pub mod tool_results;
pub mod turn_checks;
pub mod turns;
pub mod usage_log;

pub use chat::Chat;
pub use config::*;
pub use front_end::front;
pub use mcp_state::*;
pub use model_routing::*;
pub use output_style::*;
pub use provider_client::AnthropicRuntimeClient;
pub use runtime_build::*;
pub use sessions::*;
pub use side_questions::*;
pub use tool_executor::CliToolExecutor;
pub use tool_results::*;
pub use turn_checks::*;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use api::{
    detect_provider_kind, model_family_identity_for, resolve_startup_auth_source, AnthropicClient,
    AuthSource, ImageSource, InputContentBlock, InputMessage, MessageRequest, OutputContentBlock,
    PromptCache, ProviderClient as ApiProviderClient, ProviderKind, ToolDefinition,
    ToolResultContentBlock,
};
use log::debug;
use plugins::{PluginHooks, PluginManager, PluginManagerConfig, PluginRegistry};
use runtime::{
    load_system_prompt, ApiClient, ConfigLoader, ContentBlock, ConversationMessage,
    ConversationRuntime, McpServerManager, McpTool, MessageRole, PermissionMode, PermissionPolicy,
    Session, ToolError, ToolExecutor,
};
use serde::Deserialize;
use serde_json::json;
use tools::{canonical_allowed_tool_name, GlobalToolRegistry, RuntimeToolDefinition};
