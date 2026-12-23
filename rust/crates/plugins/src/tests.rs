use super::*;

fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    env_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time should be after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("plugins-{label}-{nanos}"))
}

#[test]
fn env_guard_recovers_after_poisoning() {
    let poisoned = std::thread::spawn(|| {
        let _guard = env_guard();
        panic!("poison env lock");
    })
    .join();
    assert!(poisoned.is_err(), "poisoning thread should panic");

    let _guard = env_guard();
}

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent dir");
    }
    fs::write(path, contents).expect("write file");
}

fn write_loader_plugin(root: &Path) {
    write_file(
        root.join("hooks").join("pre.sh").as_path(),
        "#!/bin/sh\nprintf 'pre'\n",
    );
    write_file(
        root.join("tools").join("echo-tool.sh").as_path(),
        "#!/bin/sh\ncat\n",
    );
    write_file(
        root.join("commands").join("sync.sh").as_path(),
        "#!/bin/sh\nprintf 'sync'\n",
    );
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "loader-demo",
  "version": "1.2.3",
  "description": "Manifest loader test plugin",
  "permissions": ["read", "write"],
  "hooks": {
    "PreToolUse": ["./hooks/pre.sh"]
  },
  "tools": [
    {
      "name": "echo_tool",
      "description": "Echoes JSON input",
      "inputSchema": {
        "type": "object"
      },
      "command": "./tools/echo-tool.sh",
      "requiredPermission": "workspace-write"
    }
  ],
  "commands": [
    {
      "name": "sync",
      "description": "Sync command",
      "command": "./commands/sync.sh"
    }
  ]
}"#,
    );
}

fn write_external_plugin(root: &Path, name: &str, version: &str) {
    write_file(
        root.join("hooks").join("pre.sh").as_path(),
        "#!/bin/sh\nprintf 'pre'\n",
    );
    write_file(
        root.join("hooks").join("post.sh").as_path(),
        "#!/bin/sh\nprintf 'post'\n",
    );
    write_file(
            root.join(MANIFEST_RELATIVE_PATH).as_path(),
            format!(
                "{{\n  \"name\": \"{name}\",\n  \"version\": \"{version}\",\n  \"description\": \"test plugin\",\n  \"hooks\": {{\n    \"PreToolUse\": [\"./hooks/pre.sh\"],\n    \"PostToolUse\": [\"./hooks/post.sh\"]\n  }}\n}}"
            )
            .as_str(),
        );
}

fn write_broken_plugin(root: &Path, name: &str) {
    write_file(
            root.join(MANIFEST_RELATIVE_PATH).as_path(),
            format!(
                "{{\n  \"name\": \"{name}\",\n  \"version\": \"1.0.0\",\n  \"description\": \"broken plugin\",\n  \"hooks\": {{\n    \"PreToolUse\": [\"./hooks/missing.sh\"]\n  }}\n}}"
            )
            .as_str(),
        );
}

fn write_directory_path_plugin(root: &Path, name: &str) {
    fs::create_dir_all(root.join("hooks").join("pre-dir")).expect("hook dir");
    fs::create_dir_all(root.join("tools").join("tool-dir")).expect("tool dir");
    fs::create_dir_all(root.join("commands").join("sync-dir")).expect("command dir");
    fs::create_dir_all(root.join("lifecycle").join("init-dir")).expect("lifecycle dir");
    write_file(
            root.join(MANIFEST_FILE_NAME).as_path(),
            format!(
                "{{\n  \"name\": \"{name}\",\n  \"version\": \"1.0.0\",\n  \"description\": \"directory path plugin\",\n  \"hooks\": {{\n    \"PreToolUse\": [\"./hooks/pre-dir\"]\n  }},\n  \"lifecycle\": {{\n    \"Init\": [\"./lifecycle/init-dir\"]\n  }},\n  \"tools\": [\n    {{\n      \"name\": \"dir_tool\",\n      \"description\": \"Directory tool\",\n      \"inputSchema\": {{\"type\": \"object\"}},\n      \"command\": \"./tools/tool-dir\"\n    }}\n  ],\n  \"commands\": [\n    {{\n      \"name\": \"sync\",\n      \"description\": \"Directory command\",\n      \"command\": \"./commands/sync-dir\"\n    }}\n  ]\n}}"
            )
            .as_str(),
        );
}

fn write_broken_failure_hook_plugin(root: &Path, name: &str) {
    write_file(
            root.join(MANIFEST_RELATIVE_PATH).as_path(),
            format!(
                "{{\n  \"name\": \"{name}\",\n  \"version\": \"1.0.0\",\n  \"description\": \"broken plugin\",\n  \"hooks\": {{\n    \"PostToolUseFailure\": [\"./hooks/missing-failure.sh\"]\n  }}\n}}"
            )
            .as_str(),
        );
}

fn write_lifecycle_plugin(root: &Path, name: &str, version: &str) -> PathBuf {
    let log_path = root.join("lifecycle.log");
    write_file(
        root.join("lifecycle").join("init.sh").as_path(),
        "#!/bin/sh\nprintf 'init\\n' >> lifecycle.log\n",
    );
    write_file(
        root.join("lifecycle").join("shutdown.sh").as_path(),
        "#!/bin/sh\nprintf 'shutdown\\n' >> lifecycle.log\n",
    );
    write_file(
            root.join(MANIFEST_RELATIVE_PATH).as_path(),
            format!(
                "{{\n  \"name\": \"{name}\",\n  \"version\": \"{version}\",\n  \"description\": \"lifecycle plugin\",\n  \"lifecycle\": {{\n    \"Init\": [\"./lifecycle/init.sh\"],\n    \"Shutdown\": [\"./lifecycle/shutdown.sh\"]\n  }}\n}}"
            )
            .as_str(),
        );
    log_path
}

fn write_tool_plugin(root: &Path, name: &str, version: &str) {
    write_tool_plugin_with_name(root, name, version, "plugin_echo");
}

fn write_tool_plugin_with_name(root: &Path, name: &str, version: &str, tool_name: &str) {
    let script_path = root.join("tools").join("echo-json.sh");
    write_file(
            &script_path,
            "#!/bin/sh\nINPUT=$(cat)\nprintf '{\"plugin\":\"%s\",\"tool\":\"%s\",\"input\":%s}\\n' \"$ENE_PLUGIN_ID\" \"$ENE_TOOL_NAME\" \"$INPUT\"\n",
        );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(&script_path).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&script_path, permissions).expect("chmod");
    }
    write_file(
            root.join(MANIFEST_RELATIVE_PATH).as_path(),
            format!(
                "{{\n  \"name\": \"{name}\",\n  \"version\": \"{version}\",\n  \"description\": \"tool plugin\",\n  \"tools\": [\n    {{\n      \"name\": \"{tool_name}\",\n      \"description\": \"Echo JSON input\",\n      \"inputSchema\": {{\"type\": \"object\", \"properties\": {{\"message\": {{\"type\": \"string\"}}}}, \"required\": [\"message\"], \"additionalProperties\": false}},\n      \"command\": \"./tools/echo-json.sh\",\n      \"requiredPermission\": \"workspace-write\"\n    }}\n  ]\n}}"
            )
            .as_str(),
        );
}

