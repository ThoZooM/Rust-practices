use std::{
    env,
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
};

use anyhow::{Context, Result};
use chrono::Utc;

pub fn path() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("Нет переменной LOCALAPPDATA")?)
            .join("RustTaskManager")
            .join("actions.jsonl"),
    )
}

pub struct Audit(File);

impl Audit {
    pub fn open() -> Result<Self> {
        let path = path()?;
        fs::create_dir_all(path.parent().expect("journal has a parent"))?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("Не удалось открыть журнал {}", path.display()))?;
        Ok(Self(file))
    }

    pub fn record(&mut self, pid: u32, name: &str, action: &str, detail: &str) -> Result<()> {
        let mut row = serde_json::to_vec(&serde_json::json!({
            "time": Utc::now().to_rfc3339(), "pid": pid, "process": name,
            "action": action, "detail": detail
        }))?;
        row.push(b'\n');
        self.0.write_all(&row)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_one_json_object_per_action() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("actions.jsonl");
        let mut audit = Audit(File::create(&path)?);
        audit.record(21, "Тест", "terminated", "Завершён")?;
        audit.record(32, "App", "priority_changed", "Низкий")?;
        let log = fs::read_to_string(path)?;
        let rows: Vec<serde_json::Value> = log
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["process"], "Тест");
        assert_eq!(rows[1]["action"], "priority_changed");
        Ok(())
    }
}
