use std::{ffi::OsString, sync::mpsc, time::Duration};

use anyhow::Result;
use rust_resource_monitor::{
    SERVICE_NAME, installed_journal, installed_root,
    journal::{Entry, Journal, Level},
};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

use crate::{collector, config::Config};

define_windows_service!(ffi_service_main, service_main);

pub fn dispatch() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn service_main(_: Vec<OsString>) {
    if let Err(error) = run_service() {
        collector::log_failure(&installed_journal(), &error);
    }
}

fn run_service() -> Result<()> {
    let journal_path = installed_journal();
    let (sender, receiver) = mpsc::channel();
    let handle = service_control_handler::register(SERVICE_NAME, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = sender.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;

    let status = |state, code| {
        let (controls, checkpoint, hint) = match state {
            ServiceState::Running => (
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
                0,
                0,
            ),
            ServiceState::StartPending | ServiceState::StopPending => {
                (ServiceControlAccept::empty(), 1, 10)
            }
            _ => (ServiceControlAccept::empty(), 0, 0),
        };
        handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: controls,
            exit_code: if code == 0 {
                ServiceExitCode::Win32(0)
            } else {
                ServiceExitCode::ServiceSpecific(code)
            },
            checkpoint,
            wait_hint: Duration::from_secs(hint),
            process_id: None,
        })
    };

    status(ServiceState::StartPending, 0)?;
    let result = (|| -> Result<()> {
        let config = Config::load(&installed_root().join("monitor.toml"))?;
        let mut journal = Journal::open(&journal_path)?;
        status(ServiceState::Running, 0)?;
        journal.append(&Entry::event(Level::Info, "Служба запущена"))?;
        collector::run(&config, &mut journal, &receiver)?;
        status(ServiceState::StopPending, 0)?;
        journal.append(&Entry::event(Level::Info, "Служба остановлена"))?;
        Ok(())
    })();
    if let Err(ref error) = result {
        collector::log_failure(&journal_path, error);
    }
    status(ServiceState::Stopped, u32::from(result.is_err()))?;
    Ok(())
}
