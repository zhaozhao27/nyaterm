//! Cooker 侧边栏：串口会话 ↔ USB 设备绑定、烧录与作业日志。
//!
//! 所有 sidecar 通信都在 [`nyaterm_cooker::Runtime`] 的工作线程里；本模块只在
//! 200 ms 的泵里取事件、改状态。

mod adb;
mod panel;
mod selection;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use gpui::{Context, PathPromptOptions};
use nyaterm_cooker::model::{
    Binding, Catalog, DeviceList, DeviceRef, FlashScope, Status, TtyId,
};
use nyaterm_cooker::runtime::{FlashPreview, FlashRequest};
use nyaterm_cooker::{Command, Event, Runtime, client::JobStatus};
use nyaterm_files::adb::AdbFileService;
use nyaterm_transport::SessionKind;
use rust_i18n::t;

use crate::features::NyaTermApp;
use crate::models::SessionLaunchConfig;

const PUMP_INTERVAL: Duration = Duration::from_millis(200);
/// 面板关着、没有串口会话也没有任务时的泵间隔。
const IDLE_INTERVAL: Duration = Duration::from_secs(1);
const LOG_KEEP: usize = 400;

#[derive(Clone)]
struct LocalImage {
    path: PathBuf,
    size: Option<u64>,
}

/// 每个串口窗口独立的选择状态：固件、分区勾选、下拉展开与型号豁免。
#[derive(Clone, Default)]
pub(in crate::features) struct CookerSessionUi {
    /// 选中的固件（workspace, board）：选中它就选定了工程与板子。
    pub(in crate::features) selected_catalog: Option<String>,
    /// 固件下拉是否展开。
    pub(in crate::features) catalog_menu_open: bool,
    /// 设备下拉是否展开。
    pub(in crate::features) device_menu_open: bool,
    /// 当前固件下勾选的分区键。
    pub(in crate::features) selected_entries: HashSet<String>,
    /// 型号豁免绑定的目标：(binding id, catalog id)；只对打开时的这一对生效。
    pub(in crate::features) allow_unverified: Option<(String, String)>,
    /// 本地整包镜像；有值时面板只做整包烧录，不显示分区表。
    local_image: Option<LocalImage>,
    /// 二次确认关联当时显示的设备与镜像。
    confirm_local_image: Option<(Binding, PathBuf)>,
}

/// 设备下拉的一行：全部 adb/fastboot 设备，已绑在别的窗口的标出占用者。
pub(in crate::features) struct CookerDeviceRow {
    pub kind: String,
    pub serial: String,
    pub usb_port: Option<String>,
    pub state: String,
    /// 已绑在别的串口窗口时：(那个窗口的端口名, 旧绑定 id)；本窗口自己的绑定不算占用。
    pub owner: Option<(String, String)>,
    /// 显示用的类别：adb / fastboot / bootrom / burner（身份比较仍用 `kind`）。
    pub label_kind: String,
}

pub(in crate::features) struct CookerFeatureState {
    runtime: Option<Runtime>,
    pump: Option<gpui::Task<()>>,
    pub(in crate::features) status: Option<Status>,
    pub(in crate::features) devices: DeviceList,
    pub(in crate::features) catalogs: Vec<Catalog>,
    pub(in crate::features) bindings: Vec<Binding>,
    pub(in crate::features) job: Option<JobStatus>,
    pub(in crate::features) service: Option<serde_json::Value>,
    pub(in crate::features) configuring: bool,
    pub(in crate::features) configuration_saved: bool,
    pub(in crate::features) catalog_access: Option<Result<(), String>>,
    tracking_unavailable: bool,
    stop_requested: bool,
    preview_pending: bool,
    flash_preview: Option<(FlashRequest, FlashPreview)>,

