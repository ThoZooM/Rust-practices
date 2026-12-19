mod collector;
mod config;
#[cfg(windows)]
mod service;

use std::{env, path::Path};

use anyhow::{Result, bail};
use rust_resource_monitor::journal::{Entry, Journal, Level};

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        #[cfg(windows)]
        [mode] if mode == "--service" => service::dispatch(),
        [mode] if mode == "--once" => {
            once(Path::new("monitor.toml"), Path::new("monitor-local.jsonl"))
        }
        [mode, config, log] if mode == "--once" => once(Path::new(config), Path::new(log)),
        [] => {
            println!("cargo run -- --once");
            println!("cargo run --bin monitor-viewer -- monitor-local.jsonl");
            Ok(())
        }
        _ => bail!("Использование: rust-resource-monitor --once [monitor.toml monitor.jsonl]"),
    }
}

fn once(config_path: &Path, log: &Path) -> Result<()> {
    let config = config::Config::load(config_path)?;
    let mut journal = Journal::open(log)?;
    journal.append(&Entry::event(Level::Info, "Начат ручной замер"))?;
    if let Err(error) = collector::once(&config, &mut journal) {
        collector::log_failure(log, &error);
        return Err(error);
    }
    println!("Замер записан в {}", log.display());
    Ok(())
}
