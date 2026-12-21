use std::{
    env,
    ffi::c_void,
    io, mem,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::Path,
    process::Command,
    ptr,
};

use anyhow::{Context, Result, bail, ensure};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass,
            GetProcessTimes, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, IsProcessCritical,
            NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SET_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, SetPriorityClass,
            TerminateProcess, WaitForSingleObject,
        },
    },
    UI::{
        Shell::{IsUserAnAdmin, ShellExecuteW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

const WINDOWS_TO_UNIX_SECONDS: u64 = 11_644_473_600;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn last_error() -> anyhow::Error {
    io::Error::last_os_error().into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ProcessId {
    pub pid: u32,
    pub started: u64,
}

#[derive(Clone, Copy)]
pub struct ProcessIdentity {
    pid: u32,
    creation: u64,
}

impl ProcessId {
    pub fn identify(self) -> Result<ProcessIdentity> {
        let handle = open(self.pid, 0)?;
        let creation = creation_time(&handle)?;
        ensure!(
            creation / 10_000_000 == self.started + WINDOWS_TO_UNIX_SECONDS,
            "Список процессов устарел. Выберите процесс снова."
        );
        Ok(ProcessIdentity {
            pid: self.pid,
            creation,
        })
    }
}

fn open(pid: u32, rights: u32) -> Result<Handle> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | rights, 0, pid) };
    if handle.is_null() {
        return Err(last_error()).context("Не удалось открыть процесс");
    }
    Ok(Handle(handle))
}

fn creation_time(handle: &Handle) -> Result<u64> {
    let mut times: [FILETIME; 4] = unsafe { mem::zeroed() };
    let out = times.as_mut_ptr();
    if unsafe { GetProcessTimes(handle.0, out, out.add(1), out.add(2), out.add(3)) } == 0 {
        return Err(last_error()).context("Не удалось получить время создания процесса");
    }
    Ok((u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime))
}

impl ProcessIdentity {
    fn open_verified(self, rights: u32) -> Result<Handle> {
        let handle = open(self.pid, rights)?;
        ensure!(
            creation_time(&handle)? == self.creation,
            "PID уже принадлежит другому процессу"
        );
        Ok(handle)
    }

    fn manageable(self, rights: u32) -> Result<Handle> {
        ensure!(
            self.pid > 4 && self.pid != std::process::id(),
            "Управление этим процессом отключено"
        );
        let handle = self.open_verified(rights)?;
        let mut critical = 0;
        if unsafe { IsProcessCritical(handle.0, &mut critical) } == 0 {
            return Err(last_error())
                .context("Не удалось проверить, является ли процесс критическим");
        }
        ensure!(
            critical == 0,
            "Действие запрещено для критического процесса Windows"
        );
        Ok(handle)
    }

    pub fn terminate(self) -> Result<()> {
        let handle = self.manageable(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE)?;
        if unsafe { TerminateProcess(handle.0, 1) } == 0 {
            return Err(last_error()).context("Не удалось завершить процесс");
        }
        ensure!(
            unsafe { WaitForSingleObject(handle.0, 1500) } == WAIT_OBJECT_0,
            "Запрос отправлен, но Windows ещё не подтвердила завершение"
        );
        Ok(())
    }

    pub fn priority(self) -> Result<u32> {
        let handle = self.open_verified(0)?;
        let value = unsafe { GetPriorityClass(handle.0) };
        if value == 0 {
            return Err(last_error()).context("Не удалось прочитать приоритет");
        }
        Ok(value)
    }

    pub fn set_priority(self, value: u32) -> Result<()> {
        let handle = self.manageable(PROCESS_SET_INFORMATION)?;
        if unsafe { SetPriorityClass(handle.0, value) } == 0 {
            return Err(last_error()).context("Не удалось изменить приоритет");
        }
        Ok(())
    }

    pub fn details(self, files_tool: Option<&Path>) -> Result<Details> {
        let process = self.open_verified(PROCESS_SYNCHRONIZE)?;
        let result = Details {
            threads: thread_rows(self.pid),
            network: crate::network::connections(self.pid),
            files: files_tool.map(|path| command_output(path, &["-p", &self.pid.to_string()])),
        };
        ensure!(
            unsafe { WaitForSingleObject(process.0, 0) } != WAIT_OBJECT_0,
            "Процесс завершился во время сбора сведений"
        );
        Ok(result)
    }
}

