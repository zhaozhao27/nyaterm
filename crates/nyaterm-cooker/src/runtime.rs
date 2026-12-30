//! 后台运行时：独占一条控制连接，串行执行命令，把结果放进事件队列。
//!
//! UI 只负责 `send` 与定时 `drain`；所有 TCP 与烧录轮询都在这条工作线程里，
//! 不占 UI 线程。sidecar 的连接断开后自动重连。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::model::{Binding, Catalog, DeviceList, DeviceRef, FlashScope, Status, TtyId};
use crate::{ControlClient, sidecar};

const TICK: Duration = Duration::from_millis(300);
const RETRY: Duration = Duration::from_secs(1);

// 不派生 Debug：Configure 带凭据，任何 {:?} 都可能把它写进日志。
pub enum Command {
    /// 状态、设备、绑定、目录全量；目录要访问 cookerd，只在需要时发。
    Refresh,
    /// 只取状态、设备与绑定，供面板的定时刷新用。
    RefreshDevices,
    Configure {
        server: String,
        token: String,
    },
    Bind {
        tty: TtyId,
        device: DeviceRef,
        /// 设备被别的 tty 占用时，要抢占的旧绑定 id。
        replace: Option<String>,
    },
    Confirm {
        binding: String,
        tty: TtyId,
    },
    Unbind {
        binding: String,
    },
    Flash {
        binding: String,
        scope: FlashScope,
        catalog: String,
        client_key: String,
        allow_unverified: bool,
    },
    /// 本地整包镜像：从地址 0 写入。
    FlashFile {
        binding: String,
        path: String,
        client_key: String,
    },
    Stop {
        job: u64,
    },
    ServiceInstall,
    ServiceUninstall,
    ServiceStatus,
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum Event {
    Status(Status),
    Devices(DeviceList),
    Catalogs(Vec<Catalog>),
    Bindings(Vec<Binding>),
    Job(crate::client::JobStatus),
    Log(String),
    Service(serde_json::Value),
    Error(String),
    Finished,
}

pub struct Runtime {
    tx: Sender<Command>,
    events: Arc<Mutex<Vec<Event>>>,
}

impl Runtime {
    pub fn spawn(binary: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        std::thread::Builder::new()
            .name("cooker-runtime".into())
            .spawn(move || worker(binary, rx, sink))
            .expect("启动 cooker 运行时线程失败");
        Self { tx, events }
    }

    pub fn send(&self, command: Command) -> bool {
        self.tx.send(command).is_ok()
    }

    pub fn drain(&self) -> Vec<Event> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }
}

fn push(events: &Arc<Mutex<Vec<Event>>>, event: Event) {
    events.lock().unwrap_or_else(|e| e.into_inner()).push(event);
}

