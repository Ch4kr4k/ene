#[allow(clippy::wildcard_imports)]
use super::*;

const NO_HOME: &str = "no home folder: HOME is not set and the user database has none for this \
     user. Set HOME, or ENE_CONFIG_HOME to the folder for ene's settings";

/// Returns the default per-user config directory used by the runtime:
/// `$ENE_CONFIG_HOME`, else `.ene` in the home folder.
///
/// Never a folder relative to the working directory: the config there is the
/// project's, and would count as the user's own. Without a home folder the
/// process ends with an error.
#[must_use]
pub fn default_config_home() -> PathBuf {
    if let Some(home) = config_home_override() {
        return home;
    }
    let Some(home) = user_home() else {
        eprintln!("ene: {NO_HOME}");
        std::process::exit(1);
    };
    home.join(".ene")
}

/// `$ENE_CONFIG_HOME`; an empty one counts as not set.
fn config_home_override() -> Option<PathBuf> {
    std::env::var_os("ENE_CONFIG_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// The user's home folder: `$HOME`, else the one in the user database
/// (`/etc/passwd`), as containers, cron and systemd may not set `HOME`.
/// Always an absolute path.
#[must_use]
pub fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        // Asks the user database when `HOME` is not set.
        .or_else(std::env::home_dir)
        .filter(|home| home.is_absolute())
}

/// Sets `HOME` when it is missing or not an absolute path, so that all of
/// ene and the programs it starts agree on the home folder. Call it first
/// thing, before any thread starts.
///
/// # Errors
/// When there is no home folder and `ENE_CONFIG_HOME` does not say where
/// ene's settings are either.
pub fn ensure_home() -> Result<(), String> {
    if std::env::var_os("HOME").is_some_and(|home| Path::new(&home).is_absolute()) {
        return Ok(());
    }
    std::env::remove_var("HOME");
    match user_home() {
        Some(home) => std::env::set_var("HOME", home),
        None if config_home_override().is_some() => {}
        None => return Err(NO_HOME.to_string()),
    }
    Ok(())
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

    let mut root = settings_to_change(&settings_path)?;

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

/// Remove one top-level key from `~/.ene/settings.json`, if it is there.
pub fn remove_user_setting(key: &str) -> Result<(), ConfigError> {
    let settings_path = default_config_home().join("settings.json");
    let mut root = settings_to_change(&settings_path)?;
    if root.remove(key).is_none() {
        return Ok(());
    }
    write_settings_root(&settings_path, &root)
}

/// Set (or with `None`, remove) one top-level string key in the user-level
/// `~/.ene/settings.json`, preserving every other key.
pub fn save_user_setting(key: &str, value: Option<&str>) -> Result<(), ConfigError> {
    let config_home = default_config_home();
    fs::create_dir_all(&config_home).map_err(ConfigError::Io)?;
    let settings_path = config_home.join("settings.json");
    let mut root = settings_to_change(&settings_path)?;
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
    let mut root = settings_to_change(&settings_path)?;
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

    let mut root = settings_to_change(&settings_path)?;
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

/// The settings in `path`, to change and write back. An error when the file
/// is there but cannot be read as settings (a stray comma): writing then
/// would replace everything in it with the one changed value.
pub fn settings_to_change(
    path: &Path,
) -> Result<serde_json::Map<String, serde_json::Value>, ConfigError> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(ConfigError::Io(error)),
    };
    if contents.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    let unusable = |why: String| {
        ConfigError::Parse(format!(
            "{} was not changed, because it is not valid: {why}. Fix it first",
            path.display()
        ))
    };
    // Loading them allows a comma after the last entry, so changing does too.
    let parsed = serde_json::from_str(&contents).or_else(|error| {
        crate::json::JsonValue::parse(&contents)
            .ok()
            .and_then(|value| serde_json::from_str(&value.render()).ok())
            .ok_or(error)
    });
    match parsed {
        Ok(serde_json::Value::Object(root)) => Ok(root),
        Ok(_) => Err(unusable("it must be a JSON object".to_string())),
        Err(error) => Err(unusable(error.to_string())),
    }
}

pub(super) fn write_settings_root(
    path: &Path,
    root: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ConfigError> {
    let rendered = serde_json::to_string_pretty(&serde_json::Value::Object(root.clone()))
        .map_err(|e| ConfigError::Parse(e.to_string()))?;
    crate::write_atomically(path, &format!("{rendered}\n")).map_err(ConfigError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_with_a_typo_are_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert!(settings_to_change(&path).unwrap().is_empty());
        fs::write(&path, r#"{"theme": "dark"}"#).unwrap();
        assert_eq!(settings_to_change(&path).unwrap().len(), 1);
        fs::write(&path, r#"{"theme": "dark", "model": "m",}"#).unwrap();
        assert_eq!(settings_to_change(&path).unwrap().len(), 2);
        fs::write(&path, r#"{"theme": "dark" "model": "m"}"#).unwrap();
        let error = settings_to_change(&path).unwrap_err().to_string();
        assert!(error.contains("was not changed"), "{error}");
    }

    /// What an older or newer ene wrote is still there after a change.
    #[test]
    fn a_change_keeps_settings_ene_does_not_know() {
        let _lock = crate::test_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("ENE_CONFIG_HOME");
        std::env::set_var("ENE_CONFIG_HOME", dir.path());
        let path = dir.path().join("settings.json");
        let old = serde_json::json!({
            "permissionMode": "workspace-write",
            "aliases": {"quick": "opencode-go/some-model"},
            "aSettingNobodyKnows": {"kept": [1, 2]},
        });
        fs::write(&path, old.to_string()).unwrap();
        save_user_setting("theme", Some("dark")).unwrap();
        save_user_setting_value("eventLog", false.into()).unwrap();
        save_user_setting("theme", None).unwrap();
        match previous {
            Some(value) => std::env::set_var("ENE_CONFIG_HOME", value),
            None => std::env::remove_var("ENE_CONFIG_HOME"),
        }
        let mut now: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            now.as_object_mut().unwrap().remove("eventLog"),
            Some(false.into())
        );
        assert_eq!(now, old);
    }
}

#[cfg(all(test, unix))]
mod home_tests {
    use super::*;

    #[test]
    fn config_home_is_never_relative_to_the_project() {
        let _lock = crate::test_env_lock();
        let names = ["HOME", "ENE_CONFIG_HOME"];
        let previous = names.map(std::env::var_os);
        std::env::remove_var("HOME");
        std::env::remove_var("ENE_CONFIG_HOME");
        let from_database = user_home();
        if let Some(home) = &from_database {
            assert_eq!(default_config_home(), home.join(".ene"));
            // An empty setting is no setting.
            std::env::set_var("ENE_CONFIG_HOME", "");
            assert!(default_config_home().is_absolute());
            std::env::remove_var("ENE_CONFIG_HOME");
            for broken in ["", "relative"] {
                std::env::set_var("HOME", broken);
                assert_eq!(ensure_home(), Ok(()));
                assert_eq!(std::env::var_os("HOME"), Some(home.into()));
            }
        }
        std::env::set_var("HOME", "/somewhere");
        assert_eq!(default_config_home(), Path::new("/somewhere/.ene"));
        for (name, value) in names.iter().zip(previous) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        assert!(from_database.is_none_or(|home| home.is_absolute()));
    }
}