fn write_bundled_plugin(root: &Path, name: &str, version: &str, default_enabled: bool) {
    write_file(
            root.join(MANIFEST_RELATIVE_PATH).as_path(),
            format!(
                "{{\n  \"name\": \"{name}\",\n  \"version\": \"{version}\",\n  \"description\": \"bundled plugin\",\n  \"defaultEnabled\": {}\n}}",
                if default_enabled { "true" } else { "false" }
            )
            .as_str(),
        );
}

fn load_enabled_plugins(path: &Path) -> BTreeMap<String, bool> {
    let contents = fs::read_to_string(path).expect("settings should exist");
    let root: Value = serde_json::from_str(&contents).expect("settings json");
    root.get("enabledPlugins")
        .and_then(Value::as_object)
        .map(|enabled_plugins| {
            enabled_plugins
                .iter()
                .map(|(plugin_id, value)| {
                    (
                        plugin_id.clone(),
                        value.as_bool().expect("plugin state should be a bool"),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn load_plugin_from_directory_validates_required_fields() {
    let _guard = env_guard();
    let root = temp_dir("manifest-required");
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{"name":"","version":"1.0.0","description":"desc"}"#,
    );

    let error = load_plugin_from_directory(&root).expect_err("empty name should fail");
    assert!(error.to_string().contains("name cannot be empty"));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_reads_root_manifest_and_validates_entries() {
    let _guard = env_guard();
    let root = temp_dir("manifest-root");
    write_loader_plugin(&root);

    let manifest = load_plugin_from_directory(&root).expect("manifest should load");
    assert_eq!(manifest.name, "loader-demo");
    assert_eq!(manifest.version, "1.2.3");
    assert_eq!(
        manifest
            .permissions
            .iter()
            .map(|permission| permission.as_str())
            .collect::<Vec<_>>(),
        vec!["read", "write"]
    );
    assert_eq!(manifest.hooks.pre_tool_use, vec!["./hooks/pre.sh"]);
    assert_eq!(manifest.tools.len(), 1);
    assert_eq!(manifest.tools[0].name, "echo_tool");
    assert_eq!(
        manifest.tools[0].required_permission,
        PluginToolPermission::WorkspaceWrite
    );
    assert_eq!(manifest.commands.len(), 1);
    assert_eq!(manifest.commands[0].name, "sync");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_supports_packaged_manifest_path() {
    let _guard = env_guard();
    let root = temp_dir("manifest-packaged");
    write_external_plugin(&root, "packaged-demo", "1.0.0");

    let manifest = load_plugin_from_directory(&root).expect("packaged manifest should load");
    assert_eq!(manifest.name, "packaged-demo");
    assert!(manifest.tools.is_empty());
    assert!(manifest.commands.is_empty());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_defaults_optional_fields() {
    let _guard = env_guard();
    let root = temp_dir("manifest-defaults");
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "minimal",
  "version": "0.1.0",
  "description": "Minimal manifest"
}"#,
    );

    let manifest = load_plugin_from_directory(&root).expect("minimal manifest should load");
    assert!(manifest.permissions.is_empty());
    assert!(manifest.hooks.is_empty());
    assert!(manifest.tools.is_empty());
    assert!(manifest.commands.is_empty());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_rejects_duplicate_permissions_and_commands() {
    let _guard = env_guard();
    let root = temp_dir("manifest-duplicates");
    write_file(
        root.join("commands").join("sync.sh").as_path(),
        "#!/bin/sh\nprintf 'sync'\n",
    );
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "duplicate-manifest",
  "version": "1.0.0",
  "description": "Duplicate validation",
  "permissions": ["read", "read"],
  "commands": [
    {"name": "sync", "description": "Sync one", "command": "./commands/sync.sh"},
    {"name": "sync", "description": "Sync two", "command": "./commands/sync.sh"}
  ]
}"#,
    );

    let error = load_plugin_from_directory(&root).expect_err("duplicates should fail");
    match error {
        PluginError::ManifestValidation(errors) => {
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::DuplicatePermission { permission }
                if permission == "read"
            )));
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::DuplicateEntry { kind, name }
                if *kind == "command" && name == "sync"
            )));
        }
        other => panic!("expected manifest validation errors, got {other}"),
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_rejects_claude_code_manifest_contracts_with_guidance() {
    let root = temp_dir("manifest-claude-code-contract");
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "oh-my-claudecode",
  "version": "4.10.2",
  "description": "Claude Code plugin manifest",
  "hooks": {
    "SessionStart": ["scripts/session-start.mjs"]
  },
  "agents": ["agents/*.md"],
  "commands": ["commands/**/*.md"],
  "skills": "./skills/",
  "mcpServers": "./.mcp.json"
}"#,
    );

    let error = load_plugin_from_directory(&root)
        .expect_err("Claude Code plugin manifest should fail with guidance");
    let rendered = error.to_string();
    assert!(rendered.contains("field `skills` uses the Claude Code plugin contract"));
    assert!(rendered.contains("field `mcpServers` uses the Claude Code plugin contract"));
    assert!(rendered.contains("field `agents` uses the Claude Code plugin contract"));
    assert!(rendered.contains("field `commands` uses Claude Code-style directory globs"));
    assert!(rendered.contains("hook `SessionStart` uses the Claude Code lifecycle contract"));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_rejects_missing_tool_or_command_paths() {
    let root = temp_dir("manifest-paths");
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "missing-paths",
  "version": "1.0.0",
  "description": "Missing path validation",
  "tools": [
    {
      "name": "tool_one",
      "description": "Missing tool script",
      "inputSchema": {"type": "object"},
      "command": "./tools/missing.sh"
    }
  ]
}"#,
    );

    let error = load_plugin_from_directory(&root).expect_err("missing paths should fail");
    assert!(error.to_string().contains("does not exist"));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_rejects_missing_lifecycle_paths() {
    // given
    let root = temp_dir("manifest-lifecycle-paths");
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "missing-lifecycle-paths",
  "version": "1.0.0",
  "description": "Missing lifecycle path validation",
  "lifecycle": {
    "Init": ["./lifecycle/init.sh"],
    "Shutdown": ["./lifecycle/shutdown.sh"]
  }
}"#,
    );

    // when
    let error = load_plugin_from_directory(&root).expect_err("missing lifecycle paths should fail");

    // then
    match error {
        PluginError::ManifestValidation(errors) => {
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::MissingPath { kind, path }
                if *kind == "lifecycle command"
                    && path.ends_with(Path::new("lifecycle/init.sh"))
            )));
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::MissingPath { kind, path }
                if *kind == "lifecycle command"
                    && path.ends_with(Path::new("lifecycle/shutdown.sh"))
            )));
        }
        other => panic!("expected manifest validation errors, got {other}"),
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_rejects_directory_command_paths() {
    // given
    let root = temp_dir("manifest-directory-paths");
    write_directory_path_plugin(&root, "directory-paths");

    // when
    let error = load_plugin_from_directory(&root).expect_err("directory command paths should fail");

    // then
    match error {
        PluginError::ManifestValidation(errors) => {
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::PathIsDirectory { kind, path }
                if *kind == "hook" && path.ends_with(Path::new("hooks/pre-dir"))
            )));
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::PathIsDirectory { kind, path }
                if *kind == "lifecycle command"
                    && path.ends_with(Path::new("lifecycle/init-dir"))
            )));
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::PathIsDirectory { kind, path }
                if *kind == "tool" && path.ends_with(Path::new("tools/tool-dir"))
            )));
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::PathIsDirectory { kind, path }
                if *kind == "command" && path.ends_with(Path::new("commands/sync-dir"))
            )));
        }
        other => panic!("expected manifest validation errors, got {other}"),
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_rejects_invalid_permissions() {
    let root = temp_dir("manifest-invalid-permissions");
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "invalid-permissions",
  "version": "1.0.0",
  "description": "Invalid permission validation",
  "permissions": ["admin"]
}"#,
    );

    let error = load_plugin_from_directory(&root).expect_err("invalid permissions should fail");
    match error {
        PluginError::ManifestValidation(errors) => {
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::InvalidPermission { permission }
                if permission == "admin"
            )));
        }
        other => panic!("expected manifest validation errors, got {other}"),
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_rejects_invalid_tool_required_permission() {
    let root = temp_dir("manifest-invalid-tool-permission");
    write_file(
        root.join("tools").join("echo.sh").as_path(),
        "#!/bin/sh\ncat\n",
    );
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "invalid-tool-permission",
  "version": "1.0.0",
  "description": "Invalid tool permission validation",
  "tools": [
    {
      "name": "echo_tool",
      "description": "Echo tool",
      "inputSchema": {"type": "object"},
      "command": "./tools/echo.sh",
      "requiredPermission": "admin"
    }
  ]
}"#,
    );

    let error = load_plugin_from_directory(&root).expect_err("invalid tool permission should fail");
    match error {
        PluginError::ManifestValidation(errors) => {
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::InvalidToolRequiredPermission {
                    tool_name,
                    permission
                } if tool_name == "echo_tool" && permission == "admin"
            )));
        }
        other => panic!("expected manifest validation errors, got {other}"),
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn load_plugin_from_directory_accumulates_multiple_validation_errors() {
    let root = temp_dir("manifest-multi-error");
    write_file(
        root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "",
  "version": "1.0.0",
  "description": "",
  "permissions": ["admin"],
  "commands": [
    {"name": "", "description": "", "command": "./commands/missing.sh"}
  ]
}"#,
    );

    let error =
        load_plugin_from_directory(&root).expect_err("multiple manifest errors should fail");
    match error {
        PluginError::ManifestValidation(errors) => {
            assert!(errors.len() >= 4);
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::EmptyField { field } if *field == "name"
            )));
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::EmptyField { field }
                if *field == "description"
            )));
            assert!(errors.iter().any(|error| matches!(
                error,
                PluginManifestValidationError::InvalidPermission { permission }
                if permission == "admin"
            )));
        }
        other => panic!("expected manifest validation errors, got {other}"),
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn discovers_builtin_and_bundled_plugins() {
    let _guard = env_guard();
    let manager = PluginManager::new(PluginManagerConfig::new(temp_dir("discover")));
    let plugins = manager.list_plugins().expect("plugins should list");
    assert!(plugins
        .iter()
        .any(|plugin| plugin.metadata.kind == PluginKind::Builtin));
    assert!(plugins
        .iter()
        .any(|plugin| plugin.metadata.kind == PluginKind::Bundled));
}

