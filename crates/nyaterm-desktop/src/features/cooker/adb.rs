//! Cooker 绑定的 adb 设备作为串口会话的文件后端。
//!
//! 只为绑定设备建立 `AdbFileService`，不注册标签页；服务另由 cooker 状态持有一份
//! `Arc`，`collect_unused_devices` 才不会把它当作无消费者的租约回收。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::Context;
use nyaterm_android::devices::{DeviceTrackerLease, SharedDeviceService};
use nyaterm_android::error::AdbError;
use nyaterm_android::operation::AdbOperationControl;
use nyaterm_core::models::android::AdbDeviceSelector;
use nyaterm_core::plugins::native::{NativeComponentId, NativeLaunch};
use nyaterm_files::adb::AdbFileService;
use nyaterm_files::sftp::RemoteFilePath;
use nyaterm_transport::SessionKind;

use crate::features::android::labels::AndroidError;
use crate::features::android::{DeviceLease, bind_android_device, next_generation};
use crate::features::file_manager::PaneId;
use crate::features::{NyaTermApp, runtime_jobs::await_blocking_job};
use crate::models::session::AndroidSessionConfig;

const RETRY: std::time::Duration = std::time::Duration::from_secs(2);
const COMPONENT_RETRY: std::time::Duration = std::time::Duration::from_secs(10);

/// 与「打开文件」创建的连接 id 一致：标签页打开时直接复用这里建的服务。
pub(in crate::features) fn device_key(serial: &str) -> String {
    format!("cooker-adb-{serial}")
}

impl NyaTermApp {
    /// 按当前串口会话与 Cooker 绑定重算 adb 文件后端。
    pub(in crate::features) fn sync_cooker_adb(&mut self, cx: &mut Context<Self>) {
        let mut desired: HashMap<String, String> = HashMap::new();
        let mut wanted: HashSet<String> = HashSet::new();
        let mut serials: HashMap<String, String> = HashMap::new();
        for info in self.session.ordered_sessions() {
            if info.kind != SessionKind::Serial {
                continue;
            }
            let Some(tty) = self.cooker_tty(&info.id) else {
                continue;
            };
            let tty_key = tty.key();
            let Some(binding) = self
                .cooker
                .bindings
                .iter()
                .find(|binding| binding.tty.key() == tty_key)
            else {
                continue;
            };
            if binding.device_state != "online" || binding.mode != "adb" {
                continue;
            }
            let serial = binding
                .resolved_serial
                .clone()
                .unwrap_or_else(|| binding.device.serial.clone());
            if serial.is_empty() {
                continue;
            }
            let key = device_key(&serial);
            wanted.insert(key.clone());
            serials.entry(key.clone()).or_insert(serial);
            // 服务可用后才对外宣称可浏览，避免面板先翻成 Adb 再报离线。
            if self
                .android
                .devices
                .get(&key)
                .is_some_and(|lease| lease.files.runtime.is_valid())
            {
                desired.insert(info.id.clone(), key);
            }
        }
        self.cooker.adb_wanted = wanted.clone();
        // 让 Android 侧把「串口会话要用这块板子」当成真实消费者：回收、发现租约
        // 和跨窗摘除都以它为准，而不是靠额外持有的 Arc 计数。
        if self.android.headless != wanted {
            self.android.headless = wanted.clone();
        }
        let changed = self.session.set_adb_session_keys(desired);
        if !changed.is_empty() {
            // 后端换了设备或从无到有：旧目录、选择和在途结果都属于上一台板子。
            for session_id in &changed {
                self.transfer.remove_browser_session_cache(session_id);
                self.reset_cooker_file_manager_panes(session_id, cx);
            }
            // 只重载受影响的活动会话，别把正在看的 SSH/本地目录清掉。
            if self
                .session
                .active_id()
                .is_some_and(|active| changed.iter().any(|id| id == active))
            {
                self.reset_transfer_browser_for_active_session();
                self.load_transfer_browser_for_active_session_if_needed(cx);
            }
            self.flush_transfer_panel_snapshot(cx);
        }

        let stale: Vec<String> = self
            .cooker
            .adb_leases
            .keys()
            .filter(|key| !wanted.contains(*key))
            .cloned()
            .collect();
        for key in stale {
            self.release_cooker_adb(&key);
        }
        let cancelled: Vec<String> = self
            .cooker
            .adb_pending
            .keys()
            .filter(|key| !wanted.contains(*key))
            .cloned()
            .collect();
        for key in cancelled {
            if let Some(flag) = self.cooker.adb_pending.remove(&key) {
                flag.store(true, Ordering::Relaxed);
            }
            self.cooker.adb_attempt.remove(&key);
        }
        self.cooker.adb_retry_at.retain(|key, _| wanted.contains(key));

        // 掉线或换 transport 会让运行时永久失效；先释放再按新租约重绑。
        let dead: Vec<String> = self
            .cooker
            .adb_leases
            .iter()
            .filter(|(key, files)| wanted.contains(*key) && !files.runtime.is_valid())
            .map(|(key, _)| key.clone())
            .collect();
        for key in dead {
            self.release_cooker_adb(&key);
        }

        for (key, serial) in serials {
            if self.cooker.adb_leases.contains_key(&key)
                || self.cooker.adb_pending.contains_key(&key)
            {
                continue;
            }
            if let Some(lease) = self.android.devices.get(&key)
                && lease.files.runtime.is_valid()
            {
                self.cooker.adb_leases.insert(key, lease.files.clone());
                continue;
            }
            if self
                .cooker
                .adb_retry_at
                .get(&key)
                .is_some_and(|at| *at > std::time::Instant::now())
            {
                continue;
            }
            self.start_cooker_adb(key, serial, cx);
        }
    }

