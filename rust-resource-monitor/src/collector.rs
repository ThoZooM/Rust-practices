use std::{
    collections::HashMap,
    path::Path,
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use chrono::Utc;
use rust_resource_monitor::journal::{Disk, Entry, Journal, Level, Sample, percent};
use sysinfo::{Disks, MINIMUM_CPU_UPDATE_INTERVAL, Networks, System};

use crate::config::{Config, Thresholds};

const MIB: f64 = 1_048_576.0;

pub struct Collector {
    system: System,
    disks: Disks,
    networks: Networks,
    network_totals: HashMap<String, (u64, u64)>,
    network_at: Instant,
}

impl Collector {
    pub fn new() -> Self {
        let mut system = System::new();
        system.refresh_cpu_usage();
        let networks = Networks::new_with_refreshed_list();
        let network_totals = totals(&networks);
        Self {
            system,
            disks: Disks::new(),
            networks,
            network_totals,
            network_at: Instant::now(),
        }
    }

    pub fn sample(&mut self) -> Result<Sample> {
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.disks.refresh(true);
        self.networks.refresh(true);
        let at = Instant::now();
        let elapsed = at.duration_since(self.network_at).as_secs_f64().max(0.001);
        let current = totals(&self.networks);
        let (rx, tx) = current
            .iter()
            .filter_map(|(name, &(rx, tx))| {
                let &(previous_rx, previous_tx) = self.network_totals.get(name)?;
                Some((
                    rx.saturating_sub(previous_rx),
                    tx.saturating_sub(previous_tx),
                ))
            })
            .fold((0u64, 0u64), |(rx, tx), (incoming, outgoing)| {
                (rx.saturating_add(incoming), tx.saturating_add(outgoing))
            });
        self.network_at = at;
        self.network_totals = current;

        let mut disks: Vec<_> = self
            .disks
            .iter()
            .filter(|disk| disk.total_space() > 0)
            .map(|disk| Disk {
                mount: disk.mount_point().display().to_string(),
                used: disk.total_space().saturating_sub(disk.available_space()),
                total: disk.total_space(),
            })
            .collect();
        disks.sort_by(|first, second| first.mount.cmp(&second.mount));
        ensure!(
            self.system.total_memory() > 0,
            "ОС не вернула сведения о памяти"
        );

        Ok(Sample {
            cpu_percent: f64::from(self.system.global_cpu_usage()),
            memory_used: self.system.used_memory(),
            memory_total: self.system.total_memory(),
            disks,
            network_rx_per_second: rx as f64 / elapsed,
            network_tx_per_second: tx as f64 / elapsed,
        })
    }
}

fn totals(networks: &Networks) -> HashMap<String, (u64, u64)> {
    networks
        .iter()
        .map(|(name, counters)| {
            (
                name.clone(),
                (counters.total_received(), counters.total_transmitted()),
            )
        })
        .collect()
}

#[derive(Default)]
pub struct Alerts(HashMap<String, bool>);

impl Alerts {
    pub fn evaluate(&mut self, data: &Sample, thresholds: &Thresholds) -> Vec<Entry> {
        let mut next = HashMap::new();
        let mut events = Vec::new();
        let mut compare = |name: String, value: f64, limit: f64, unit: &str| {
            let exceeded = value > limit;
            let was_exceeded = self.0.get(&name).copied().unwrap_or(false);
            if exceeded && !was_exceeded {
                events.push(Entry::event(
                    Level::Warning,
                    format!("{name}: {value:.1} {unit}, порог {limit:.1} {unit}"),
                ));
            } else if !exceeded && was_exceeded {
                events.push(Entry::event(
                    Level::Info,
                    format!("{name}: значение вернулось в норму"),
                ));
            }
            next.insert(name, exceeded);
        };

        compare(
            "Процессор".into(),
            data.cpu_percent,
            thresholds.cpu_percent,
            "%",
        );
        compare(
            "Память".into(),
            percent(data.memory_used, data.memory_total),
            thresholds.memory_percent,
            "%",
        );
        for disk in &data.disks {
            compare(
                format!("Диск {}", disk.mount),
                percent(disk.used, disk.total),
                thresholds.disk_percent,
                "%",
            );
        }
        compare(
            "Сеть (приём + передача)".into(),
            (data.network_rx_per_second + data.network_tx_per_second) / MIB,
            thresholds.network_mib_per_second,
            "МиБ/с",
        );

        self.0 = next;
        events
    }
}

pub fn record(
    collector: &mut Collector,
    alerts: &mut Alerts,
    config: &Config,
    journal: &mut Journal,
) -> Result<()> {
    let data = collector.sample()?;
    let events = alerts.evaluate(&data, &config.thresholds);
    journal.append(&Entry::Sample {
        time: Utc::now(),
        data,
    })?;
    for event in events {
        journal.append(&event)?;
    }
    Ok(())
}

pub fn once(config: &Config, journal: &mut Journal) -> Result<()> {
    let mut collector = Collector::new();
    std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(300)));
    record(&mut collector, &mut Alerts::default(), config, journal)
}