    pub(in crate::features) logs: VecDeque<String>,
    pub(in crate::features) error: Option<String>,
    pub(in crate::features) busy: bool,
    /// 面板本轮是否渲染过：决定选设备时要不要定时刷新列表。
    panel_seen: bool,
    /// 按串口会话（session id）分开的选择状态；面板只读写当前窗口那一份。
    session_ui: HashMap<String, CookerSessionUi>,
    /// 下拉里挑中、还没提交绑定的设备：(tty 键, 设备)。
    pub(in crate::features) pending_device: Option<(String, DeviceRef)>,
    /// 已处理到的变化版本：(固件键, 分区键) -> changed_seq。
    pub(in crate::features) acked_changes: HashMap<(String, String), u64>,
    /// 已处理到的布局版本：固件键 -> layout_seq。
    pub(in crate::features) acked_layout: HashMap<String, u64>,
    /// 最近一次收到 agent 状态的时刻；过期后按「未响应」显示。
    pub(in crate::features) status_seen: Option<std::time::Instant>,
    /// 提交中的烧录：(会话 id, 固件键, 目录 id, 是否全量, 布局版本)；完成时只清这个会话。
    flash_catalog: Option<(String, String, String, bool, u64)>,
    /// 200ms 泵的计数：选设备时每秒刷新一次列表，插拔能实时看到。
    pump_tick: u32,
    flash_key: Option<String>,
    /// 串口会话可用的 adb 文件服务。持有一份 `Arc` 充当消费者，避免设备回收。
    adb_leases: HashMap<String, Arc<AdbFileService>>,
    /// 正在建立的 adb 文件服务及其取消标记。
    adb_pending: HashMap<String, Arc<AtomicBool>>,
    /// 本轮需要的设备键；绑定完成时据此判断是否已被撤销。
    adb_wanted: HashSet<String>,
    /// 每个设备键当前尝试的代次：旧回调不能发布结果，也不能移除新任务。
    adb_attempt: HashMap<String, u64>,
    adb_attempt_seq: u64,
    /// 绑定失败后的重试时刻，避免 200ms 泵把失败变成重试风暴。
    adb_retry_at: HashMap<String, std::time::Instant>,
    /// 已发出、尚未回 Finished 的刷新；期间不再叠加新刷新。
    refresh_pending: bool,
}

impl Default for CookerFeatureState {
    fn default() -> Self {
        Self {
            runtime: None,
            pump: None,
            status: None,
            devices: DeviceList::default(),
            catalogs: Vec::new(),
            bindings: Vec::new(),
            job: None,
            service: None,
            configuring: false,
            configuration_saved: false,
            catalog_access: None,
            tracking_unavailable: false,
            stop_requested: false,
            preview_pending: false,
            flash_preview: None,

            logs: VecDeque::new(),
            error: None,
            busy: false,
            panel_seen: false,
            session_ui: HashMap::new(),
            pending_device: None,
            acked_changes: HashMap::new(),
            acked_layout: HashMap::new(),
            status_seen: None,
            flash_catalog: None,
            pump_tick: 0,
            flash_key: None,
            adb_leases: HashMap::new(),
            adb_pending: HashMap::new(),
            adb_wanted: HashSet::new(),
            adb_attempt: HashMap::new(),
            adb_attempt_seq: 0,
            adb_retry_at: HashMap::new(),
            refresh_pending: false,
        }
    }
}

impl CookerFeatureState {
    pub(in crate::features) fn send(&self, command: Command) -> bool {
        self.runtime
            .as_ref()
            .map(|runtime| runtime.send(command))
            .unwrap_or(false)
    }

    fn push_log(&mut self, line: String) {
        if self.logs.len() >= LOG_KEEP {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }
}

impl NyaTermApp {
    pub(in crate::features) fn ensure_cooker_pump(&mut self, cx: &mut Context<Self>) {
        if self.cooker.runtime.is_none() {
            let runtime = Runtime::spawn(None);
            let _ = runtime.send(Command::Refresh);
            let _ = runtime.send(Command::ServiceStatus);
            self.cooker.runtime = Some(runtime);
        }
        if self.cooker.pump.is_some() {
            return;
        }
        self.cooker.pump = Some(cx.spawn(async move |this, cx| {
            let mut interval = PUMP_INTERVAL;
            loop {
                cx.background_executor().timer(interval).await;
                match this.update(cx, |this, cx| {
                    let next = this.cooker_pump_interval();
                    this.drain_cooker_events(cx);
                    next
                }) {
                    Ok(next) => interval = next,
                    Err(_) => break,
                }
            }
        }));
    }