    fn release_cooker_adb(&mut self, key: &str) {
        let Some(files) = self.cooker.adb_leases.remove(key) else {
            return;
        };
        if self
            .android
            .views
            .values()
            .any(|view| view.device_key == key)
        {
            return;
        }
        if self
            .android
            .devices
            .get(key)
            .is_some_and(|lease| Arc::ptr_eq(&lease.files, &files))
        {
            self.android.devices.remove(key);
        }
        // 摘掉本窗口的两处持有后仍有人引用（另一个窗口、已提交的文件任务）就
        // 不能取消，否则会打断别人正在用的通道。
        if Arc::strong_count(&files) <= 1 {
            files.cancel();
        }
    }

    /// 改绑/解绑时清空指向该串口会话的文件管理器面板，并按其新租约重载。
    fn reset_cooker_file_manager_panes(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let directory = self
            .android_file_initial_directory(session_id)
            .unwrap_or_else(nyaterm_core::models::android::default_android_directory);
        let targets: Vec<(String, Vec<PaneId>)> = self
            .file_manager
            .all_workspaces()
            .map(|entity| {
                let workspace = entity.read(cx);
                (workspace.id.clone(), workspace.pane_ids_for_session(session_id))
            })
            .filter(|(_, panes)| !panes.is_empty())
            .collect();
        for (manager_id, panes) in targets {
            for pane in panes {
                self.navigate_file_manager_pane(
                    manager_id.clone(),
                    pane,
                    RemoteFilePath::new(&directory),
                    cx,
                );
            }
        }
    }