pub const PRIORITIES: [(u32, &str); 5] = [
    (IDLE_PRIORITY_CLASS, "Низкий"),
    (BELOW_NORMAL_PRIORITY_CLASS, "Ниже обычного"),
    (NORMAL_PRIORITY_CLASS, "Обычный"),
    (ABOVE_NORMAL_PRIORITY_CLASS, "Выше обычного"),
    (HIGH_PRIORITY_CLASS, "Высокий"),
];

pub fn priority_name(value: u32) -> &'static str {
    PRIORITIES
        .iter()
        .find(|(code, _)| *code == value)
        .map_or("Другой", |(_, name)| *name)
}

pub struct Details {
    pub threads: Result<Vec<String>>,
    pub network: Result<Vec<String>>,
    pub files: Option<Result<String>>,
}

fn thread_rows(pid: u32) -> Result<Vec<String>> {
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(last_error()).context("Не удалось получить список потоков");
    }
    let handle = Handle(handle);
    let mut row: THREADENTRY32 = unsafe { mem::zeroed() };
    row.dwSize = mem::size_of::<THREADENTRY32>() as u32;
    let mut next = unsafe { Thread32First(handle.0, &mut row) };
    let mut threads = Vec::new();
    while next != 0 {
        if row.th32OwnerProcessID == pid {
            threads.push(format!(
                "TID {} · базовый приоритет {}",
                row.th32ThreadID, row.tpBasePri
            ));
        }
        row.dwSize = mem::size_of::<THREADENTRY32>() as u32;
        next = unsafe { Thread32Next(handle.0, &mut row) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(error).context("Не удалось перечислить потоки");
    }
    Ok(threads)
}

#[cfg(test)]
fn system_tool(name: &str) -> Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buffer = vec![0u16; 32768];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    ensure!(
        len != 0 && len < buffer.len(),
        "Не удалось определить системную папку Windows"
    );
    Ok(std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len])).join(name))
}

fn command_output(tool: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(tool)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("Не удалось запустить {}", tool.display()))?;
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() && text.trim().is_empty() {
        bail!(
            "{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(text.into_owned())
}

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn elevate() -> Result<()> {
    let executable: Vec<_> = env::current_exe()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut::<c_void>(),
            windows_sys::w!("runas"),
            executable.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    ensure!(
        result > 32,
        "Запуск с повышением прав отменён или не удался (код {result})"
    );
    Ok(())
}

pub fn launch(path: &Path, arguments: &str) -> Result<u32> {
    ensure!(
        path.is_absolute()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
        "Выберите исполняемый файл .exe"
    );
    let child = Command::new(path)
        .raw_arg(arguments)
        .spawn()
        .context("Не удалось запустить приложение")?;
    Ok(child.id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_child_details_changes_priority_and_terminates_only_the_child() -> Result<()> {
        let powershell = system_tool("WindowsPowerShell\\v1.0\\powershell.exe")?;
        let mut child = Command::new(powershell)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Start-Sleep -Seconds 20",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let result = (|| -> Result<()> {
            let mut system = sysinfo::System::new();
            let pid = sysinfo::Pid::from_u32(child.id());
            system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
            let process = system.process(pid).context("Тестовый процесс не найден")?;
            let identity = ProcessId {
                pid: child.id(),
                started: process.start_time(),
            }
            .identify()?;
            let invalid = ProcessIdentity {
                creation: identity.creation + 1,
                ..identity
            };
            assert!(invalid.open_verified(0).is_err());
            let details = identity.details(None)?;
            assert!(!details.threads?.is_empty());
            identity.set_priority(BELOW_NORMAL_PRIORITY_CLASS)?;
            assert_eq!(identity.priority()?, BELOW_NORMAL_PRIORITY_CLASS);
            identity.terminate()?;
            assert!(child.try_wait()?.is_some());
            Ok(())
        })();
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
        result
    }
}
