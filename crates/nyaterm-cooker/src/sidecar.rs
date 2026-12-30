use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::discovery::{self, Discovery};

const WAIT: Duration = Duration::from_secs(8);

/// 确保 sidecar 在运行：优先复用 discovery 指向的实例，否则拉起一个新进程。
///
/// 拉起的进程脱离 nyaterm：nyaterm 退出不会回收它，下次启动按 discovery 重连。
pub fn ensure_running(override_path: Option<&Path>) -> Result<Discovery> {
    if let Some(found) = discovery::read() {
        if alive(&found) {
            if !found.compatible() {
                bail!(
                    "正在运行的 cooker-agent 与宿主不兼容（控制协议 {}/{:?}-{:?}，宿主 {}）：先退出它，再重开",
                    found.version,
                    found.proto_min,
                    found.proto_max,
                    discovery::VERSION
                );
            }
            return Ok(found);
        }
    }
    let binary = resolve_binary(override_path).context(
        "找不到 cooker-agent：把 sidecar 放到 <nyaterm 目录>/cooker-agent/，或在设置里指定路径",
    )?;
    spawn_detached(&binary)?;
    let started = Instant::now();
    while started.elapsed() < WAIT {
        if let Some(discovery) = discovery::read() {
            if alive(&discovery) {
                return Ok(discovery);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!(
        "cooker-agent 启动后没有写出控制发现文件（{}）",
        binary.display()
    )
}

pub fn alive(discovery: &Discovery) -> bool {
    let Ok(addr) = format!("{}:{}", discovery.host, discovery.port).parse() else {
        return false;
    };
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
}

/// 解析顺序：显式路径 → `<exe_dir>/cooker-agent/cooker-agent[.exe]` → PATH。
pub fn resolve_binary(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = override_path {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    let exe = if cfg!(windows) {
        "cooker-agent.exe"
    } else {
        "cooker-agent"
    };
    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let candidate = dir.join("cooker-agent").join(exe);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn spawn_detached(binary: &Path) -> Result<()> {
    let mut command = Command::new(binary);
    command
        .arg("--cli")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
        .spawn()
        .with_context(|| format!("启动 {} 失败", binary.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dead_discovery_is_not_alive() {
        let discovery = Discovery {
            version: 1,
            host: "127.0.0.1".into(),
            port: 1,
            token: "x".into(),
            pid: 0,
            instance: String::new(),
            agent: String::new(),
            started: 0,
            agent_version: String::new(),
            platform: String::new(),
            target: String::new(),
            ops: Vec::new(),
            proto_min: None,
            proto_max: None,
        };
        assert!(!alive(&discovery));
    }

    #[test]
    fn missing_override_is_not_returned() {
        assert_ne!(
            resolve_binary(Some(Path::new("/definitely/not/here"))),
            Some(PathBuf::from("/definitely/not/here"))
        );
    }
}