    /// 有面板、任务或串口会话时按 200ms 跟手，否则退避到 1s。
    fn cooker_pump_interval(&self) -> Duration {
        let serial = self
            .session
            .ordered_sessions()
            .iter()
            .any(|info| info.kind == SessionKind::Serial);
        let job_running = self
            .cooker
            .job
            .as_ref()
            .map(|job| !job.finished())
            .unwrap_or(false);
        if self.cooker.panel_seen || self.cooker.busy || job_running || serial {
            PUMP_INTERVAL
        } else {
            IDLE_INTERVAL
        }
    }

    fn drain_cooker_events(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.cooker.runtime.as_ref() else {
            return;
        };
        let events = runtime.drain();
        self.cooker.pump_tick = self.cooker.pump_tick.wrapping_add(1);
        // 面板可见时设备列表按 1s 跟手，目录每 10s 才取一次（要访问 cookerd），
        // 打开固件下拉、作业结束和手动刷新会立即补一次目录。
        // 面板不可见但开着串口会话时只维护绑定快照，2s 一拍且不带目录。
        // 上一拍还没回来就不发新指令，避免队列堆积让按钮点击排在刷新后面。
        let settings_open = self.settings.has_settings_draft()
            && self.shell.settings_active_tab() == crate::models::SettingsTab::Cooker;
        if self.cooker.panel_seen {
            if self.cooker.pump_tick % 50 == 0 {
                self.request_cooker_refresh(true);
            } else if self.cooker.pump_tick % 5 == 0 {
                self.request_cooker_refresh(false);
            }
        } else if settings_open && self.cooker.pump_tick % 10 == 0 {
            self.request_cooker_refresh(true);
        } else if self.cooker.pump_tick % 10 == 0
            && self
                .session
                .ordered_sessions()
                .iter()
                .any(|info| info.kind == SessionKind::Serial)
        {
            self.request_cooker_refresh(false);
        }
        if self.cooker.pump_tick % 5 == 0
            && self.settings.has_settings_draft()
            && self.shell.settings_active_tab() == crate::models::SettingsTab::Cooker
            && self.cooker.service.is_none()
            && !self.cooker.busy
            && !self.cooker.configuring
            && !self.cooker.refresh_pending
            && self.cooker_send(Command::ServiceStatus)
        {
            self.cooker.refresh_pending = true;
        }
        self.cooker.panel_seen = false;
        if events.is_empty() {
            // 会话开关、串口插拔不产生事件，但会改变文件后端。
            self.sync_cooker_adb(cx);
            return;
        }
        // 设置页只关心状态与服务，设备/绑定/config 变化不必重绘它。
        let mut settings_dirty = false;
        for event in events {
            match event {
                Event::Status(status) => {
                    settings_dirty = true;
                    if self.cooker.status.is_none()
                        && let Some(field) = self.existing_text_input("settings.cooker.server")
                        && field.read(cx).value(cx).is_empty()
                    {
                        self.reset_text_input("settings.cooker.server", &status.server, cx);
                    }
                    // 状态轮询成功不代表目录可用：错误只在目录刷新成功时清除，
                    // 否则每次轮询都会把同一条错误先清掉再写回，面板一直闪。
                    self.cooker.busy = status.busy || self.cooker.tracking_unavailable
                        || self.cooker.job.as_ref().is_some_and(|job| !job.finished());
                    self.cooker.status_seen = Some(std::time::Instant::now());
                    self.cooker.status = Some(status);
                }
                Event::Devices(devices) => self.cooker.devices = devices,
                Event::Catalogs(catalogs) => {
                    self.cooker.catalog_access = Some(Ok(()));
                    settings_dirty = true;
                    self.cooker.catalogs = catalogs;
                    // 勾选项跟着各自的固件走：目录变了就只留还存在的分区键。
                    let catalogs = self.cooker.catalogs.clone();
                    for ui in self.cooker.session_ui.values_mut() {
                        let valid: HashSet<String> = ui
                            .selected_catalog
                            .as_ref()
                            .and_then(|id| catalogs.iter().find(|catalog| &catalog.id == id))
                            .map(|catalog| {
                                catalog.entries.iter().map(|entry| entry.key.clone()).collect()
                            })
                            .unwrap_or_default();
                        ui.selected_entries.retain(|key| valid.contains(key));
                    }
                }
                Event::Bindings(bindings) => {
                    for ui in self.cooker.session_ui.values_mut() {
                        if ui.confirm_local_image.as_ref().is_some_and(|(target, _)| {
                            !bindings.contains(target)
                        }) {
                            ui.confirm_local_image = None;
                        }
                    }
                    self.cooker.bindings = bindings;
                }
                Event::Job(job) => {
                    self.cooker.busy = !job.finished();
                    self.cooker.stop_requested = !job.finished() && job.stop_requested;
                    self.cooker.tracking_unavailable = false;
                    settings_dirty = true;
                    if job.finished() {
                        self.acknowledge_flash(&job);
                        self.cooker.flash_key = None;
                        // 型号豁免只对这一次提交有效：只清发起这次烧录的窗口。
                        let session = self
                            .cooker
                            .flash_catalog
                            .as_ref()
                            .map(|flash| flash.0.clone());
                        if let Some(ui) = session
                            .and_then(|id| self.cooker.session_ui.get_mut(&id))
                        {
                            ui.allow_unverified = None;
                        }
                    }
                    let finished = job.finished();
                    self.cooker.job = Some(job);
                    if finished {
                        // 烧录会改动服务端的版本号，立即补一次目录，别等 10s 轮询。
                        self.request_cooker_refresh(true);
                    }
                }
                Event::Log(line) => self.cooker.push_log(line),
                Event::Service(service) => {
                    if self.cooker.status.is_none() {
                        self.cooker.refresh_pending = false;
                        self.request_cooker_refresh(false);
                    }
                    self.cooker.service = Some(service);
                    settings_dirty = true;
                }
                Event::Configured => {
                    self.cooker.configuring = false;
                    self.cooker.configuration_saved = true;
                    self.reset_text_input("settings.cooker.token", "", cx);
                    settings_dirty = true;
                }
                Event::PreviewReady(request, preview) => {
                    self.cooker.preview_pending = false;
                    self.cooker.flash_preview = Some((request, preview));
                }
                Event::PreviewFailed(error) => {
                    self.cooker.preview_pending = false;
                    self.cooker.error = Some(error);
                }
                Event::CatalogUnavailable(message) => {
                    self.cooker.catalog_access = Some(Err(message));
                    settings_dirty = true;
                }
                Event::TrackingUnavailable => {
                    self.cooker.tracking_unavailable = true;
                    self.cooker.busy = true;
                    settings_dirty = true;
                }
                Event::TrackingRestored => {
                    self.cooker.tracking_unavailable = false;
                    settings_dirty = true;
                }
                Event::StopAccepted => self.cooker.stop_requested = true,
                Event::StopFailed(error) => {
                    self.cooker.stop_requested = false;
                    self.cooker.error = Some(error);
                }
                Event::UncertainSubmission => {
                    self.cooker.tracking_unavailable = false;
                    self.cooker.busy = false;
                    self.cooker.job = None;
                    self.cooker.stop_requested = false;
                    self.cooker.flash_key = None;
                    self.cooker.flash_catalog = None;
                    self.cooker.error = Some(t!("cooker.jobOutcomeUnknown").to_string());
                    self.request_cooker_refresh(false);
                    settings_dirty = true;
                }
                Event::Error(message) => {
                    settings_dirty = true;
                    self.cooker.preview_pending = false;
                    self.cooker.configuring = false;
                    self.cooker.error = Some(message);
                    if !self.cooker.tracking_unavailable
                        && self.cooker.job.as_ref().is_none_or(JobStatus::finished)
                    {
                        self.cooker.busy = false;
                        self.cooker.flash_catalog = None;
                        self.cooker.flash_key = None;
                    }
                    // 连接断开时不会再有 Finished，别把刷新节流卡死。
                    self.cooker.refresh_pending = false;
                }
                Event::Finished => self.cooker.refresh_pending = false,
            }
        }
        // 先应用新快照再重算，避免多跑一轮旧绑定。
        self.sync_cooker_adb(cx);
        if settings_dirty {
            self.request_settings_panel_refresh(cx);
        }
        cx.notify();
    }

