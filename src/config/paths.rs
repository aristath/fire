use std::path::{Path, PathBuf};
pub fn fire_home() -> PathBuf {
    home().join(".fire")
}
fn home() -> PathBuf {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")))
}
pub fn db_path_at(root: &Path) -> PathBuf {
    root.join("fire.sqlite")
}
pub fn db_path() -> PathBuf {
    db_path_at(&fire_home())
}
pub fn work_path_at(root: &Path) -> PathBuf {
    root.join("work")
}
pub fn harden_db(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(std::io::Error::other)?;
    }
    Ok(())
}
pub fn ensure_home_at(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    std::fs::create_dir_all(work_path_at(root))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
            .map_err(std::io::Error::other)?;
        std::fs::set_permissions(work_path_at(root), std::fs::Permissions::from_mode(0o700))
            .map_err(std::io::Error::other)?;
    }
    Ok(())
}
pub fn ensure_home() -> std::io::Result<PathBuf> {
    let root = fire_home();
    ensure_home_at(&root)?;
    Ok(root)
}
pub fn repo_root() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("fire"));
    let from_exe = exe
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf());
    match from_exe.filter(|p| p.join("pipelines").is_dir()) {
        Some(p) => p,
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}
