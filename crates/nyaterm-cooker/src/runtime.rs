//! 后台运行时：独占一条控制连接，串行执行命令，把结果放进事件队列。
//!
//! UI 只负责 `send` 与定时 `drain`；所有 TCP 与烧录轮询都在这条工作线程里，
//! 不占 UI 线程。sidecar 的连接断开后自动重连。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::model::{Binding, Catalog, DeviceList, DeviceRef, FlashScope, Status, TtyId};
use crate::client::AgentRejection;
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
    Preview(FlashRequest),
    Flash {
        binding: String,
        device: DeviceRef,
        scope: FlashScope,
        catalog: String,
        client_key: String,
        allow_unverified: bool,
    },
    /// 本地整包镜像：从地址 0 写入。
    FlashFile {
        binding: String,
        device: DeviceRef,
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
pub struct FlashRequest {
    pub session: String,
    pub binding: String,
    pub device: DeviceRef,
    pub scope: FlashScope,
    pub catalog: String,
    pub allow_unverified: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct FlashPreview {
    pub device: DeviceRef,
    pub board: String,
    pub seq: u64,
    pub partitions: Vec<String>,
    pub all: bool,
    pub reboot: bool,
    pub warnings: Vec<String>,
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
    Configured,
    PreviewReady(FlashRequest, FlashPreview),
    PreviewFailed(String),
    CatalogUnavailable(String),
    TrackingUnavailable,
    TrackingRestored,
    StopAccepted,
    StopFailed(String),
    UncertainSubmission,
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

struct PendingSubmission {
    key: String,
    instance: String,
    sent_at: std::time::Instant,
}

struct JobTracking {
    id: u64,
    cursor: u64,
}

fn worker(binary: Option<PathBuf>, rx: Receiver<Command>, events: Arc<Mutex<Vec<Event>>>) {
    let mut client = None;
    let mut tracking: Option<JobTracking> = None;
    let mut pending: Option<PendingSubmission> = None;
    let mut last_job = None;
    let mut last_discovery = None;
    let mut unavailable = false;
    let mut wanted_stop = None;
    loop {
        let command = match rx.recv_timeout(TICK) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some(Command::Stop { job }) = command.as_ref() {
            wanted_stop = Some(*job);
        }
        if matches!(command, Some(Command::Shutdown)) {
            if tracking.is_none() && pending.is_none() {
                if let Some(active) = client.as_mut() {
                    let _ = ControlClient::shutdown(active);
                }
            }
            return;
        }
        if command.is_none() && client.is_none() && tracking.is_none() && pending.is_none() && wanted_stop.is_none() {
            continue;
        }
        if client.is_none() {
            match connect(binary.as_deref()) {
                Ok(found) => client = Some(found),
                Err(err) => {
                    if tracking.is_some() || pending.is_some() {
                        if !unavailable {
                            push(&events, Event::TrackingUnavailable);
                            unavailable = true;
                        }
                    } else {
                        push(&events, Event::Error(format!("{err:#}")));
                    }
                    if command.is_some() {
                        push(&events, Event::Finished);
                    }
                    std::thread::sleep(RETRY);
                    continue;
                }
            }
        }
        let active = client.as_mut().expect("connected above");
        if let Some(job) = wanted_stop {
            match active.stop_job(job) {
                Ok(()) => {
                    wanted_stop = None;
                    push(&events, Event::StopAccepted);
                }
                Err(err) if err.is::<AgentRejection>() => {
                    wanted_stop = None;
                    push(&events, Event::StopFailed(err.to_string()));
                }
                Err(_) => {
                    client = None;
                    if !unavailable {
                        unavailable = true;
                        push(&events, Event::TrackingUnavailable);
                    }
                    continue;
                }
            }
        }
        let inspect_jobs = tracking.is_none()
            && (pending.is_some() || last_discovery.is_none_or(|last: std::time::Instant| last.elapsed() >= Duration::from_secs(2)));
        if inspect_jobs {
            match active.list_jobs() {
                Ok(list) => {
                    last_discovery = Some(std::time::Instant::now());
                    if let Some(submission) = pending.as_ref() {
                        if let Some(job) = list.jobs.iter().find(|job| job.client_key == submission.key) {
                            tracking = Some(JobTracking { id: job.id, cursor: 0 });
                            pending = None;
                        } else if (!list.instance.is_empty() && list.instance != submission.instance)
                            || (submission.sent_at.elapsed() >= Duration::from_secs(120)
                                && active.status().is_ok_and(|status| !status.busy))
                        {
                            pending = None;
                            push(&events, Event::UncertainSubmission);
                        }
                    }
                    if tracking.is_none() && pending.is_none() {
                        if let Some(job) = list.jobs.iter().find(|job| !job.finished())
                            .or_else(|| list.jobs.first().filter(|job| last_job != Some(job.id)))
                        {
                            tracking = Some(JobTracking { id: job.id, cursor: 0 });
                        }
                    }
                }
                Err(_) => {
                    if pending.is_some() && !unavailable {
                        push(&events, Event::TrackingUnavailable);
                        unavailable = true;
                    }
                    client = None;
                    if command.is_some() { push(&events, Event::Finished); }
                    continue;
                }
            }
        }
        if let Some(job) = tracking.as_mut() {
            match poll_job(active, job, &events) {
                Ok(finished) => {
                    if unavailable {
                        push(&events, Event::TrackingRestored);
                        unavailable = false;
                    }
                    if finished {
                        last_job = Some(job.id);
                        tracking = None;
                    }
                }
                Err(err) if err.is::<AgentRejection>() => {
                    last_job = Some(job.id);
                    tracking = None;
                    push(&events, Event::UncertainSubmission);
                }
                Err(_) => {
                    if !unavailable {
                        push(&events, Event::TrackingUnavailable);
                        unavailable = true;
                    }
                    client = None;
                    if command.is_some() { push(&events, Event::Finished); }
                    continue;
                }
            }
        }
        let Some(command) = command else { continue };
        match command {
            Command::Stop { .. } | Command::Shutdown => {}
            Command::Flash { .. } | Command::FlashFile { .. } if tracking.is_some() || pending.is_some() => {
                push(&events, Event::Error("已有烧录作业或未确认的提交".into()));
            }
            Command::Flash { binding, device, scope, catalog, client_key, allow_unverified } => {
                let result = active.submit_flash(&binding, &device, &scope, &catalog, &client_key, allow_unverified);
                record_submission(active, result, client_key, &events, &mut tracking, &mut pending);
                if pending.is_some() { client = None; }
            }
            Command::FlashFile { binding, device, path, client_key } => {
                let result = active.submit_flash_file(&binding, &device, &path, &client_key);
                record_submission(active, result, client_key, &events, &mut tracking, &mut pending);
                if pending.is_some() { client = None; }
            }
            Command::Preview(request) => {
                match active.preview_flash(&request) {
                    Ok(preview) => push(&events, Event::PreviewReady(request, preview)),
                    Err(error) => push(&events, Event::PreviewFailed(error.to_string())),
                }
            }
            Command::Refresh if tracking.is_some() => push(&events, Event::Finished),
            other => {
                if let Err(err) = execute(active, other, &events) {
                    push(&events, Event::Error(err));
                    client = None;
                }
            }
        }
    }
}

fn record_submission(
    active: &ControlClient,
    result: anyhow::Result<u64>,
    client_key: String,
    events: &Arc<Mutex<Vec<Event>>>,
    tracking: &mut Option<JobTracking>,
    pending: &mut Option<PendingSubmission>,
) {
    match result {
        Ok(id) => *tracking = Some(JobTracking { id, cursor: 0 }),
        Err(err) if err.is::<AgentRejection>() => push(events, Event::Error(format!("{err:#}"))),
        Err(_) => {
            *pending = Some(PendingSubmission {
                key: client_key,
                instance: active.submission_instance().to_owned(),
                sent_at: std::time::Instant::now(),
            });
            push(events, Event::TrackingUnavailable);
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
    events: &Arc<Mutex<Vec<Event>>>,
) -> Result<(), String> {
    match command {
        Command::Refresh => refresh(client, events),
        Command::RefreshDevices => refresh_devices(client, events),
        Command::Configure { server, token } => {
            client
                .configure(&server, &token)
                .map_err(|err| format!("{err:#}"))?;
            push(events, Event::Configured);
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
        Command::Flash { .. } | Command::FlashFile { .. } | Command::Stop { .. } | Command::Preview(_) => Ok(()),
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
    match client.catalog() {
        Ok(catalogs) => push(events, Event::Catalogs(catalogs)),
        Err(error) if error.is::<AgentRejection>() => {
            push(events, Event::CatalogUnavailable(error.to_string()));
        }
        Err(error) => return Err(format!("{error:#}")),
    }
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

fn poll_job(
    client: &mut ControlClient,
    job: &mut JobTracking,
    events: &Arc<Mutex<Vec<Event>>>,
) -> anyhow::Result<bool> {
    let status = client.job_status(job.id)?;
    let batch = client.job_events(job.id, job.cursor)?;
    if job.cursor < batch.base {
        push(events, Event::Log(format!("（日志缺失 {} 条）", batch.base - job.cursor)));
    }
    for line in batch.lines {
        push(events, Event::Log(line));
    }
    job.cursor = batch.next;
    let finished = status.finished();
    push(events, Event::Job(status));
    Ok(finished)
}