#[test]
fn an_install_is_reviewed_before_anything_is_installed() {
    let _guard = env_guard();
    let config_home = temp_dir("review-home");
    let source_root = temp_dir("review-source");
    write_tool_plugin(&source_root, "tooly", "1.0.0");
    let mut manager = PluginManager::new(PluginManagerConfig::new(&config_home));

    let mut seen = Vec::new();
    let refused = manager.install_with(source_root.to_str().unwrap(), &mut |review| {
        seen.push(review.clone());
        false
    });
    assert!(refused.unwrap_err().to_string().contains("cancelled"));
    let review = &seen[0];
    assert_eq!(review.name, "tooly");
    assert_eq!(review.runs.len(), 1, "{:?}", review.runs);
    assert!(review.runs[0].contains("echo-json.sh") && review.runs[0].contains("plugin_echo"));
    assert!(review
        .warning
        .as_deref()
        .unwrap()
        .contains("outside ene's sandbox"));
    // Nothing was installed.
    assert!(!manager
        .list_plugins()
        .unwrap()
        .iter()
        .any(|plugin| plugin.metadata.name == "tooly"));

    let installed = manager.install_with(source_root.to_str().unwrap(), &mut |_| true);
    assert_eq!(installed.unwrap().plugin_id, "tooly@external");
    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn plugins_allow_limits_what_installs_and_loads() {
    let _guard = env_guard();
    let config_home = temp_dir("allow-home");
    let source_root = temp_dir("allow-source");
    write_external_plugin(&source_root, "demo", "1.0.0");

    // Installed while nothing restricted it, then the list is set.
    PluginManager::new(PluginManagerConfig::new(&config_home))
        .install(source_root.to_str().unwrap())
        .unwrap();
    // Enabled in settings: only the allow list can keep it from loading.
    let mut config = PluginManagerConfig::new(&config_home);
    config
        .enabled_plugins
        .insert("demo@external".to_string(), true);
    config.allow = Some(vec!["other".to_string()]);
    let mut manager = PluginManager::new(config);
    let demo = manager
        .list_plugins()
        .unwrap()
        .into_iter()
        .find(|plugin| plugin.metadata.id == "demo@external")
        .unwrap();
    assert!(!demo.enabled, "a plugin not in plugins.allow must not load");
    let error = manager.install(source_root.to_str().unwrap()).unwrap_err();
    assert!(error.to_string().contains("plugins.allow"), "{error}");

    let mut config = PluginManagerConfig::new(&config_home);
    config
        .enabled_plugins
        .insert("demo@external".to_string(), true);
    config.allow = Some(vec!["demo".to_string()]);
    let manager = PluginManager::new(config);
    assert!(manager
        .list_plugins()
        .unwrap()
        .iter()
        .any(|plugin| plugin.metadata.id == "demo@external" && plugin.enabled));
    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn the_install_policy_can_block_or_warn() {
    let _guard = env_guard();
    let config_home = temp_dir("policy-home");
    let source_root = temp_dir("policy-source");
    write_external_plugin(&source_root, "demo", "1.0.0");
    let manager_with = |policy: &str| {
        let mut config = PluginManagerConfig::new(&config_home);
        config.install_policy = Some(policy.to_string());
        PluginManager::new(config)
    };

    // The policy reads the review on stdin.
    let error = manager_with(r#"grep -q '"name":"demo"' && echo 'block: not vetted'"#)
        .install(source_root.to_str().unwrap())
        .unwrap_err();
    assert!(error.to_string().contains("not vetted"), "{error}");

    let mut warning = None;
    manager_with("cat >/dev/null; echo 'warn: unsigned'")
        .install_with(source_root.to_str().unwrap(), &mut |review| {
            warning.clone_from(&review.warning);
            true
        })
        .unwrap();
    assert_eq!(warning.as_deref(), Some("unsigned"));

    // A policy that fails, or answers something else, blocks.
    assert!(manager_with("exit 3")
        .install(source_root.to_str().unwrap())
        .is_err());
    assert!(manager_with("echo maybe")
        .install(source_root.to_str().unwrap())
        .is_err());
    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn installs_enables_updates_and_uninstalls_external_plugins() {
    let _guard = env_guard();
    let config_home = temp_dir("home");
    let source_root = temp_dir("source");
    write_external_plugin(&source_root, "demo", "1.0.0");

    let mut manager = PluginManager::new(PluginManagerConfig::new(&config_home));
    let install = manager
        .install(source_root.to_str().expect("utf8 path"))
        .expect("install should succeed");
    assert_eq!(install.plugin_id, "demo@external");
    assert!(manager
        .list_plugins()
        .expect("list plugins")
        .iter()
        .any(|plugin| plugin.metadata.id == "demo@external" && plugin.enabled));

    let hooks = manager.aggregated_hooks().expect("hooks should aggregate");
    assert_eq!(hooks.pre_tool_use.len(), 1);
    assert!(hooks.pre_tool_use[0].contains("pre.sh"));

    manager
        .disable("demo@external")
        .expect("disable should work");
    assert!(manager
        .aggregated_hooks()
        .expect("hooks after disable")
        .is_empty());
    manager.enable("demo@external").expect("enable should work");

    write_external_plugin(&source_root, "demo", "2.0.0");
    let update = manager.update("demo@external").expect("update should work");
    assert_eq!(update.old_version, "1.0.0");
    assert_eq!(update.new_version, "2.0.0");

    manager
        .uninstall("demo@external")
        .expect("uninstall should work");
    assert!(!manager
        .list_plugins()
        .expect("list plugins")
        .iter()
        .any(|plugin| plugin.metadata.id == "demo@external"));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn auto_installs_bundled_plugins_into_the_registry() {
    let _guard = env_guard();
    let config_home = temp_dir("bundled-home");
    let bundled_root = temp_dir("bundled-root");
    write_bundled_plugin(&bundled_root.join("starter"), "starter", "0.1.0", false);

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    let manager = PluginManager::new(config);

    let installed = manager
        .list_installed_plugins()
        .expect("bundled plugins should auto-install");
    assert!(installed.iter().any(|plugin| {
        plugin.metadata.id == "starter@bundled"
            && plugin.metadata.kind == PluginKind::Bundled
            && !plugin.enabled
    }));

    let registry = manager.load_registry().expect("registry should exist");
    let record = registry
        .plugins
        .get("starter@bundled")
        .expect("bundled plugin should be recorded");
    assert_eq!(record.kind, PluginKind::Bundled);
    assert!(record.install_path.exists());

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn default_bundled_root_loads_repo_bundles_as_installed_plugins() {
    let _guard = env_guard();
    let config_home = temp_dir("default-bundled-home");

    // Use the repo bundled path explicitly so the test is reliable regardless
    // of where the binary runs from.
    let repo_bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bundled");
    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(repo_bundled.clone());
    let manager = PluginManager::new(config);

    if repo_bundled.exists() {
        let installed = manager
            .list_installed_plugins()
            .expect("bundled plugins should auto-install from repo path");
        assert!(installed
            .iter()
            .any(|plugin| plugin.metadata.id == "example-bundled@bundled"));
        assert!(installed
            .iter()
            .any(|plugin| plugin.metadata.id == "sample-hooks@bundled"));
    }

    let _ = fs::remove_dir_all(config_home);
}

#[test]
fn default_bundled_root_is_not_blindly_cargo_manifest_dir() {
    // Verify that bundled_root() no longer unconditionally returns
    // CARGO_MANIFEST_DIR/bundled.  The returned path must either exist
    // (a valid runtime or dev location was found) OR differ from the
    // compile-time source path (a runtime-relative default was chosen).
    let resolved = PluginManager::bundled_root();
    let compile_time_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bundled");

    // If the compile-time path does not exist (e.g. installed binary running
    // outside the source tree), the resolved path must NOT be the CARGO_MANIFEST_DIR
    // path, because that would re-introduce the original bug.
    if !compile_time_path.exists() {
        assert_ne!(
            resolved, compile_time_path,
            "bundled_root() must not fall back to CARGO_MANIFEST_DIR when that path \
                 does not exist — this would regress the root-owned-dir permission bug"
        );
    }
    // Either the path exists (dev scenario) or we got a runtime-relative path.
    // Either way the function should not panic or return an obviously wrong value.
    assert!(
        !resolved.as_os_str().is_empty(),
        "bundled_root() should return a non-empty path"
    );
}

#[test]
fn override_bundled_root_is_used_exactly() {
    let _guard = env_guard();
    let config_home = temp_dir("override-bundled-home");
    let bundled_root = temp_dir("override-bundled-root");
    write_bundled_plugin(
        &bundled_root.join("override-plugin"),
        "override-plugin",
        "1.0.0",
        false,
    );

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    let manager = PluginManager::new(config);

    let installed = manager
        .list_installed_plugins()
        .expect("override bundled_root should be used");
    assert!(
        installed
            .iter()
            .any(|plugin| plugin.metadata.id == "override-plugin@bundled"),
        "only the override bundled root should be scanned, not CARGO_MANIFEST_DIR"
    );

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn explicit_nonexistent_bundled_root_does_not_fail() {
    // When bundled_root is explicitly configured to a path that does not exist,
    // plugin list should succeed with an empty bundled section rather than
    // returning an error (discover_plugin_dirs treats NotFound as empty).
    let _guard = env_guard();
    let config_home = temp_dir("missing-bundled-home");

    let nonexistent = temp_dir("nonexistent-bundled-XXXXXXXX");
    assert!(
        !nonexistent.exists(),
        "test precondition: path must not exist"
    );

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(nonexistent);
    let manager = PluginManager::new(config);

    // Should succeed with zero bundled plugins, not crash with ENOENT.
    let result = manager.list_installed_plugins();
    assert!(
        result.is_ok(),
        "nonexistent explicit bundled root should not fail: {result:?}"
    );
    let installed = result.unwrap();
    assert!(
        installed
            .iter()
            .all(|p| p.metadata.kind != PluginKind::Bundled),
        "no bundled plugins should be installed when bundled root path does not exist"
    );

    let _ = fs::remove_dir_all(config_home);
}

#[test]
fn no_bundled_root_config_uses_auto_detection_without_panic() {
    // When bundled_root is not set (None), auto-detection runs.  The resolved
    // path should either exist (dev environment) or be a runtime-relative path
    // that doesn't cause a panic or EACCES crash.
    let _guard = env_guard();
    let config_home = temp_dir("auto-detect-bundled-home");

    // No bundled_root set — forces auto-detection in bundled_root().
    let config = PluginManagerConfig::new(&config_home);
    let manager = PluginManager::new(config);

    // Should not panic or return a hard IO error.
    let result = manager.list_installed_plugins();
    assert!(
        result.is_ok(),
        "auto-detected bundled root resolution must not fail: {result:?}"
    );

    let _ = fs::remove_dir_all(config_home);
}

#[test]
fn bundled_sync_prunes_removed_bundled_registry_entries() {
    let _guard = env_guard();
    let config_home = temp_dir("bundled-prune-home");
    let bundled_root = temp_dir("bundled-prune-root");
    let stale_install_path = config_home
        .join("plugins")
        .join("installed")
        .join("stale-bundled-external");
    write_bundled_plugin(&bundled_root.join("active"), "active", "0.1.0", false);
    write_file(
        stale_install_path.join(MANIFEST_RELATIVE_PATH).as_path(),
        r#"{
  "name": "stale",
  "version": "0.1.0",
  "description": "stale bundled plugin"
}"#,
    );

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    config.install_root = Some(config_home.join("plugins").join("installed"));
    let manager = PluginManager::new(config);

    let mut registry = InstalledPluginRegistry::default();
    registry.plugins.insert(
        "stale@bundled".to_string(),
        InstalledPluginRecord {
            kind: PluginKind::Bundled,
            id: "stale@bundled".to_string(),
            name: "stale".to_string(),
            version: "0.1.0".to_string(),
            description: "stale bundled plugin".to_string(),
            install_path: stale_install_path.clone(),
            source: PluginInstallSource::LocalPath {
                path: bundled_root.join("stale"),
            },
            installed_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        },
    );
    manager.store_registry(&registry).expect("store registry");
    manager
        .write_enabled_state("stale@bundled", Some(true))
        .expect("seed bundled enabled state");

    let installed = manager
        .list_installed_plugins()
        .expect("bundled sync should succeed");
    assert!(installed
        .iter()
        .any(|plugin| plugin.metadata.id == "active@bundled"));
    assert!(!installed
        .iter()
        .any(|plugin| plugin.metadata.id == "stale@bundled"));

    let registry = manager.load_registry().expect("load registry");
    assert!(!registry.plugins.contains_key("stale@bundled"));
    assert!(!stale_install_path.exists());

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn installed_plugin_discovery_keeps_registry_entries_outside_install_root() {
    let _guard = env_guard();
    let config_home = temp_dir("registry-fallback-home");
    let bundled_root = temp_dir("registry-fallback-bundled");
    let install_root = config_home.join("plugins").join("installed");
    let external_install_path = temp_dir("registry-fallback-external");
    write_file(
        external_install_path.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "registry-fallback",
  "version": "1.0.0",
  "description": "Registry fallback plugin"
}"#,
    );

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    config.install_root = Some(install_root.clone());
    let manager = PluginManager::new(config);

    let mut registry = InstalledPluginRegistry::default();
    registry.plugins.insert(
        "registry-fallback@external".to_string(),
        InstalledPluginRecord {
            kind: PluginKind::External,
            id: "registry-fallback@external".to_string(),
            name: "registry-fallback".to_string(),
            version: "1.0.0".to_string(),
            description: "Registry fallback plugin".to_string(),
            install_path: external_install_path.clone(),
            source: PluginInstallSource::LocalPath {
                path: external_install_path.clone(),
            },
            installed_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        },
    );
    manager.store_registry(&registry).expect("store registry");
    manager
        .write_enabled_state("stale-external@external", Some(true))
        .expect("seed stale external enabled state");

    let installed = manager
        .list_installed_plugins()
        .expect("registry fallback plugin should load");
    assert!(installed
        .iter()
        .any(|plugin| plugin.metadata.id == "registry-fallback@external"));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
    let _ = fs::remove_dir_all(external_install_path);
}

#[test]
fn installed_plugin_discovery_prunes_stale_registry_entries() {
    let _guard = env_guard();
    let config_home = temp_dir("registry-prune-home");
    let bundled_root = temp_dir("registry-prune-bundled");
    let install_root = config_home.join("plugins").join("installed");
    let missing_install_path = temp_dir("registry-prune-missing");

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    config.install_root = Some(install_root);
    let manager = PluginManager::new(config);

    let mut registry = InstalledPluginRegistry::default();
    registry.plugins.insert(
        "stale-external@external".to_string(),
        InstalledPluginRecord {
            kind: PluginKind::External,
            id: "stale-external@external".to_string(),
            name: "stale-external".to_string(),
            version: "1.0.0".to_string(),
            description: "stale external plugin".to_string(),
            install_path: missing_install_path.clone(),
            source: PluginInstallSource::LocalPath {
                path: missing_install_path.clone(),
            },
            installed_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        },
    );
    manager.store_registry(&registry).expect("store registry");

    let installed = manager
        .list_installed_plugins()
        .expect("stale registry entries should be pruned");
    assert!(!installed
        .iter()
        .any(|plugin| plugin.metadata.id == "stale-external@external"));

    let registry = manager.load_registry().expect("load registry");
    assert!(!registry.plugins.contains_key("stale-external@external"));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn persists_bundled_plugin_enable_state_across_reloads() {
    let _guard = env_guard();
    let config_home = temp_dir("bundled-state-home");
    let bundled_root = temp_dir("bundled-state-root");
    write_bundled_plugin(&bundled_root.join("starter"), "starter", "0.1.0", false);

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    let mut manager = PluginManager::new(config.clone());

    manager
        .enable("starter@bundled")
        .expect("enable bundled plugin should succeed");
    assert_eq!(
        load_enabled_plugins(&manager.settings_path()).get("starter@bundled"),
        Some(&true)
    );

    let mut reloaded_config = PluginManagerConfig::new(&config_home);
    reloaded_config.bundled_root = Some(bundled_root.clone());
    reloaded_config.enabled_plugins = load_enabled_plugins(&manager.settings_path());
    let reloaded_manager = PluginManager::new(reloaded_config);
    let reloaded = reloaded_manager
        .list_installed_plugins()
        .expect("bundled plugins should still be listed");
    assert!(reloaded
        .iter()
        .any(|plugin| { plugin.metadata.id == "starter@bundled" && plugin.enabled }));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn persists_bundled_plugin_disable_state_across_reloads() {
    let _guard = env_guard();
    let config_home = temp_dir("bundled-disabled-home");
    let bundled_root = temp_dir("bundled-disabled-root");
    write_bundled_plugin(&bundled_root.join("starter"), "starter", "0.1.0", true);

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    let mut manager = PluginManager::new(config);

    manager
        .disable("starter@bundled")
        .expect("disable bundled plugin should succeed");
    assert_eq!(
        load_enabled_plugins(&manager.settings_path()).get("starter@bundled"),
        Some(&false)
    );

    let mut reloaded_config = PluginManagerConfig::new(&config_home);
    reloaded_config.bundled_root = Some(bundled_root.clone());
    reloaded_config.enabled_plugins = load_enabled_plugins(&manager.settings_path());
    let reloaded_manager = PluginManager::new(reloaded_config);
    let reloaded = reloaded_manager
        .list_installed_plugins()
        .expect("bundled plugins should still be listed");
    assert!(reloaded
        .iter()
        .any(|plugin| { plugin.metadata.id == "starter@bundled" && !plugin.enabled }));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn validates_plugin_source_before_install() {
    let _guard = env_guard();
    let config_home = temp_dir("validate-home");
    let source_root = temp_dir("validate-source");
    write_external_plugin(&source_root, "validator", "1.0.0");
    let manager = PluginManager::new(PluginManagerConfig::new(&config_home));
    let manifest = manager
        .validate_plugin_source(source_root.to_str().expect("utf8 path"))
        .expect("manifest should validate");
    assert_eq!(manifest.name, "validator");
    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn plugin_registry_tracks_enabled_state_and_lookup() {
    let _guard = env_guard();
    let config_home = temp_dir("registry-home");
    let source_root = temp_dir("registry-source");
    write_external_plugin(&source_root, "registry-demo", "1.0.0");

    let mut manager = PluginManager::new(PluginManagerConfig::new(&config_home));
    manager
        .install(source_root.to_str().expect("utf8 path"))
        .expect("install should succeed");
    manager
        .disable("registry-demo@external")
        .expect("disable should succeed");

    let registry = manager.plugin_registry().expect("registry should build");
    let plugin = registry
        .get("registry-demo@external")
        .expect("installed plugin should be discoverable");
    assert_eq!(plugin.metadata().name, "registry-demo");
    assert!(!plugin.is_enabled());
    assert!(registry.contains("registry-demo@external"));
    assert!(!registry.contains("missing@external"));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn plugin_registry_report_collects_load_failures_without_dropping_valid_plugins() {
    let _guard = env_guard();
    // given
    let config_home = temp_dir("report-home");
    let external_root = temp_dir("report-external");
    write_external_plugin(&external_root.join("valid"), "valid-report", "1.0.0");
    write_broken_plugin(&external_root.join("broken"), "broken-report");

    let mut config = PluginManagerConfig::new(&config_home);
    config.external_dirs = vec![external_root.clone()];
    let manager = PluginManager::new(config);

    // when
    let report = manager
        .plugin_registry_report()
        .expect("report should tolerate invalid external plugins");

    // then
    assert!(report.registry().contains("valid-report@external"));
    assert_eq!(report.failures().len(), 1);
    assert_eq!(report.failures()[0].kind, PluginKind::External);
    assert!(report.failures()[0]
        .plugin_root
        .ends_with(Path::new("broken")));
    assert!(report.failures()[0]
        .error()
        .to_string()
        .contains("does not exist"));

    let error = manager
        .plugin_registry()
        .expect_err("strict registry should surface load failures");
    match error {
        PluginError::LoadFailures(failures) => {
            assert_eq!(failures.len(), 1);
            assert!(failures[0].plugin_root.ends_with(Path::new("broken")));
        }
        other => panic!("expected load failures, got {other}"),
    }

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(external_root);
}

#[test]
fn installed_plugin_registry_report_collects_load_failures_from_install_root() {
    let _guard = env_guard();
    // given
    let config_home = temp_dir("installed-report-home");
    let bundled_root = temp_dir("installed-report-bundled");
    let install_root = config_home.join("plugins").join("installed");
    write_lifecycle_plugin(&install_root.join("valid"), "installed-valid", "1.0.0");
    write_broken_plugin(&install_root.join("broken"), "installed-broken");

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    config.install_root = Some(install_root);
    let manager = PluginManager::new(config);

    // when
    let report = manager
        .installed_plugin_registry_report()
        .expect("installed report should tolerate invalid installed plugins");

    // then
    assert!(report.registry().contains("installed-valid@external"));
    let summaries = report.summaries();
    let valid = summaries
        .iter()
        .find(|summary| summary.metadata.id == "installed-valid@external")
        .expect("valid plugin summary should be present");
    assert_eq!(valid.lifecycle_state(), "disabled");
    assert_eq!(valid.lifecycle.init.len(), 1);
    assert_eq!(valid.lifecycle.shutdown.len(), 1);
    assert_eq!(report.failures().len(), 1);
    assert!(report.failures()[0]
        .plugin_root
        .ends_with(Path::new("broken")));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn rejects_plugin_sources_with_missing_hook_paths() {
    let _guard = env_guard();
    // given
    let config_home = temp_dir("broken-home");
    let source_root = temp_dir("broken-source");
    write_broken_plugin(&source_root, "broken");

    let manager = PluginManager::new(PluginManagerConfig::new(&config_home));

    // when
    let error = manager
        .validate_plugin_source(source_root.to_str().expect("utf8 path"))
        .expect_err("missing hook file should fail validation");

    // then
    assert!(error.to_string().contains("does not exist"));

    let mut manager = PluginManager::new(PluginManagerConfig::new(&config_home));
    let install_error = manager
        .install(source_root.to_str().expect("utf8 path"))
        .expect_err("install should reject invalid hook paths");
    assert!(install_error.to_string().contains("does not exist"));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn rejects_plugin_sources_with_missing_failure_hook_paths() {
    let _guard = env_guard();
    // given
    let config_home = temp_dir("broken-failure-home");
    let source_root = temp_dir("broken-failure-source");
    write_broken_failure_hook_plugin(&source_root, "broken-failure");

    let manager = PluginManager::new(PluginManagerConfig::new(&config_home));

    // when
    let error = manager
        .validate_plugin_source(source_root.to_str().expect("utf8 path"))
        .expect_err("missing failure hook file should fail validation");

    // then
    assert!(error.to_string().contains("does not exist"));

    let mut manager = PluginManager::new(PluginManagerConfig::new(&config_home));
    let install_error = manager
        .install(source_root.to_str().expect("utf8 path"))
        .expect_err("install should reject invalid failure hook paths");
    assert!(install_error.to_string().contains("does not exist"));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn plugin_registry_runs_initialize_and_shutdown_for_enabled_plugins() {
    let _guard = env_guard();
    let config_home = temp_dir("lifecycle-home");
    let source_root = temp_dir("lifecycle-source");
    let _ = write_lifecycle_plugin(&source_root, "lifecycle-demo", "1.0.0");

    let mut manager = PluginManager::new(PluginManagerConfig::new(&config_home));
    let install = manager
        .install(source_root.to_str().expect("utf8 path"))
        .expect("install should succeed");
    let log_path = install.install_path.join("lifecycle.log");

    let registry = manager.plugin_registry().expect("registry should build");
    registry.initialize().expect("init should succeed");
    registry.shutdown().expect("shutdown should succeed");

    let log = fs::read_to_string(&log_path).expect("lifecycle log should exist");
    assert_eq!(log, "init\nshutdown\n");

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn aggregates_and_executes_plugin_tools() {
    let _guard = env_guard();
    let config_home = temp_dir("tool-home");
    let source_root = temp_dir("tool-source");
    write_tool_plugin(&source_root, "tool-demo", "1.0.0");

    let mut manager = PluginManager::new(PluginManagerConfig::new(&config_home));
    manager
        .install(source_root.to_str().expect("utf8 path"))
        .expect("install should succeed");

    let tools = manager.aggregated_tools().expect("tools should aggregate");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].definition().name, "plugin_echo");
    assert_eq!(tools[0].required_permission(), "workspace-write");

    let output = tools[0]
        .execute(&serde_json::json!({ "message": "hello" }))
        .expect("plugin tool should execute");
    let payload: Value = serde_json::from_str(&output).expect("valid json");
    assert_eq!(payload["plugin"], "tool-demo@external");
    assert_eq!(payload["tool"], "plugin_echo");
    assert_eq!(payload["input"]["message"], "hello");

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(source_root);
}

#[test]
fn list_installed_plugins_scans_install_root_without_registry_entries() {
    let _guard = env_guard();
    let config_home = temp_dir("installed-scan-home");
    let bundled_root = temp_dir("installed-scan-bundled");
    let install_root = config_home.join("plugins").join("installed");
    let installed_plugin_root = install_root.join("scan-demo");
    write_file(
        installed_plugin_root.join(MANIFEST_FILE_NAME).as_path(),
        r#"{
  "name": "scan-demo",
  "version": "1.0.0",
  "description": "Scanned from install root"
}"#,
    );

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    config.install_root = Some(install_root);
    let manager = PluginManager::new(config);

    let installed = manager
        .list_installed_plugins()
        .expect("installed plugins should scan directories");
    assert!(installed
        .iter()
        .any(|plugin| plugin.metadata.id == "scan-demo@external"));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn list_installed_plugins_scans_packaged_manifests_in_install_root() {
    let _guard = env_guard();
    let config_home = temp_dir("installed-packaged-scan-home");
    let bundled_root = temp_dir("installed-packaged-scan-bundled");
    let install_root = config_home.join("plugins").join("installed");
    let installed_plugin_root = install_root.join("scan-packaged");
    write_file(
        installed_plugin_root.join(MANIFEST_RELATIVE_PATH).as_path(),
        r#"{
  "name": "scan-packaged",
  "version": "1.0.0",
  "description": "Packaged manifest in install root"
}"#,
    );

    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    config.install_root = Some(install_root);
    let manager = PluginManager::new(config);

    let installed = manager
        .list_installed_plugins()
        .expect("installed plugins should scan packaged manifests");
    assert!(installed
        .iter()
        .any(|plugin| plugin.metadata.id == "scan-packaged@external"));

    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

/// Regression test for ROADMAP #41: verify that `ENE_CONFIG_HOME` isolation prevents
/// host `~/.ene/plugins/` from bleeding into test runs.
#[test]
fn ene_config_home_isolation_prevents_host_plugin_leakage() {
    let _guard = env_guard();

    // Create a temp directory to act as our isolated ENE_CONFIG_HOME
    let config_home = temp_dir("isolated-home");
    let bundled_root = temp_dir("isolated-bundled");

    // Set ENE_CONFIG_HOME to our temp directory
    std::env::set_var("ENE_CONFIG_HOME", &config_home);

    // Create a test fixture plugin in the isolated config home
    let install_root = config_home.join("plugins").join("installed");
    let fixture_plugin_root = install_root.join("isolated-test-plugin");
    write_file(
        fixture_plugin_root.join(MANIFEST_RELATIVE_PATH).as_path(),
        r#"{
  "name": "isolated-test-plugin",
  "version": "1.0.0",
  "description": "Test fixture plugin in isolated config home"
}"#,
    );

    // Create PluginManager with isolated bundled_root - it should use the temp config_home, not host ~/.ene/
    let mut config = PluginManagerConfig::new(&config_home);
    config.bundled_root = Some(bundled_root.clone());
    let manager = PluginManager::new(config);

    // List installed plugins - should only see the test fixture, not host plugins
    let installed = manager
        .list_installed_plugins()
        .expect("installed plugins should list");

    // Verify we only see the test fixture plugin
    assert_eq!(
        installed.len(),
        1,
        "should only see the test fixture plugin, not host ~/.ene/plugins/"
    );
    assert_eq!(
        installed[0].metadata.id, "isolated-test-plugin@external",
        "should see the test fixture plugin"
    );

    // Cleanup
    std::env::remove_var("ENE_CONFIG_HOME");
    let _ = fs::remove_dir_all(config_home);
    let _ = fs::remove_dir_all(bundled_root);
}

#[test]
fn plugin_lifecycle_handles_parallel_execution() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::Arc;
    use std::thread;

    let _guard = env_guard();

    // Shared base directory for all threads
    let base_dir = temp_dir("parallel-base");

    // Track successful installations and any errors
    let success_count = Arc::new(AtomicUsize::new(0));
    let error_count = Arc::new(AtomicUsize::new(0));

    // Spawn multiple threads to install plugins simultaneously
    let mut handles = Vec::new();
    for thread_id in 0..5 {
        let base_dir = base_dir.clone();
        let success_count = Arc::clone(&success_count);
        let error_count = Arc::clone(&error_count);

        let handle = thread::spawn(move || {
            // Create unique directories for this thread
            let config_home = base_dir.join(format!("config-{thread_id}"));
            let source_root = base_dir.join(format!("source-{thread_id}"));

            // Write lifecycle plugin for this thread
            let _log_path =
                write_lifecycle_plugin(&source_root, &format!("parallel-{thread_id}"), "1.0.0");

            // Create PluginManager and install
            let mut manager = PluginManager::new(PluginManagerConfig::new(&config_home));
            let install_result = manager.install(source_root.to_str().expect("utf8 path"));

            match install_result {
                Ok(install) => {
                    let log_path = install.install_path.join("lifecycle.log");

                    // Initialize and shutdown the registry to trigger lifecycle hooks
                    let registry = manager.plugin_registry();
                    match registry {
                        Ok(registry) => {
                            if registry.initialize().is_ok() && registry.shutdown().is_ok() {
                                // Verify lifecycle.log exists and has expected content
                                if let Ok(log) = fs::read_to_string(&log_path) {
                                    if log == "init\nshutdown\n" {
                                        success_count.fetch_add(1, AtomicOrdering::Relaxed);
                                    }
                                }
                            }
                        }
                        Err(_) => {
                            error_count.fetch_add(1, AtomicOrdering::Relaxed);
                        }
                    }
                }
                Err(_) => {
                    error_count.fetch_add(1, AtomicOrdering::Relaxed);
                }
            }
        });
        handles.push(handle);
    }

    // Wait for all threads to complete
    for handle in handles {
        handle.join().expect("thread should complete");
    }

    // Verify all threads succeeded without collisions
    let successes = success_count.load(AtomicOrdering::Relaxed);
    let errors = error_count.load(AtomicOrdering::Relaxed);

    assert_eq!(
        successes, 5,
        "all 5 parallel plugin installations should succeed"
    );
    assert_eq!(
        errors, 0,
        "no errors should occur during parallel execution"
    );

    // Cleanup
    let _ = fs::remove_dir_all(base_dir);
}

fn write_dependent_plugin(root: &Path, name: &str, required: &[&str], optional: &[&str]) {
    let list = |names: &[&str]| {
        names
            .iter()
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    write_file(
        root.join(MANIFEST_RELATIVE_PATH).as_path(),
        format!(
            "{{\"name\": \"{name}\", \"version\": \"1.0.0\", \"description\": \"d\", \"dependencies\": [{}], \"optionalDependencies\": [{}]}}",
            list(required),
            list(optional)
        )
        .as_str(),
    );
}

#[test]
fn plugins_missing_required_dependencies_are_not_loaded() {
    let config_home = temp_dir("deps-home");
    let external = temp_dir("deps-external");
    write_dependent_plugin(&external.join("base"), "base", &[], &["absent-extra"]);
    write_dependent_plugin(&external.join("addon"), "addon", &["base"], &[]);
    write_dependent_plugin(&external.join("orphan"), "orphan", &["absent"], &[]);
    write_dependent_plugin(&external.join("chained"), "chained", &["orphan"], &[]);
    let mut config = PluginManagerConfig::new(&config_home);
    config.external_dirs = vec![external.clone()];
    let report = PluginManager::new(config)
        .plugin_registry_report()
        .expect("report");
    let loaded = report
        .summaries()
        .into_iter()
        .map(|summary| summary.metadata.name)
        .collect::<Vec<_>>();
    assert!(loaded.contains(&"base".to_string()), "{loaded:?}");
    assert!(loaded.contains(&"addon".to_string()), "{loaded:?}");
    assert!(!loaded.contains(&"orphan".to_string()), "{loaded:?}");
    assert!(!loaded.contains(&"chained".to_string()), "{loaded:?}");
    assert!(report
        .failures()
        .iter()
        .any(|failure| failure.to_string().contains("absent")));
    let _ = std::fs::remove_dir_all(config_home);
    let _ = std::fs::remove_dir_all(external);
}

#[test]
fn github_shorthand_installs_from_github() {
    match super::install::parse_install_source("github:acme/ene-plugin").expect("source") {
        PluginInstallSource::GitUrl { url } => {
            assert_eq!(url, "https://github.com/acme/ene-plugin.git");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(
        super::install::parse_install_source("ssh://git@example.com/p.git"),
        Ok(PluginInstallSource::GitUrl { .. })
    ));
}

#[test]
fn panes_are_checked_and_listed_for_the_install_review() {
    let root = std::env::temp_dir().join(format!("ene-panes-{}", std::process::id()));
    fs::create_dir_all(&root).expect("dir");
    fs::write(root.join("pane.sh"), "#!/bin/sh\n").expect("script");
    let load = |panes: serde_json::Value| {
        let manifest = serde_json::json!({
            "name": "ci", "version": "1.0.0", "description": "d", "panes": panes
        });
        fs::write(root.join(MANIFEST_FILE_NAME), manifest.to_string()).expect("manifest");
        load_plugin_from_directory(&root)
    };
    let manifest = load(serde_json::json!([{
        "name": "ci", "command": "./pane.sh", "refreshSeconds": 5,
        "buttons": [{"label": "Fix", "key": "f6", "prompt": "fix it"}]
    }]))
    .expect("valid");
    assert_eq!(manifest.panes[0].refresh_seconds, Some(5));
    let runs = programs_of(&manifest).join("\n");
    assert!(runs.contains("./pane.sh"), "{runs}");
    assert!(runs.contains("sends: fix it"), "{runs}");

    for bad in [
        serde_json::json!([{"name": "two words", "command": "./pane.sh"}]),
        serde_json::json!([{"name": "x", "command": "./missing.sh"}]),
        serde_json::json!([{"name": "x", "command": "ls", "buttons": [{"label": "Nothing"}]}]),
        serde_json::json!([{"name": "x", "command": "ls"}, {"name": "x", "command": "ls"}]),
    ] {
        assert!(load(bad.clone()).is_err(), "{bad}");
    }
    let _ = fs::remove_dir_all(root);
}