    fn start_cooker_adb(&mut self, key: String, serial: String, cx: &mut Context<Self>) {
        let installed = self.native_component_service(cx).is_some_and(|service| {
            service.snapshot().iter().any(|entry| {
                entry.id == NativeComponentId::Android && entry.installed_version.is_some()
            })
        });
        #[cfg(test)]
        let installed = installed || self.plugins.native_launch_fixture.is_some();
        if !installed {
            // 后台绑定不能弹组件安装确认；装好之前只记退避，等用户从连接页安装。
            self.cooker
                .adb_retry_at
                .insert(key, std::time::Instant::now() + COMPONENT_RETRY);
            return;
        }
        let attempt = {
            self.cooker.adb_attempt_seq = self.cooker.adb_attempt_seq.wrapping_add(1);
            self.cooker.adb_attempt_seq
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cooker.adb_pending.insert(key.clone(), cancel.clone());
        self.cooker.adb_attempt.insert(key.clone(), attempt);
        self.android.sync_discovery(true);
        self.ensure_android_clock(cx);
        self.android_ensure_tracker(cx);
        let tracker = self.android.tracker.clone();
        let binding_lease = tracker.lease();
        let ticket = {
            let cancel = cancel.clone();
            tracker.discovery_control().with_cancellation(move || cancel.load(Ordering::Relaxed))
        };
        let device = AdbDeviceSelector::Usb {
            serial: serial.clone(),
        };
        let generation = next_generation();
        let valid_key = key.clone();
        self.ensure_native_component(
            NativeComponentId::Android,
            move |app| app.cooker.adb_attempt.get(&valid_key) == Some(&attempt),
            move |app, result, cx| {
                let Ok(component) = result else {
                    app.finish_cooker_adb_bind(&key, attempt, Err(String::new()), cx);
                    return;
                };
                let task_key = key.clone();
                let task = app.blocking_jobs.submit_task("cooker-adb-bind", move |_| {
                    bind(component, &tracker, &ticket, binding_lease, &device, generation, &cancel, &task_key, serial)
                });
                cx.spawn(async move |this, cx| {
                    let result = await_blocking_job(task).await;
                    let _ = this.update(cx, |app, cx| {
                        app.finish_cooker_adb_bind(&key, attempt, result, cx)
                    });
                })
                .detach();
            },
            cx,
        );
    }

    fn finish_cooker_adb_bind(
        &mut self,
        key: &str,
        attempt: u64,
        result: Result<
            Result<(AndroidSessionConfig, Arc<AdbFileService>), nyaterm_android::error::AdbError>,
            String,
        >,
        cx: &mut Context<Self>,
    ) {
        if self.cooker.adb_attempt.get(key) != Some(&attempt) {
            // 过期尝试：同 key 已由新任务接管，结果既不能发布也不能动新任务。
            if let Ok(Ok((_, files))) = result {
                files.cancel();
            }
            return;
        }
        self.cooker.adb_pending.remove(key);
        self.cooker.adb_attempt.remove(key);
        let outcome = result
            .map_err(|error| {
                if error.is_empty() {
                    "adb 组件不可用".to_string()
                } else {
                    error
                }
            })
            .and_then(|result| {
                result.map_err(|error| AndroidError::Backend(error).message())
            });
        match outcome {
            Ok((config, files)) => {
                if !self.cooker.adb_wanted.contains(key) {
                    files.cancel();
                    return;
                }
                if !files.runtime.is_valid() {
                    self.cooker
                        .adb_retry_at
                        .insert(key.to_string(), std::time::Instant::now() + RETRY);
                    return;
                }
                if let Some(lease) = self.android.devices.get(key)
                    && lease.files.runtime.is_valid()
                {
                    // 标签页或另一个入口已建好同一设备：用现有实例，避免互相顶替。
                    files.cancel();
                    self.cooker.adb_leases.insert(key.to_string(), lease.files.clone());
                    self.cooker.adb_retry_at.remove(key);
                    self.sync_cooker_adb(cx);
                    return;
                }
                if let Some(old) = self.android.devices.insert(
                    key.to_string(),
                    DeviceLease {
                        config,
                        files: files.clone(),
                        observed: false,
                        owners: Arc::new(()),
                    },
                ) {
                    old.files.cancel();
                }
                self.cooker.adb_leases.insert(key.to_string(), files);
                self.cooker.adb_retry_at.remove(key);
                self.sync_cooker_adb(cx);
            }
            Err(_) => {
                self.cooker
                    .adb_retry_at
                    .insert(key.to_string(), std::time::Instant::now() + RETRY);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn bind(
    component: NativeLaunch,
    tracker: &SharedDeviceService,
    ticket: &AdbOperationControl,
    binding_lease: DeviceTrackerLease,
    device: &AdbDeviceSelector,
    generation: u64,
    cancel: &Arc<AtomicBool>,
    key: &str,
    serial: String,
) -> Result<(AndroidSessionConfig, Arc<AdbFileService>), AdbError> {
    let check_cancelled = || {
        if cancel.load(Ordering::Relaxed) {
            Err(AdbError::Cancelled)
        } else {
            Ok(())
        }
    };
    bind_android_device(
        component,
        tracker,
        ticket,
        binding_lease,
        device,
        generation,
        &check_cancelled,
        serial,
        key.to_string(),
        "/".into(),
        Default::default(),
    )
}