    fn cooker_send(&mut self, command: Command) -> bool {
        self.cooker.send(command)
    }

    /// 当前标签页的串口会话：(session id, 显示名, 绑定身份)。
    pub(in crate::features) fn cooker_current_tty(&self) -> Option<(String, String, TtyId)> {
        let id = self.session.active_id()?.to_string();
        let info = self.session.session_info(&id)?;
        let tty = self.cooker_tty(&id)?;
        Some((id, info.name, tty))
    }

    /// 当前标签页对应的绑定。
    pub(in crate::features) fn cooker_current_binding(&self) -> Option<Binding> {
        let (_, _, tty) = self.cooker_current_tty()?;
        let key = tty.key();
        self.cooker
            .bindings
            .iter()
            .find(|binding| binding.tty.key() == key)
            .cloned()
    }

    pub(in crate::features) fn cooker_session_id(&self) -> Option<String> {
        self.cooker_current_tty().map(|(id, _, _)| id)
    }

    /// 当前窗口自己的选择状态；没碰过就按「最新固件」给默认值，不写回。
    pub(in crate::features) fn cooker_ui(&self) -> CookerSessionUi {
        let Some(id) = self.cooker_session_id() else {
            return CookerSessionUi::default();
        };
        if let Some(ui) = self.cooker.session_ui.get(&id) {
            return (*ui).clone();
        }
        CookerSessionUi {
            selected_catalog: self
                .cooker
                .catalogs
                .iter()
                .max_by_key(|catalog| catalog.seq)
                .map(|catalog| catalog.id.clone()),
            ..Default::default()
        }
    }

