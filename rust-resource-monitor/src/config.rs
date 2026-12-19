use std::{fs, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub interval_seconds: u64,
    pub thresholds: Thresholds,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thresholds {
    pub cpu_percent: f64,
    pub memory_percent: f64,
    pub disk_percent: f64,
    pub network_mib_per_second: f64,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("Не удалось прочитать {}", path.display()))?;
        let config: Self = toml::from_str(contents.trim_start_matches('\u{feff}'))
            .with_context(|| format!("Ошибка настроек {}", path.display()))?;
        ensure!(
            (1..=3600).contains(&config.interval_seconds),
            "Интервал должен быть от 1 до 3600 секунд"
        );
        for (name, value) in [
            ("cpu_percent", config.thresholds.cpu_percent),
            ("memory_percent", config.thresholds.memory_percent),
            ("disk_percent", config.thresholds.disk_percent),
        ] {
            ensure!(
                value > 0.0 && value <= 100.0,
                "{name} должен быть больше 0 и не больше 100"
            );
        }
        let network = config.thresholds.network_mib_per_second;
        ensure!(
            network.is_finite() && network > 0.0,
            "Порог сетевого трафика должен быть положительным числом"
        );
        Ok(config)
    }

    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.interval_seconds)
    }
}
