use std::{env, path::PathBuf};

pub mod journal;

pub const SERVICE_NAME: &str = "RustResourceMonitor";

pub fn installed_root() -> PathBuf {
    env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join(SERVICE_NAME)
}

pub fn installed_journal() -> PathBuf {
    installed_root().join("data").join("monitor.jsonl")
}