    pub(in crate::features) fn cooker_ui_mut(&mut self) -> Option<&mut CookerSessionUi> {
        let id = self.cooker_session_id()?;
        // 首次写入要带上读路径的默认值（最新固件），否则一操作就丢固件。
        if !self.cooker.session_ui.contains_key(&id) {
            let default = self.cooker_ui();
            self.cooker.session_ui.insert(id.clone(), default);
        }
        self.cooker.session_ui.get_mut(&id)
    }

    /// 全部设备；已绑在别的会话上的照样列出，`owner` 是占用者的端口名。
    pub(in crate::features) fn cooker_device_rows(&self, tty_key: &str) -> Vec<CookerDeviceRow> {
        let mut rows: Vec<CookerDeviceRow> = Vec::new();
        for device in &self.cooker.devices.adb {
            rows.push(CookerDeviceRow {
                kind: "adb".to_string(),
                serial: device.serial.clone(),
                usb_port: device.usb_port.clone(),
                state: device.state.clone(),
                owner: None,
                label_kind: "adb".to_string(),
            });
        }
        for device in &self.cooker.devices.fastboot {
            rows.push(CookerDeviceRow {
                kind: "fastboot".to_string(),
                serial: device.serial.clone(),
                usb_port: device.usb_port.clone(),
                state: "fastboot".to_string(),
                owner: None,
                label_kind: "fastboot".to_string(),
            });
        }
        for device in &self.cooker.devices.bootrom {
            rows.push(CookerDeviceRow {
                kind: "bootrom".to_string(),
                // 没有 serial/chipid：身份就是 cpu_info（bootrom 是芯片名，burner 是 PRJ）。
                serial: device.cpu_info.clone(),
                usb_port: None,
                state: device.locate.clone(),
                owner: None,
                label_kind: if device.state.is_empty() {
                    "bootrom".to_string()
                } else {
                    device.state.clone()
                },
            });
        }
        for row in &mut rows {
            row.owner = self
                .cooker
                .bindings
                .iter()
                .find(|binding| {
                    binding.tty.key() != tty_key && binding_matches_row(binding, row)
                })
                .map(|binding| (binding.tty.port_name.clone(), binding.id.clone()));
        }
        rows
    }

