//! The approvals that last: "always in this project". They are kept in
//! ene's own folder, not in the project, so a cloned repository cannot
//! bring its own.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

/// Named in `runtime`'s permission rules too: a tool that writes it asks.
const FILE: &str = "project-approvals.json";

/// What was approved, by project folder.
type Store = BTreeMap<String, BTreeSet<String>>;

/// The file, and the project's name in it. `None` when ene's folder is
/// inside the project (ene started in the home folder): sandboxed commands
/// may write there, so the file would prove nothing.
fn place(config_home: &Path, project: &Path) -> Option<(PathBuf, String)> {
    let project = project.canonicalize().ok()?;
    let home = config_home
        .canonicalize()
        .or_else(|_| std::path::absolute(config_home))
        .ok()?;
    (!home.starts_with(&project)).then(|| (home.join(FILE), project.to_string_lossy().into_owned()))
}

fn read(file: &Path) -> io::Result<Store> {
    match std::fs::read_to_string(file) {
        Ok(text) => serde_json::from_str(&text).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Store::new()),
        Err(error) => Err(error),
    }
}

pub(crate) fn available(config_home: &Path, project: &Path) -> bool {
    place(config_home, project).is_some()
}

/// An unreadable file approves nothing.
pub(crate) fn contains(config_home: &Path, project: &Path, key: &str) -> bool {
    place(config_home, project).is_some_and(|(file, project)| {
        read(&file).is_ok_and(|store| store.get(&project).is_some_and(|keys| keys.contains(key)))
    })
}

/// Fails, and leaves the file as it is, when it cannot be read.
pub(crate) fn add(config_home: &Path, project: &Path, key: String) -> io::Result<()> {
    let (file, project) = place(config_home, project)
        .ok_or_else(|| io::Error::other("ene's own folder is inside this project"))?;
    let mut store = read(&file)?;
    store.entry(project).or_default().insert(key);
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let text = serde_json::to_string_pretty(&store).map_err(io::Error::other)?;
    runtime::write_atomically(&file, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_lasts_for_its_project_only() {
        let root = std::env::temp_dir().join(format!("ene-approvals-{}", std::process::id()));
        let (home, a, b) = (root.join("home/.ene"), root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        assert!(!contains(&home, &a, "bash:sudo emerge"));
        add(&home, &a, "bash:sudo emerge".to_string()).unwrap();
        add(&home, &a, "bash:sudo tee".to_string()).unwrap();
        assert!(contains(&home, &a, "bash:sudo emerge"));
        assert!(contains(&home, &a, "bash:sudo tee"));
        assert!(!contains(&home, &a, "bash:sudo"));
        assert!(!contains(&home, &b, "bash:sudo emerge"));

        // ene's folder inside the project: neither offered nor believed.
        assert!(!available(&home, &root.join("home")));
        assert!(add(&home, &root.join("home"), "x".to_string()).is_err());

        // A damaged file approves nothing and is not overwritten.
        std::fs::write(home.join(FILE), "{").unwrap();
        assert!(!contains(&home, &a, "bash:sudo emerge"));
        assert!(add(&home, &a, "x".to_string()).is_err());
        assert_eq!(std::fs::read_to_string(home.join(FILE)).unwrap(), "{");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