pub fn run(config: &Config, journal: &mut Journal, stop: &Receiver<()>) -> Result<()> {
    let mut collector = Collector::new();
    let mut alerts = Alerts::default();
    let mut wait = MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(300));
    loop {
        match stop.recv_timeout(wait) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {
                let started = Instant::now();
                record(&mut collector, &mut alerts, config, journal)?;
                wait = config
                    .interval()
                    .saturating_sub(started.elapsed())
                    .max(MINIMUM_CPU_UPDATE_INTERVAL);
            }
        }
    }
}

pub fn log_failure(path: &Path, error: &anyhow::Error) {
    if let Ok(mut journal) = Journal::open(path) {
        let _ = journal.append(&Entry::event(Level::Error, format!("{error:#}")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periodic_collection_writes_real_samples_and_stops() -> Result<()> {
        use rust_resource_monitor::journal::read_recent;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("monitor.jsonl");
        let (stop, receiver) = std::sync::mpsc::channel();
        let config = Config {
            interval_seconds: 1,
            thresholds: Thresholds {
                cpu_percent: 100.0,
                memory_percent: 100.0,
                disk_percent: 100.0,
                network_mib_per_second: 10_000.0,
            },
        };
        let mut journal = Journal::open(&path)?;
        let worker = std::thread::spawn(move || run(&config, &mut journal, &receiver));
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut verified = false;
        while Instant::now() < deadline && !worker.is_finished() {
            let entries = read_recent(&path)?;
            let samples: Vec<_> = entries
                .iter()
                .filter_map(|entry| match entry {
                    Entry::Sample { time, data } => Some((time, data)),
                    Entry::Event { .. } => None,
                })
                .collect();
            if let [(first_time, _), (second_time, data), ..] = samples.as_slice() {
                assert!((**second_time - **first_time).num_milliseconds() >= 900);
                assert!(data.memory_total > 0);
                assert!(!data.disks.is_empty());
                assert!(data.network_rx_per_second.is_finite());
                verified = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = stop.send(());
        worker.join().expect("collector thread panicked")?;
        assert!(verified, "expected two periodic samples");
        Ok(())
    }

    #[test]
    fn alerts_only_on_threshold_crossing_and_recovery() {
        let thresholds = Thresholds {
            cpu_percent: 80.0,
            memory_percent: 90.0,
            disk_percent: 90.0,
            network_mib_per_second: 10.0,
        };
        let mut sample = Sample {
            cpu_percent: 90.0,
            memory_used: 40,
            memory_total: 100,
            disks: vec![],
            network_rx_per_second: 0.0,
            network_tx_per_second: 0.0,
        };
        let mut alerts = Alerts::default();
        assert!(matches!(
            alerts.evaluate(&sample, &thresholds).as_slice(),
            [Entry::Event {
                level: Level::Warning,
                ..
            }]
        ));
        assert!(alerts.evaluate(&sample, &thresholds).is_empty());
        sample.cpu_percent = 50.0;
        assert!(matches!(
            alerts.evaluate(&sample, &thresholds).as_slice(),
            [Entry::Event {
                level: Level::Info,
                ..
            }]
        ));
        sample.cpu_percent = 90.0;
        assert_eq!(alerts.evaluate(&sample, &thresholds).len(), 1);
    }
}
