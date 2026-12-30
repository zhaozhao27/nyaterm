//! 固件选择与变化确认：可见列表、选中项、勾选集合与作业后的高亮清除。
//!
//! 只处理「看到什么、选中什么、哪些变化已处理」；提交与协议留在 mod.rs。

use gpui::Context;
use nyaterm_cooker::client::JobStatus;
use nyaterm_cooker::model::Catalog;

use crate::features::NyaTermApp;

impl NyaTermApp {
    /// 当前窗口选中的固件；选择按串口会话各记一份。
    pub(in crate::features) fn cooker_selected_catalog(&self) -> Option<&Catalog> {
        let (workspace, board) = self.cooker_ui().selected_catalog?;
        self.cooker
            .catalogs
            .iter()
            .find(|catalog| catalog.workspace == workspace && catalog.board == board)
    }

    /// 已注册的固件，最新在前。绑定设备不隐藏列表，只标记是否匹配。
    pub(in crate::features) fn cooker_visible_catalogs(&self) -> Vec<Catalog> {
        let mut list = self.cooker.catalogs.clone();
        list.sort_by(|a, b| b.seq.cmp(&a.seq));
        list
    }

    /// 目录与当前设备是否匹配：未绑定、fastboot 或目录无目标时按匹配处理；
    /// adb 绑定要求板级前缀一致。烧录前用同一判据拦一次。
    pub(in crate::features) fn cooker_catalog_compatible(&self, catalog: &Catalog) -> bool {
        let Some(binding) = self.cooker_current_binding() else {
            return true;
        };
        let mode = if binding.mode.is_empty() {
            binding.device.kind.as_str()
        } else {
            binding.mode.as_str()
        };
        if mode != "adb" {
            return true;
        }
        let serial = binding
            .resolved_serial
            .clone()
            .unwrap_or_else(|| binding.device.serial.clone());
        nyaterm_cooker::model::target_matches(&catalog.target, &serial)
    }

    pub(in crate::features) fn cooker_select_catalog(&mut self, catalog: Catalog, cx: &mut Context<Self>) {
        if let Some(ui) = self.cooker_ui_mut() {
            ui.selected_catalog = Some((catalog.workspace, catalog.board));
            ui.catalog_menu_open = false;
            ui.selected_entries.clear();
            // 选服务端固件就退出本地文件模式。
            ui.local_image = None;
            ui.confirm_local_image = None;
        }
        cx.notify();
    }

    pub(in crate::features) fn cooker_toggle_entry(&mut self, key: String, cx: &mut Context<Self>) {
        if let Some(ui) = self.cooker_ui_mut() {
            if !ui.selected_entries.remove(&key) {
                ui.selected_entries.insert(key);
            }
        }
        cx.notify();
    }

    /// 分区是否还有未处理的新变化。
    pub(in crate::features) fn cooker_entry_changed(&self, key: &str, changed_seq: u64) -> bool {
        let Some((workspace, board)) = self.cooker_ui().selected_catalog else {
            return false;
        };
        let firmware = format!("{workspace}/{board}");
        changed_seq
            > *self
                .cooker
                .acked_changes
                .get(&(firmware, key.to_string()))
                .unwrap_or(&0)
    }

    /// 固件布局是否有未处理的版本。
    pub(in crate::features) fn cooker_layout_changed(&self) -> bool {
        let Some(catalog) = self.cooker_selected_catalog() else {
            return false;
        };
        let firmware = format!("{}/{}", catalog.workspace, catalog.board);
        catalog.layout_seq
            > *self.cooker.acked_layout.get(&firmware).unwrap_or(&0)
    }

    /// 作业结束后按实际写成功的分区版本清高亮：只清这份作业烧过的那一版，
    /// 期间又发布的新版本仍然亮着。
    pub(super) fn acknowledge_flash(&mut self, job: &JobStatus) {
        // 只在作业属于这次提交时才动追踪：旧作业的迟到事件不能把新提交的目标清掉。
        let Some((session, firmware, catalog, all, layout_seq)) =
            self.cooker.flash_catalog.clone()
        else {
            return;
        };
        if job.catalog != catalog {
            return;
        }
        self.cooker.flash_catalog = None;
        if job.state != "done" {
            return;
        }
        for entry in &job.entries {
            if entry.state != "done" {
                continue;
            }
            let slot = self
                .cooker
                .acked_changes
                .entry((firmware.clone(), entry.key.clone()))
                .or_insert(0);
            *slot = (*slot).max(entry.changed_seq);
            // 只清发起这次烧录的窗口，别的窗口的勾选不动。
            if let Some(ui) = self.cooker.session_ui.get_mut(&session) {
                ui.selected_entries.remove(&entry.key);
            }
        }
        if all && job.entries.iter().all(|entry| entry.state == "done") {
            let slot = self.cooker.acked_layout.entry(firmware).or_insert(0);
            *slot = (*slot).max(layout_seq);
        }
    }

    /// 全选/清除当前固件的分区勾选。
    pub(in crate::features) fn cooker_toggle_all_entries(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<String> = match self.cooker_selected_catalog() {
            Some(catalog) => catalog
                .entries
                .iter()
                .map(|entry| entry.key.clone())
                .collect(),
            None => return,
        };
        let all_selected = !keys.is_empty()
            && keys
                .iter()
                .all(|key| self.cooker_ui().selected_entries.contains(key));
        if let Some(ui) = self.cooker_ui_mut() {
            if all_selected {
                ui.selected_entries.clear();
            } else {
                ui.selected_entries = keys.into_iter().collect();
            }
        }
        cx.notify();
    }
}
