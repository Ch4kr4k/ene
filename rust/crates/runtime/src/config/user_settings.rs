#[allow(clippy::wildcard_imports)]
use super::*;

#[must_use]
/// Returns the default per-user config directory used by the runtime.
pub fn default_config_home() -> PathBuf {
    std::env::var_os("ENE_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ene")))
        .unwrap_or_else(|| PathBuf::from(".ene"))
}

/// Lets only its owner into `~/.ene`: sessions, history and cookies are in
/// there. A folder chosen with `ENE_CONFIG_HOME` is left as it is.
pub fn keep_config_home_private() {
    #[cfg(unix)]
    if std::env::var_os("ENE_CONFIG_HOME").is_none() {
        use std::os::unix::fs::PermissionsExt;
        let home = default_config_home();
        if let Ok(meta) = fs::metadata(&home) {
            let mode = meta.permissions().mode();
            if meta.is_dir() && mode & 0o077 != 0 {
                let _ = fs::set_permissions(&home, fs::Permissions::from_mode(0o700));
            }
        }
    }
}

/// Claude Code's user folder: `$CLAUDE_CONFIG_DIR`, else `~/.claude`. ene
/// reads the instruction files and memory kept there, so a project set up
/// for Claude Code works the same in ene.
#[must_use]
pub fn claude_config_home() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude")))
}

/// Save provider settings to the user-level `~/.ene/settings.json`.
/// Creates the file and directory if they don't exist. Sets file permissions
/// to `0o600` (owner read/write only) to protect stored API keys.
pub fn save_user_provider_settings(
    kind: &str,
    api_key: &str,
    base_url: Option<&str>,
    model: Option<&str>,
) -> Result<(), ConfigError> {
    let config_home = default_config_home();
    fs::create_dir_all(&config_home).map_err(ConfigError::Io)?;
    let settings_path = config_home.join("settings.json");

    let mut root = read_settings_root(&settings_path);

    let mut provider = serde_json::Map::new();
    provider.insert(
        "kind".to_string(),
        serde_json::Value::String(kind.to_string()),
    );
    provider.insert(
        "apiKey".to_string(),
        serde_json::Value::String(api_key.to_string()),
    );
    if let Some(base_url) = base_url {
        provider.insert(
            "baseUrl".to_string(),
            serde_json::Value::String(base_url.to_string()),
        );
    } else {
        provider.remove("baseUrl");
    }
    root.insert("provider".to_string(), serde_json::Value::Object(provider));
    if let Some(model) = model {
        root.insert(
            "model".to_string(),
            serde_json::Value::String(model.to_string()),
        );
    } else {
        root.remove("model");
    }

    write_settings_root(&settings_path, &root)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        fs::set_permissions(&settings_path, perms).map_err(ConfigError::Io)?;
    }

    Ok(())
}

/// Set (or with `None`, remove) one top-level string key in the user-level
/// `~/.ene/settings.json`, preserving every other key.
pub fn save_user_setting(key: &str, value: Option<&str>) -> Result<(), ConfigError> {
    let config_home = default_config_home();
    fs::create_dir_all(&config_home).map_err(ConfigError::Io)?;
    let settings_path = config_home.join("settings.json");
    let mut root = read_settings_root(&settings_path);
    match value {
        Some(value) => {
            root.insert(
                key.to_string(),
                serde_json::Value::String(value.to_string()),
            );
        }
        None => {
            root.remove(key);
        }
    }
    write_settings_root(&settings_path, &root)
}

/// Set one top-level key in `~/.ene/settings.json` to any JSON value,
/// preserving every other key.
pub fn save_user_setting_value(key: &str, value: serde_json::Value) -> Result<(), ConfigError> {
    let config_home = default_config_home();
    fs::create_dir_all(&config_home).map_err(ConfigError::Io)?;
    let settings_path = config_home.join("settings.json");
    let mut root = read_settings_root(&settings_path);
    root.insert(key.to_string(), value);
    write_settings_root(&settings_path, &root)
}

/// `key` from `~/.ene/settings.json` as any JSON value.
#[must_use]
pub fn read_user_setting_value(key: &str) -> Option<serde_json::Value> {
    read_settings_root(&default_config_home().join("settings.json"))
        .get(key)
        .cloned()
}

/// Read one top-level string key from the user-level `~/.ene/settings.json`.
#[must_use]
pub fn read_user_setting(key: &str) -> Option<String> {
    read_settings_root(&default_config_home().join("settings.json"))
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(String::from)
}

/// Remove the `provider` section from the user-level `~/.ene/settings.json`.
pub fn clear_user_provider_settings() -> Result<(), ConfigError> {
    let config_home = default_config_home();
    let settings_path = config_home.join("settings.json");

    if !settings_path.exists() {
        return Ok(());
    }

    let mut root = read_settings_root(&settings_path);
    if root.remove("provider").is_none() {
        return Ok(());
    }
    root.remove("model");

    write_settings_root(&settings_path, &root)?;

    Ok(())
}

pub(super) fn read_settings_root(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    match fs::read_to_string(path) {
        Ok(contents) if !contents.trim().is_empty() => {
            serde_json::from_str::<serde_json::Value>(&contents)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default()
        }
        _ => serde_json::Map::new(),
    }
}

pub(super) fn write_settings_root(
    path: &Path,
    root: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(ConfigError::Io)?;
    }
    let rendered = serde_json::to_string_pretty(&serde_json::Value::Object(root.clone()))
        .map_err(|e| ConfigError::Parse(e.to_string()))?;
    fs::write(path, format!("{rendered}\n")).map_err(ConfigError::Io)
}
