use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

const VIEW_LIMIT: u64 = 512 * 1024;

#[derive(Debug, Deserialize, Serialize)]
pub struct Sample {
    pub cpu_percent: f64,
    pub memory_used: u64,
    pub memory_total: u64,
    pub disks: Vec<Disk>,
    pub network_rx_per_second: f64,
    pub network_tx_per_second: f64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Disk {
    pub mount: String,
    pub used: u64,
    pub total: u64,
}

pub fn percent(used: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        used as f64 / total as f64 * 100.0
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    Sample {
        time: DateTime<Utc>,
        data: Sample,
    },
    Event {
        time: DateTime<Utc>,
        level: Level,
        message: String,
    },
}

impl Entry {
    pub fn event(level: Level, message: impl Into<String>) -> Self {
        Self::Event {
            time: Utc::now(),
            level,
            message: message.into(),
        }
    }
}

pub struct Journal(File);

impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("Не удалось открыть журнал {}", path.display()))?,
        ))
    }

    pub fn append(&mut self, entry: &Entry) -> Result<()> {
        let mut line = serde_json::to_vec(entry)?;
        line.push(b'\n');
        self.0
            .write_all(&line)
            .context("Не удалось записать строку журнала")
    }
}

pub fn read_recent(path: &Path) -> Result<Vec<Entry>> {
    let file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(VIEW_LIMIT);
    let mut reader = BufReader::new(file);
    if start > 0 {
        reader.seek(SeekFrom::Start(start - 1))?;
        let mut previous = [0];
        reader.read_exact(&mut previous)?;
        if previous[0] != b'\n' {
            reader.read_until(b'\n', &mut Vec::new())?;
        }
    }

    let mut recent = Vec::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        if line.last() != Some(&b'\n') {
            break; // The service may still be writing this row.
        }
        if let Ok(entry) = serde_json::from_slice(&line) {
            recent.push(entry);
        }
        line.clear();
    }
    Ok(recent)
}
