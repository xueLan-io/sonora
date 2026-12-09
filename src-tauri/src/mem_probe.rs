//! 进程树内存采样：给「内存专项」提供唯一验收口径。
//!
//! 只读枚举本进程及其所有子进程（Sonora.exe + WebView2 的 browser / gpu /
//! renderer / utility），不做任何会改变运行状态的调用。
//! `total_private_mb` 对齐任务管理器「内存」列的加总口径（私有提交，略高于
//! 专用工作集）；`working_mb` 用于对照性能监视器的 working set。

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ProcMem {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
    /// core = Sonora.exe 本体；webview = WebView2 任一子进程；other = 其它
    pub role: String,
    pub private_mb: f64,
    pub working_mb: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemReport {
    pub total_private_mb: f64,
    pub total_working_mb: f64,
    /// 按 private_mb 降序，方便一眼看出谁是主要占用
    pub processes: Vec<ProcMem>,
}

fn mb(bytes: usize) -> f64 {
    (bytes as f64 / (1024.0 * 1024.0) * 10.0).round() / 10.0
}

fn role_of(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("sonora") {
        "core"
    } else if lower.contains("webview2") {
        "webview"
    } else {
        "other"
    }
}

#[cfg(windows)]
mod platform {
    use super::{mb, role_of, MemReport, ProcMem};
    use std::collections::HashMap;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    struct Entry {
        pid: u32,
        parent: u32,
        name: String,
    }

    fn snapshot() -> Vec<Entry> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return out;
            };
            if snapshot == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
            while ok {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                out.push(Entry {
                    pid: entry.th32ProcessID,
                    parent: entry.th32ParentProcessID,
                    name: String::from_utf16_lossy(&entry.szExeFile[..end]),
                });
                ok = Process32NextW(snapshot, &mut entry).is_ok();
            }
            let _ = CloseHandle(snapshot);
        }
        out
    }

    /// 返回 (私有提交字节, 工作集字节)；取不到时返回 None（进程可能已退出）。
    /// `PrivateUsage` 只存在于 EX 结构体，按 EX 大小请求，再 cast 成基础结构体指针。
    fn memory_of(pid: u32) -> Option<(usize, usize)> {
        unsafe {
            let handle: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut counters = PROCESS_MEMORY_COUNTERS_EX {
                cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                ..Default::default()
            };
            let ok = GetProcessMemoryInfo(
                handle,
                &mut counters as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
            .is_ok();
            let _ = CloseHandle(handle);
            ok.then_some((counters.PrivateUsage, counters.WorkingSetSize))
        }
    }

    pub fn report() -> MemReport {
        let all = snapshot();
        let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
        for (index, entry) in all.iter().enumerate() {
            children.entry(entry.parent).or_default().push(index);
        }
        // 从自身出发按父链做广度遍历，避免把无关进程算进来。
        let mut result: Vec<ProcMem> = Vec::new();
        let mut queue = vec![std::process::id()];
        let mut seen: HashMap<u32, ()> = HashMap::new();
        while let Some(pid) = queue.pop() {
            if seen.insert(pid, ()).is_some() {
                continue;
            }
            let Some(entry) = all.iter().find(|item| item.pid == pid) else {
                continue;
            };
            let (private_bytes, working_bytes) = memory_of(pid).unwrap_or((0, 0));
            result.push(ProcMem {
                pid,
                parent: entry.parent,
                name: entry.name.clone(),
                role: role_of(&entry.name).to_string(),
                private_mb: mb(private_bytes),
                working_mb: mb(working_bytes),
            });
            if let Some(kids) = children.get(&pid) {
                for &index in kids {
                    queue.push(all[index].pid);
                }
            }
        }
        result.sort_by(|a, b| b.private_mb.total_cmp(&a.private_mb));
        let total_private: f64 = result.iter().map(|p| p.private_mb).sum();
        let total_working: f64 = result.iter().map(|p| p.working_mb).sum();
        MemReport {
            total_private_mb: (total_private * 10.0).round() / 10.0,
            total_working_mb: (total_working * 10.0).round() / 10.0,
            processes: result,
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::MemReport;
    pub fn report() -> MemReport {
        MemReport {
            total_private_mb: 0.0,
            total_working_mb: 0.0,
            processes: Vec::new(),
        }
    }
}

#[tauri::command]
pub fn mem_report() -> MemReport {
    platform::report()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_contains_self_and_totals_match() {
        let report = platform::report();
        if cfg!(windows) {
            assert!(
                report.processes.iter().any(|p| p.pid == std::process::id()),
                "采样结果必须包含自身进程"
            );
            let sum: f64 = report.processes.iter().map(|p| p.private_mb).sum();
            assert!((sum - report.total_private_mb).abs() < 1.0);
            assert!(report.processes.windows(2).all(|w| w[0].private_mb >= w[1].private_mb));
        }
    }

    #[test]
    fn role_classification() {
        assert_eq!(role_of("Sonora.exe"), "core");
        assert_eq!(role_of("msedgewebview2.exe"), "webview");
        assert_eq!(role_of("explorer.exe"), "other");
    }
}