fn worker(binary: Option<PathBuf>, rx: Receiver<Command>, events: Arc<Mutex<Vec<Event>>>) {
    let mut client: Option<ControlClient> = None;
    loop {
        let command = match rx.recv_timeout(TICK) {
            Ok(command) => command,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if matches!(command, Command::Shutdown) {
            if let Some(client) = client.as_mut() {
                let _ = client.shutdown();
            }
            push(&events, Event::Finished);
            return;
        }
        if client.is_none() {
            match connect(binary.as_deref()) {
                Ok(found) => client = Some(found),
                Err(err) => {
                    push(&events, Event::Error(format!("{err:#}")));
                    std::thread::sleep(RETRY);
                    continue;
                }
            }
        }
        let Some(active) = client.as_mut() else {
            continue;
        };
        if let Err(err) = execute(active, command, &rx, &events) {
            push(&events, Event::Error(err));
            client = None;
        }
    }
}

fn connect(binary: Option<&std::path::Path>) -> anyhow::Result<ControlClient> {
    let discovery = sidecar::ensure_running(binary)?;
    ControlClient::connect(&discovery)
}

fn execute(
    client: &mut ControlClient,
    command: Command,
    rx: &Receiver<Command>,
    events: &Arc<Mutex<Vec<Event>>>,
) -> Result<(), String> {
    match command {
        Command::Refresh => refresh(client, events),
        Command::RefreshDevices => refresh_devices(client, events),
        Command::Configure { server, token } => {
            client
                .configure(&server, &token)
                .map_err(|err| format!("{err:#}"))?;
            refresh(client, events)
        }
        Command::Bind { tty, device, replace } => {
            client
                .bind(&tty, &device, replace.as_deref())
                .map_err(|err| format!("{err:#}"))?;
            // 绑定不改变目录，只刷新状态/设备/绑定，点击反馈更快。
            refresh_devices(client, events)
        }
        Command::Confirm { binding, tty } => {
            client
                .confirm(&binding, &tty)
                .map_err(|err| format!("{err:#}"))?;
            refresh_devices(client, events)
        }
        Command::Unbind { binding } => {
            client.unbind(&binding).map_err(|err| format!("{err:#}"))?;
            refresh_devices(client, events)
        }
        Command::Flash {
            binding,
            scope,
            catalog,
            client_key,
            allow_unverified,
        } => {
            run_flash(
                client,
                &binding,
                &scope,
                &catalog,
                &client_key,
                allow_unverified,
                rx,
                events,
            )
        }
        Command::FlashFile {
            binding,
            path,
            client_key,
        } => run_file_flash(client, &binding, &path, &client_key, rx, events),
        Command::Stop { job } => client.stop_job(job).map_err(|err| format!("{err:#}")),
        Command::ServiceInstall | Command::ServiceUninstall | Command::ServiceStatus => {
            let action = match command {
                Command::ServiceInstall => "install",
                Command::ServiceUninstall => "uninstall",
                _ => "status",
            };
            client
                .service(action)
                .map(Event::Service)
                .map_err(|err| format!("{err:#}"))
                .map(|event| push(events, event))?;
            push(events, Event::Finished);
            Ok(())
        }
        Command::Shutdown => Ok(()),
    }
}

fn refresh(client: &mut ControlClient, events: &Arc<Mutex<Vec<Event>>>) -> Result<(), String> {
    refresh_devices_events(client, events)?;
    client
        .catalog()
        .map(Event::Catalogs)
        .map_err(|err| format!("{err:#}"))
        .map(|event| push(events, event))?;
    push(events, Event::Finished);
    Ok(())
}

/// 只取本地状态：cookerd 的目录每次都要走网络，定时刷新不必带上。
fn refresh_devices(
    client: &mut ControlClient,
    events: &Arc<Mutex<Vec<Event>>>,
) -> Result<(), String> {
    refresh_devices_events(client, events)?;
    push(events, Event::Finished);
    Ok(())
}

fn refresh_devices_events(
    client: &mut ControlClient,
    events: &Arc<Mutex<Vec<Event>>>,
) -> Result<(), String> {
    client
        .status()
        .map(Event::Status)
        .map_err(|err| format!("{err:#}"))
        .map(|event| push(events, event))?;
    client
        .devices()
        .map(Event::Devices)
        .map_err(|err| format!("{err:#}"))
        .map(|event| push(events, event))?;
    client
        .bindings()
        .map(Event::Bindings)
        .map_err(|err| format!("{err:#}"))
        .map(|event| push(events, event))?;
    Ok(())
}

fn run_flash(
    client: &mut ControlClient,
    binding: &str,
    scope: &FlashScope,
    catalog: &str,
    client_key: &str,
    allow_unverified: bool,
    rx: &Receiver<Command>,
    events: &Arc<Mutex<Vec<Event>>>,
) -> Result<(), String> {
    // 首包丢失时按请求键找回同一次提交，不会重复写盘。
    let job = match client.start_flash(binding, scope, catalog, Some(client_key), allow_unverified) {
        Ok(job) => job,
        Err(err) => match client.list_jobs() {
            Ok(list) => match list.jobs.into_iter().find(|job| {
                if job.client_key != client_key || job.binding != binding || job.catalog != catalog
                {
                    return false;
                }
                // 同一请求键必须对应同一选区：全量看 all 标志，多选比分区集合。
                match scope {
                    FlashScope::All => job.all,
                    FlashScope::Keys(keys) => {
                        let mut wanted: Vec<&str> = keys.iter().map(String::as_str).collect();
                        wanted.sort_unstable();
                        wanted.dedup();
                        let mut got: Vec<&str> =
                            job.keys.iter().map(String::as_str).collect();
                        got.sort_unstable();
                        wanted == got
                    }
                }
            }) {
                Some(found) => {
                    push(
                        events,
                        Event::Log(format!("提交回包丢失，找回作业 {}", found.id)),
                    );
                    found.id
                }
                None => return Err(format!("{err:#}")),
            },
            Err(_) => return Err(format!("{err:#}")),
        },
    };
    follow_job(client, job, rx, events)
}

/// 本地整包镜像：提交后与目录烧录共用同一套作业轮询。
fn run_file_flash(
    client: &mut ControlClient,
    binding: &str,
    path: &str,
    client_key: &str,
    rx: &Receiver<Command>,
    events: &Arc<Mutex<Vec<Event>>>,
) -> Result<(), String> {
    let job = match client.start_flash_file(binding, path, Some(client_key)) {
        Ok(job) => job,
        Err(err) => match client.list_jobs() {
            Ok(list) => match list.jobs.into_iter().find(|job| {
                job.client_key == client_key && job.binding == binding
            }) {
                Some(found) => {
                    push(
                        events,
                        Event::Log(format!("提交回包丢失，找回作业 {}", found.id)),
                    );
                    found.id
                }
                None => return Err(format!("{err:#}")),
            },
            Err(_) => return Err(format!("{err:#}")),
        },
    };
    follow_job(client, job, rx, events)
}

fn follow_job(
    client: &mut ControlClient,
    job: u64,
    rx: &Receiver<Command>,
    events: &Arc<Mutex<Vec<Event>>>,
) -> Result<(), String> {
    let mut from = 0u64;
    loop {
        // 轮询期间也要能停：停止命令直接在这里消费。
        match rx.try_recv() {
            Ok(Command::Stop { job: wanted }) if wanted == job => {
                client.stop_job(job).map_err(|err| format!("{err:#}"))?;
            }
            Ok(Command::Shutdown) => {
                let _ = client.stop_job(job);
                return Err("已请求退出，当前烧录结果按未知处理".into());
            }
            Ok(_) => {
                // 烧录中的其他命令直接丢弃；不带参数打印，避免把凭据写进日志。
                push(events, Event::Log("烧录中忽略了一条命令".into()));
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                let _ = client.stop_job(job);
                return Err("运行时通道已关闭".into());
            }
        }
        let batch = client
            .job_events(job, from)
            .map_err(|err| format!("{err:#}"))?;
        if from < batch.base {
            push(
                events,
                Event::Log(format!("（日志缺失 {} 条）", batch.base - from)),
            );
        }
        for line in &batch.lines {
            push(events, Event::Log(line.clone()));
        }
        from = batch.next;
        let status = client.job_status(job).map_err(|err| format!("{err:#}"))?;
        let finished = status.finished();
        push(events, Event::Job(status));
        if finished {
            push(events, Event::Finished);
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