    /// 串口会话的绑定身份：端口名 + USB 桥信息。
    fn cooker_tty(&self, session_id: &str) -> Option<TtyId> {
        let metadata = self.session.metadata(session_id)?;
        let SessionLaunchConfig::Serial(config) = &metadata.launch_config else {
            return None;
        };
        let info = self
            .connection_state
            .serial_ports()
            .iter()
            .find(|port| port.port_name == config.port_name);
        Some(TtyId {
            port_name: config.port_name.clone(),
            usb_serial: info.and_then(|port| port.usb_serial.clone()),
            vid: info.and_then(|port| port.usb_vid),
            pid: info.and_then(|port| port.usb_pid),
        })
    }

    pub(in crate::features) fn cooker_refresh(&mut self) {
        self.request_cooker_refresh(true);
    }

    /// 选本地整包镜像：选中后该会话进入整包烧录模式。
    pub(in crate::features) fn cooker_pick_local_image(&mut self, cx: &mut Context<Self>) {
        if self.cooker.busy || !self.cooker_current_binding().is_some_and(|binding| binding.supports_whole_image()) {
            self.cooker.error = Some(t!("cooker.wholeImageRequiresFastboot").to_string());
            cx.notify();
            return;
        }
        let Some(session_id) = self.cooker_session_id() else {
            return;
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("cooker.selectLocalFile").to_string().into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let image = cx
                .background_executor()
                .spawn(async move {
                    let size = std::fs::metadata(&path).ok().map(|metadata| metadata.len());
                    LocalImage { path, size }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.cooker_session_id().as_ref() != Some(&session_id) {
                    return;
                }
                if let Some(ui) = this.cooker_ui_mut() {
                    ui.local_image = Some(image);
                    ui.confirm_local_image = None;
                    ui.catalog_menu_open = false;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::features) fn cooker_clear_local_image(&mut self, cx: &mut Context<Self>) {
        if let Some(ui) = self.cooker_ui_mut() {
            ui.local_image = None;
            ui.confirm_local_image = None;
        }
        cx.notify();
    }

    fn cooker_confirm_or_flash_local(
        &mut self,
        session_id: &str,
        binding: Binding,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.cooker.busy
            || !binding.supports_whole_image()
            || self.cooker_session_id().as_deref() != Some(session_id)
            || self.cooker_current_binding().as_ref() != Some(&binding)
        {
            return;
        }
        let Some(ui) = self.cooker_ui_mut() else {
            return;
        };
        if ui.local_image.as_ref().map(|image| &image.path) != Some(&path) {
            return;
        }
        let confirmation = (binding, path);
        if ui.confirm_local_image.as_ref() != Some(&confirmation) {
            ui.confirm_local_image = Some(confirmation);
            cx.notify();
            return;
        }
        ui.confirm_local_image = None;
        let (binding, path) = confirmation;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| time.as_nanos())
            .unwrap_or(0);
        let Some(device) = binding.resolved_device() else { return };
        if self.cooker_send(Command::FlashFile {
            binding: binding.id,
            device,
            path: path.to_string_lossy().into_owned(),
            client_key: format!("file-{}-{nanos}", std::process::id()),
        }) {
            self.cooker.busy = true;
            self.cooker.job = None;
            self.cooker.logs.clear();
        } else {
            self.cooker.error = Some(t!("cooker.error.runtimeGone").to_string());
        }
        cx.notify();
    }

    /// 发一次刷新；已有刷新在途或正在烧录时跳过，`full` 才带目录。
    fn request_cooker_refresh(&mut self, full: bool) {
        if self.cooker.refresh_pending || self.cooker.busy {
            return;
        }
        let command = if full {
            Command::Refresh
        } else {
            Command::RefreshDevices
        };
        if self.cooker_send(command) {
            self.cooker.refresh_pending = true;
        }
    }

    pub(in crate::features) fn cooker_configure_from(
        &mut self,
        cx: &mut Context<Self>,
        server_id: &str,
        token_id: &str,
    ) {
        if self.cooker.busy || self.cooker.configuring {
            return;
        }
        self.cooker.configuration_saved = false;
        let server = self
            .existing_text_input(server_id)
            .map(|input| input.read(cx).value(cx))
            .unwrap_or_default();
        let token = self
            .existing_text_input(token_id)
            .map(|input| input.read(cx).value(cx))
            .unwrap_or_default();
        if server.trim().is_empty() || token.trim().is_empty() {
            self.cooker.error = Some(t!("cooker.error.needServer").to_string());
        } else if self.cooker_send(Command::Configure {
            server: server.trim().to_string(),
            token: token.trim().to_string(),
        }) {
            self.cooker.error = None;
            self.cooker.configuring = true;
        } else {
            self.cooker.error = Some(t!("cooker.error.runtimeGone").to_string());
        }
        self.request_settings_panel_refresh(cx);
        cx.notify();
    }

    /// 下拉里选中设备：只记下来，绑定由右侧按钮提交。
    pub(in crate::features) fn cooker_pick_device(
        &mut self,
        session_id: String,
        kind: String,
        serial: String,
        usb_port: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(tty) = self.cooker_tty(&session_id) else {
            self.cooker.error = Some(t!("cooker.error.notSerial").to_string());
            cx.notify();
            return;
        };
        self.cooker.pending_device = Some((
            tty.key(),
            DeviceRef {
                kind,
                serial,
                usb_port,
            },
        ));
        if let Some(ui) = self.cooker_ui_mut() {
            ui.device_menu_open = false;
        }
        cx.notify();
    }

    /// 把下拉里选中的设备绑到当前会话。
    pub(in crate::features) fn cooker_bind_pending(
        &mut self,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(tty) = self.cooker_tty(&session_id) else {
            self.cooker.error = Some(t!("cooker.error.notSerial").to_string());
            cx.notify();
            return;
        };
        let key = tty.key();
        let Some((pending_tty, device)) = self.cooker.pending_device.clone() else {
            self.cooker.error = Some(t!("cooker.error.needDevice").to_string());
            cx.notify();
            return;
        };
        if pending_tty != key {
            self.cooker.error = Some(t!("cooker.error.needDevice").to_string());
            cx.notify();
            return;
        }
        // 候选必须还在当前设备列表里；已被别的窗口占用就显式抢占（用户看得到占用标记）。
        let rows = self.cooker_device_rows(&key);
        let Some(row) = rows.iter().find(|row| {
            row.kind == device.kind && row.serial == device.serial && row.usb_port == device.usb_port
        }) else {
            self.cooker.pending_device = None;
            self.cooker.error = Some(t!("cooker.error.needDevice").to_string());
            cx.notify();
            return;
        };
        let replace = row.owner.as_ref().map(|(_, id)| id.clone());
        if !self.cooker_send(Command::Bind {
            tty,
            device,
            replace,
        }) {
            self.cooker.error = Some(t!("cooker.error.runtimeGone").to_string());
            cx.notify();
            return;
        }
        self.cooker.pending_device = None;
    }

    pub(in crate::features) fn cooker_unbind_id(&mut self, binding: String) {
        self.cooker_send(Command::Unbind { binding });
    }

    /// 提交烧录。`binding` / `catalog_id` 是按钮渲染时看到的身份：任何一个变了都拒绝，
    /// 不把用户没看见的设备或固件烧下去。
    fn cooker_preview_flash(&mut self, all: bool, cx: &mut Context<Self>) {
        if self.cooker.busy || self.cooker.preview_pending {
            return;
        }
        let Some(session) = self.cooker_session_id() else { return };
        let Some(binding) = self.cooker_current_binding() else { return };
        let Some(device) = binding.resolved_device() else { return };
        let Some(catalog) = self.cooker_selected_catalog() else { return };
        let ui = self.cooker_ui();
        let scope = if all {
            FlashScope::All
        } else {
            let mut keys: Vec<_> = ui.selected_entries.into_iter().collect();
            keys.sort();
            if keys.is_empty() { return; }
            FlashScope::Keys(keys)
        };
        let request = FlashRequest {
            session,
            allow_unverified: ui.allow_unverified == Some((binding.id.clone(), catalog.id.clone())),
            binding: binding.id,
            device,
            scope,
            catalog: catalog.id.clone(),
        };
        self.cooker.flash_preview = None;
        self.cooker.error = None;
        if self.cooker_send(Command::Preview(request)) {
            self.cooker.preview_pending = true;
        } else {
            self.cooker.error = Some(t!("cooker.error.runtimeGone").to_string());
        }
        cx.notify();
    }

    fn cooker_confirm_preview(&mut self, cx: &mut Context<Self>) {
        let Some((request, _)) = self.cooker.flash_preview.take() else { return };
        let binding = self.cooker_current_binding();
        let catalog = self.cooker_selected_catalog().cloned();
        let current_session = self.cooker_session_id();
        let mut current_keys: Vec<_> = self.cooker_ui().selected_entries.into_iter().collect();
        current_keys.sort();
        let same_scope = match &request.scope {
            FlashScope::All => true,
            FlashScope::Keys(keys) => *keys == current_keys,
        };
        if self.cooker.busy || current_session.as_ref() != Some(&request.session)
            || !binding.as_ref().is_some_and(|binding| binding.id == request.binding
                && binding.resolved_device().as_ref() == Some(&request.device))
            || !catalog.as_ref().is_some_and(|catalog| catalog.id == request.catalog)
            || !same_scope
            || (request.allow_unverified && self.cooker_ui().allow_unverified
                != Some((request.binding.clone(), request.catalog.clone())))
        {
            self.cooker.error = Some(t!("cooker.error.staleTarget").to_string());
            cx.notify();
            return;
        }
        let Some(catalog) = catalog else { return };
        let firmware = format!("{}/{}", catalog.workspace, catalog.board);
        let all = matches!(request.scope, FlashScope::All);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let client_key = format!("{}-{nanos}", std::process::id());
        if let Some(ui) = self.cooker_ui_mut() {
            ui.allow_unverified = None;
        }
        if self.cooker_send(Command::Flash {
            binding: request.binding,
            device: request.device,
            scope: request.scope,
            catalog: request.catalog,
            client_key: client_key.clone(),
            allow_unverified: request.allow_unverified,
        }) {
            self.cooker.flash_catalog = Some((request.session, firmware, catalog.id, all, catalog.layout_seq));
            self.cooker.flash_key = Some(client_key);
            self.cooker.busy = true;
            self.cooker.job = None;
            self.cooker.logs.clear();
        } else {
            self.cooker.error = Some(t!("cooker.error.runtimeGone").to_string());
        }
        cx.notify();
    }

    pub(in crate::features) fn cooker_service(&mut self, action: &str) {
        let command = match action {
            "install" => Command::ServiceInstall,
            "uninstall" => Command::ServiceUninstall,
            _ => Command::ServiceStatus,
        };
        self.cooker_send(command);
    }

    pub(in crate::features) fn cooker_stop(&mut self) {
        if let Some(job) = self.cooker.job.as_ref() {
            self.cooker_send(Command::Stop { job: job.id });
        }
    }
}

/// 同一台物理设备：USB 口一致；口缺失时按 serial 或 chipid（换模式后 serial 会变）。
fn binding_matches_row(binding: &Binding, row: &CookerDeviceRow) -> bool {
    match (&row.usb_port, binding.device.usb_port.as_ref()) {
        (Some(mine), Some(theirs)) => mine == theirs,
        _ => {
            (binding.device.kind == row.kind && binding.device.serial == row.serial)
                || match (
                    serial_chipid(&row.kind, &row.serial),
                    serial_chipid(&binding.device.kind, &binding.device.serial),
                ) {
                    (Some(mine), Some(theirs)) => mine == theirs,
                    _ => false,
                }
        }
    }
}

/// serial 里的 chipid：adb 形如 `<板级名>-<8位hex>`；fastboot 是 24 位 hex，取前 8 位。
fn serial_chipid(kind: &str, serial: &str) -> Option<String> {
    fn hex8(value: &str) -> Option<String> {
        (value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| value.to_ascii_lowercase())
    }
    if kind == "fastboot" {
        return (serial.len() == 24 && serial.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| serial[..8].to_ascii_lowercase());
    }
    let (prefix, last) = serial.rsplit_once('-')?;
    if prefix.is_empty() {
        return None;
    }
    hex8(last)
}
