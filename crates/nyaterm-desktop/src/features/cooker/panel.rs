//! Cooker 侧边栏布局：状态、配置、会话/设备绑定、目录与作业。
//!
//! 只读状态并转发命令；不在这里做任何阻塞 IO。

use gpui::{AnyElement, Context, IntoElement, div, prelude::*, px, rgb};
use nyaterm_cooker::model::{Binding, CatalogEntry, DeviceRef};
use nyaterm_ui::{NyaButton, NyaButtonVariant, NyaScrollable as _, NyaSwitch};
use rust_i18n::t;

use crate::features::NyaTermApp;
use crate::theme::ThemePalette;

const LOG_LINES: usize = 12;

impl NyaTermApp {
    pub(in crate::features) fn cooker_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_cooker_pump(cx);
        // 渲染过就认为面板可见：设备列表按 1s 节拍刷新，插拔实时可见。
        self.cooker.panel_seen = true;
        let palette = self.theme_palette();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("cooker-scroll")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .child(self.cooker_status_view(cx, palette))
                    .child(div().w_full().h(px(1.)).bg(rgb(palette.border)))
                    .child(self.cooker_session_view(cx, palette))
                    .child(div().w_full().h(px(1.)).bg(rgb(palette.border)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(self.cooker_catalog_view(cx, palette))
                            .child(self.cooker_job_view(cx, palette)),
                    ),
            )
            .into_any_element()
    }

    fn cooker_status_view(&mut self, cx: &mut Context<Self>, palette: ThemePalette) -> AnyElement {
        // agent 与 cookerd 分开显示：agent 通但 cookerd 断了，是两种不同的故障。
        let fresh = self
            .cooker
            .status_seen
            .map(|seen| seen.elapsed() < std::time::Duration::from_secs(15))
            .unwrap_or(false);
        let (agent_text, agent_color) = match self.cooker.status.as_ref() {
            Some(_) if fresh => (
                format!("cooker-agent · {}", t!("cooker.connected")),
                palette.success,
            ),
            Some(_) => (
                t!("cooker.agentStale").to_string(),
                palette.warning,
            ),
            None => (t!("cooker.connecting").to_string(), palette.text_muted),
        };
        let (server_text, server_color) = match self.cooker.status.as_ref() {
            Some(status) if status.connected && fresh => (
                format!(
                    "cookerd · {} · {}",
                    status.server,
                    t!("cooker.connected")
                ),
                palette.primary,
            ),
            Some(status) => (
                format!(
                    "cookerd · {} · {}",
                    status.server,
                    t!("cooker.serverDown")
                ),
                palette.warning,
            ),
            None => ("cookerd · —".to_string(), palette.text_muted),
        };
        let busy = self.cooker.busy;
        let running = self.cooker.status.as_ref().map(|s| s.busy).unwrap_or(false);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(section(t!("cooker.status").to_string(), palette))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(agent_color))
                                    .child(agent_text),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(server_color))
                                    .child(server_text),
                            ),
                    )
                    .child(
                        NyaButton::new("cooker.refresh", t!("cooker.refresh").to_string())
                            .small()
                            .compact()
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, _| this.cooker_refresh())),
                    ),
            )
            .when(busy || running, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.warning))
                        .child(t!("cooker.agentBusy").to_string()),
                )
            })
            .when_some(self.cooker.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(rgb(palette.danger)).child(error))
            })
            .into_any_element()
    }

    /// 当前标签页的串口会话：只给这个 tty 挑一个设备，烧录也用它。
    /// 别的会话的绑定不在这里显示。
    fn cooker_session_view(&mut self, cx: &mut Context<Self>, palette: ThemePalette) -> AnyElement {
        let Some((session_id, name, tty)) = self.cooker_current_tty() else {
            return div()
                .flex()
                .flex_col()
                .gap_1()
                .child(section(t!("cooker.currentSession").to_string(), palette))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.text_muted))
                        .child(t!("cooker.error.needSession").to_string()),
                )
                .into_any_element();
        };
        let key = tty.key();
        let binding = self
            .cooker
            .bindings
            .iter()
            .find(|binding| binding.tty.key() == key)
            .cloned();
        let ui = self.cooker_ui();
        let rows = self.cooker_device_rows(&key);
        // 候选只在设备还挂着时有效；被别的窗口占用仍然列出，提交时抢占。
        let picked = self
            .cooker
            .pending_device
            .as_ref()
            .filter(|(pending_tty, _)| pending_tty == &key)
            .map(|(_, device)| device.clone())
            .filter(|device| {
                rows.iter().any(|row| {
                    row.kind == device.kind
                        && row.serial == device.serial
                        && row.usb_port == device.usb_port
                })
            });
        let menu_open = ui.device_menu_open;

        let (device_text, device_color) = match (&binding, &picked) {
            (Some(binding), _) => {
                let mode = if binding.mode.is_empty() {
                    binding.device.kind.clone()
                } else {
                    binding.mode.clone()
                };
                let serial = binding
                    .resolved_serial
                    .clone()
                    .unwrap_or_else(|| binding.device.serial.clone());
                // 离线、换模式都在这里变红，名字照常显示。
                let color = if binding.device_state == "online" {
                    palette.text
                } else {
                    palette.danger
                };
                let text = if binding.device_state == "online" {
                    format!("{mode} · {serial}")
                } else {
                    format!("{mode} · {serial} · {}", binding.device_state)
                };
                (text, color)
            }
            (None, Some(device)) => (format!("{} · {}", device.kind, device.serial), palette.text),
            (None, None) => (
                t!("cooker.chooseDevice").to_string(),
                palette.text_muted,
            ),
        };
        // 已绑定时下拉不再展开：换设备先解绑。
        let can_pick = binding.is_none();
        let dropdown = div()
            .id("cooker-device-menu")
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .py(px(2.))
            .rounded_sm()
            .bg(rgb(palette.terminal_bg))
            .when(can_pick, |this| {
                this.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                    let open = !this.cooker_ui().device_menu_open;
                    if let Some(ui) = this.cooker_ui_mut() {
                        ui.device_menu_open = open;
                    }
                    cx.notify();
                }))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(rgb(device_color))
                    .child(device_text),
            )
            .when(can_pick, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.text_muted))
                        .child(if menu_open { "▴" } else { "▾" }),
                )
            });
        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.text))
                    .child(name),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(dropdown)
                    .child(self.cooker_bind_action(
                        cx,
                        "session",
                        &session_id,
                        binding.as_ref(),
                        picked.as_ref(),
                    )),
            );

        if can_pick && menu_open {
            if rows.is_empty() {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.text_muted))
                        .child(t!("cooker.noDevice").to_string()),
                );
            }
            let mut menu = div()
                .flex()
                .flex_col()
                .max_h(px(220.))
                .overflow_y_scrollbar();
            for row in &rows {
                let is_picked = picked
                    .as_ref()
                    .map(|device| {
                        device.kind == row.kind
                            && device.serial == row.serial
                            && device.usb_port == row.usb_port
                    })
                    .unwrap_or(false);
                let extra = row
                    .usb_port
                    .as_ref()
                    .map(|port| format!(" · {port}"))
                    .unwrap_or_default();
                let label = match &row.owner {
                    Some((owner, _)) => format!(
                        "{} · {} · {} · {} {owner}",
                        row.label_kind,
                        row.serial,
                        row.state,
                        t!("cooker.deviceTaken")
                    ),
                    None => format!(
                        "{} · {} · {}{extra}",
                        row.label_kind, row.serial, row.state
                    ),
                };
                let session = session_id.clone();
                let kind = row.kind.clone();
                let serial = row.serial.clone();
                let port = row.usb_port.clone();
                menu = menu.child(
                    div()
                        .id(format!("cooker-pick:{session_id}:{}:{}", row.kind, row.serial))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .py(px(2.))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(if row.owner.is_some() {
                            palette.danger
                        } else if is_picked {
                            palette.primary
                        } else {
                            palette.text
                        }))
                        .child(if is_picked { "●" } else { "○" })
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.cooker_pick_device(
                                session.clone(),
                                kind.clone(),
                                serial.clone(),
                                port.clone(),
                                cx,
                            )
                        })),
                );
            }
            body = body.child(menu);
        }

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(section(t!("cooker.currentSession").to_string(), palette))
            .child(body)
            .into_any_element()
    }

    /// 绑定 / 解绑按钮：绑定区与固件行右侧共用，语义一致。
    fn cooker_bind_action(
        &self,
        cx: &mut Context<Self>,
        slot: &'static str,
        session_id: &str,
        binding: Option<&Binding>,
        picked: Option<&DeviceRef>,
    ) -> AnyElement {
        match binding {
            Some(binding) => {
                let unbind_id = binding.id.clone();
                NyaButton::new(
                    format!("cooker-unbind:{slot}:{}", binding.id),
                    t!("cooker.unbind").to_string(),
                )
                .variant(NyaButtonVariant::Secondary)
                .small()
                .compact()
                .on_click(cx.listener(move |this, _, _, _| {
                    this.cooker_unbind_id(unbind_id.clone())
                }))
                .into_any_element()
            }
            None => {
                let session = session_id.to_string();
                NyaButton::new(format!("cooker-bind:{slot}"), t!("cooker.bind").to_string())
                    .variant(NyaButtonVariant::Primary)
                    .small()
                    .compact()
                    .disabled(picked.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cooker_bind_pending(session.clone(), cx)
                    }))
                    .into_any_element()
            }
        }
    }

    fn cooker_catalog_view(&mut self, cx: &mut Context<Self>, palette: ThemePalette) -> AnyElement {
        let visible = self.cooker_visible_catalogs();
        let selected = self.cooker_selected_catalog().cloned();
        let ui = self.cooker_ui();
        let menu_open = ui.catalog_menu_open;
        let binding = self.cooker_current_binding();
        let session = self.cooker_current_tty();
        let session_id = session.as_ref().map(|(id, _, _)| id.clone());
        let picked = session.as_ref().and_then(|(_, _, tty)| {
            let key = tty.key();
            self.cooker
                .pending_device
                .as_ref()
                .filter(|(pending_tty, _)| pending_tty == &key)
                .map(|(_, device)| device.clone())
                .filter(|device| self.cooker_device_present(device))
        });
        let online = binding
            .as_ref()
            .map(|binding| binding.device_state == "online")
            .unwrap_or(false);
        let compatible = selected
            .as_ref()
            .map(|catalog| self.cooker_catalog_compatible(catalog))
            .unwrap_or(true);
        let busy = self.cooker.busy;

        let mut body = div().flex().flex_col().gap_1().child(section(
            t!("cooker.firmware").to_string(),
            palette,
        ));
        let layout_changed = self.cooker_layout_changed();
        let header = if let Some(image) = ui.local_image.as_ref() {
            image
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| image.display().to_string())
        } else {
            match &selected {
                Some(catalog) => firmware_label(catalog),
                None if visible.is_empty() => t!("cooker.noFirmware").to_string(),
                None => t!("cooker.selectFirmware").to_string(),
            }
        };
        // 左边显示当前固件；右边是绑定/解绑，整份与所选烧录都在分区表下面。
        let bind_action = match &session_id {
            Some(session_id) => {
                self.cooker_bind_action(cx, "firmware", session_id, binding.as_ref(), picked.as_ref())
            }
            None => div().into_any_element(),
        };
        let catalog_id = selected.as_ref().map(|catalog| catalog.id.clone());
        let flash_all_pair = binding
            .as_ref()
            .map(|binding| binding.id.clone())
            .zip(catalog_id.clone());
        let flash_all_armed = flash_all_pair.is_some() && ui.confirm_flash_all == flash_all_pair;
        let flash_all = match flash_all_pair.clone() {
            Some((binding_id, catalog_id)) => NyaButton::new(
                "cooker.flash-all",
                if flash_all_armed {
                    t!("cooker.flashAllConfirmAction").to_string()
                } else {
                    t!("cooker.flashAll").to_string()
                },
            )
            .variant(NyaButtonVariant::Secondary)
            .small()
            .compact()
            .disabled(busy || !online)
            .on_click(cx.listener(move |this, _, _, cx| {
                let pair = (binding_id.clone(), catalog_id.clone());
                if this.cooker_ui().confirm_flash_all.as_ref() == Some(&pair) {
                    if let Some(ui) = this.cooker_ui_mut() {
                        ui.confirm_flash_all = None;
                    }
                    this.cooker_flash(pair.0, pair.1, true, cx);
                } else if let Some(ui) = this.cooker_ui_mut() {
                    ui.confirm_flash_all = Some(pair);
                    cx.notify();
                }
            })),
            None => NyaButton::new("cooker.flash-all", t!("cooker.flashAll").to_string())
                .variant(NyaButtonVariant::Secondary)
                .small()
                .compact()
                .disabled(true),
        };
        body = body.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id("cooker-firmware")
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .py(px(2.))
                        .rounded_sm()
                        .bg(rgb(palette.terminal_bg))
                        .cursor_pointer()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(if compatible {
                                    palette.text
                                } else {
                                    palette.danger
                                }))
                                .child(header),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.text_muted))
                                .child(if menu_open { "▴" } else { "▾" }),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let open = !this.cooker_ui().catalog_menu_open;
                            if let Some(ui) = this.cooker_ui_mut() {
                                ui.catalog_menu_open = open;
                            }
                            // 展开下拉时补一次目录，别等 10s 轮询。
                            if open {
                                this.cooker_refresh();
                            }
                            cx.notify();
                        })),
                )
                .child(bind_action),
        );
        if menu_open {
            let pick_id = selected.as_ref().map(|catalog| catalog.id.clone());
            let mut menu = div()
                .flex()
                .flex_col()
                .max_h(px(220.))
                .overflow_y_scrollbar();
            for catalog in visible {
                let is_selected = pick_id.as_deref() == Some(catalog.id.as_str());
                let matches = self.cooker_catalog_compatible(&catalog);
                let label = if matches {
                    firmware_label(&catalog)
                } else {
                    format!(
                        "{} · {}",
                        firmware_label(&catalog),
                        t!("cooker.incompatible")
                    )
                };
                let pick = catalog.clone();
                menu = menu.child(
                    div()
                        .id(format!("cooker-fw:{}", catalog.id))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .py(px(2.))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(if !matches {
                            palette.danger
                        } else if is_selected {
                            palette.text
                        } else {
                            palette.text_muted
                        }))
                        .child(if is_selected { "●" } else { "○" })
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.cooker_select_catalog(pick.clone(), cx)
                        })),
                );
            }
            menu = menu.child(
                div()
                    .id("cooker-fw-local")
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .py(px(2.))
                    .border_t_1()
                    .border_color(rgb(palette.border))
                    .cursor_pointer()
                    .hover(move |this| this.bg(rgb(palette.hover)))
                    .text_xs()
                    .text_color(rgb(palette.text_muted))
                    .child(t!("cooker.selectLocalFile").to_string())
                    .on_click(cx.listener(|this, _, _, cx| this.cooker_pick_local_image(cx))),
            );
            body = body.child(menu);
        }
        if let Some(image) = ui.local_image.clone() {
            let name = image
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| image.display().to_string());
            let size = std::fs::metadata(&image)
                .map(|meta| meta.len())
                .unwrap_or(0);
            let armed = ui.confirm_local_image.as_ref() == Some(&image);
            let binding_id = binding.as_ref().map(|binding| binding.id.clone());
            let flash = match binding_id.clone() {
                Some(binding_id) => {
                    let picked = image.clone();
                    NyaButton::new(
                        "cooker-flash-local",
                        if armed {
                            t!("cooker.flashAllConfirmAction").to_string()
                        } else {
                            t!("cooker.flashWholeImage").to_string()
                        },
                    )
                    .variant(NyaButtonVariant::Primary)
                    .small()
                    .compact()
                    .disabled(busy || !online)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.cooker_ui().confirm_local_image.as_ref() == Some(&picked) {
                            this.cooker_flash_local(binding_id.clone(), picked.clone(), cx);
                        } else if let Some(ui) = this.cooker_ui_mut() {
                            ui.confirm_local_image = Some(picked.clone());
                            cx.notify();
                        }
                    }))
                }
                None => NyaButton::new(
                    "cooker-flash-local",
                    t!("cooker.flashWholeImage").to_string(),
                )
                .variant(NyaButtonVariant::Primary)
                .small()
                .compact()
                .disabled(true),
            };
            let mut block = div()
                .flex()
                .flex_col()
                .gap_1()
                .px_1()
                .py(px(2.))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.text))
                        .child(format!("{name} · {:.1}MB", size as f64 / 1048576.0)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.text_dimmed))
                        .child(image.display().to_string()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            NyaButton::new("cooker-local-clear", t!("cooker.cancel").to_string())
                                .variant(NyaButtonVariant::Ghost)
                                .small()
                                .compact()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cooker_clear_local_image(cx)
                                })),
                        )
                        .child(div().flex_1())
                        .child(flash),
                );
            if armed {
                block = block.child(
                    div()
                        .w_full()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(palette.warning))
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgb(palette.warning))
                        .child(t!("cooker.localImageConfirm").to_string()),
                );
            }
            body = body.child(block);
            return body.into_any_element();
        }
        if binding.is_none() {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.text_muted))
                    .child(t!("cooker.needBindingHint").to_string()),
            );
        } else if !online {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.warning))
                    .child(t!("cooker.error.deviceOffline").to_string()),
            );
        }
        let Some(catalog) = selected else {
            return body.into_any_element();
        };
        // 分区按偏移排列；只借用条目，避免每帧克隆整张表。
        let mut entries: Vec<&CatalogEntry> = catalog.entries.iter().collect();
        entries.sort_by_key(|entry| entry.offset_kb);
        if !compatible {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.danger))
                    .child(t!("cooker.incompatibleHint").to_string()),
            );
        }
        if layout_changed {
            let arm_binding = binding.as_ref().map(|binding| binding.id.clone());
            let arm_catalog = catalog.id.clone();
            body = body.child(
                div()
                    .id("cooker-layout-changed")
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .py(px(2.))
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(move |this| this.bg(rgb(palette.hover)))
                    .text_xs()
                    .text_color(rgb(palette.warning))
                    .child(format!("▲ {}", t!("cooker.layoutChanged")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(binding_id) = arm_binding.clone() {
                            if let Some(ui) = this.cooker_ui_mut() {
                                ui.confirm_flash_all = Some((binding_id, arm_catalog.clone()));
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        let total = entries.len();
        let mut table = div()
            .w_full()
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgb(palette.border))
            .rounded_sm()
            .overflow_hidden();
        table = table.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .py(px(2.))
                .border_b_1()
                .border_color(rgb(palette.border))
                .text_xs()
                .text_color(rgb(palette.text_dimmed))
                .child(div().w(px(16.)).flex_shrink_0())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(t!("cooker.table.partition").to_string()),
                )
                .child(
                    div()
                        .w(px(40.))
                        .flex_shrink_0()
                        .text_right()
                        .child(t!("cooker.table.offset").to_string()),
                )
                .child(
                    div()
                        .w(px(56.))
                        .flex_shrink_0()
                        .text_right()
                        .child(t!("cooker.table.size").to_string()),
                ),
        );
        for (index, entry) in entries.into_iter().enumerate() {
            let key = entry.key.as_str();
            let checked = ui.selected_entries.contains(key);
            let changed = self.cooker_entry_changed(key, entry.changed_seq);
            let toggle = entry.key.clone();
            table = table.child(
                div()
                    .id(format!("cooker-entry:{key}"))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .py(px(3.))
                    .when(index + 1 < total, |this| {
                        this.border_b_1().border_color(rgb(palette.border))
                    })
                    .cursor_pointer()
                    .hover(move |this| this.bg(rgb(palette.hover)))
                    .text_xs()
                    .text_color(rgb(if changed {
                        palette.primary
                    } else if checked {
                        palette.text
                    } else {
                        palette.text_muted
                    }))
                    .child(div().w(px(16.)).flex_shrink_0().child(if checked { "☑" } else { "☐" }))
                    .child(div().flex_1().min_w_0().child(entry.partition.clone()))
                    .child(
                        div()
                            .w(px(40.))
                            .flex_shrink_0()
                            .text_right()
                            .child(format!("{}K", entry.offset_kb)),
                    )
                    .child(
                        div()
                            .w(px(56.))
                            .flex_shrink_0()
                            .text_right()
                            .child(format!("{}K", entry.capacity_kb)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cooker_toggle_entry(toggle.clone(), cx)
                    })),
            );
        }
        body = body.child(table);
        // 豁免只对当前这一对（绑定 + 目录）成立；换了设备或固件就回到关闭。
        let unverified_pair = binding
            .as_ref()
            .map(|binding| binding.id.clone())
            .zip(Some(catalog.id.clone()));
        let unverified_checked =
            unverified_pair.is_some() && ui.allow_unverified == unverified_pair;
        let unverified = NyaSwitch::new("cooker.allow-unverified")
            .checked(unverified_checked)
            .on_click(cx.listener(move |this, value: &bool, _, cx| {
                let next = if *value { unverified_pair.clone() } else { None };
                if let Some(ui) = this.cooker_ui_mut() {
                    ui.allow_unverified = next;
                }
                cx.notify();
            }));
        body = body.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(rgb(palette.text_dimmed))
                        .child(t!("cooker.allowUnverified").to_string()),
                )
                .child(unverified),
        );
        let selected_count = ui.selected_entries.len();
        let all_selected =
            selected_count > 0 && selected_count == catalog.entries.len();
        let selected_button = match (binding.as_ref().map(|binding| binding.id.clone()), catalog_id) {
            (Some(binding_id), Some(catalog_id)) => NyaButton::new(
                "cooker.flash-selected",
                t!("cooker.flashSelected").to_string(),
            )
            .variant(NyaButtonVariant::Primary)
            .small()
            .compact()
            .disabled(busy || !online || selected_count == 0)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.cooker_flash(binding_id.clone(), catalog_id.clone(), false, cx)
            })),
            _ => NyaButton::new(
                "cooker.flash-selected",
                t!("cooker.flashSelected").to_string(),
            )
            .small()
            .compact()
            .disabled(true),
        };
        // 已选数量与全选单独一行；下面一排：左侧烧录所选（与勾选框左对齐），右侧全量。
        body = body.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .px_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.text_dimmed))
                        .child(format!(
                            "{} / {}",
                            selected_count,
                            catalog.entries.len()
                        )),
                )
                .child(
                    div()
                        .id("cooker-select-all")
                        .text_xs()
                        .text_color(rgb(palette.text_muted))
                        .cursor_pointer()
                        .child(if all_selected {
                            t!("cooker.clearAll").to_string()
                        } else {
                            t!("cooker.selectAll").to_string()
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cooker_toggle_all_entries(cx)
                        })),
                ),
        );
        if flash_all_armed {
            let changed_names: Vec<String> = catalog
                .entries
                .iter()
                .filter(|entry| self.cooker_entry_changed(&entry.key, entry.changed_seq))
                .map(|entry| entry.partition.clone())
                .collect();
            let mut confirm = div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(rgb(palette.warning))
                .text_xs()
                .text_color(rgb(palette.warning))
                .child(t!("cooker.flashAllConfirm").to_string());
            if layout_changed {
                confirm = confirm.child(format!("▲ {}", t!("cooker.layoutChanged")));
            }
            if !changed_names.is_empty() {
                confirm = confirm.child(format!(
                    "{}: {}",
                    t!("cooker.changedEntries"),
                    changed_names.join("、")
                ));
            }
            confirm = confirm.child(
                NyaButton::new(
                    "cooker.flash-all-cancel",
                    t!("cooker.cancel").to_string(),
                )
                .variant(NyaButtonVariant::Ghost)
                .small()
                .compact()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(ui) = this.cooker_ui_mut() {
                        ui.confirm_flash_all = None;
                    }
                    cx.notify();
                })),
            );
            body = body.child(confirm);
        }
        body = body.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .px_1()
                .child(selected_button)
                .child(div().flex_1())
                .child(flash_all),
        );
        body.into_any_element()
    }

    fn cooker_job_view(&mut self, cx: &mut Context<Self>, palette: ThemePalette) -> AnyElement {
        if self.cooker.job.is_none() && self.cooker.logs.is_empty() {
            return div().into_any_element();
        }
        let job = self.cooker.job.as_ref();
        let state = job
            .map(|job| job_state_label(&job.state))
            .unwrap_or_else(|| "—".into());
        let total = job.map(|job| job.entries.len()).unwrap_or(0);
        let done = job
            .map(|job| {
                job.entries
                    .iter()
                    .filter(|entry| entry.state == "done")
                    .count()
            })
            .unwrap_or(0);
        let current = job
            .and_then(|job| job.current.clone())
            .map(|name| format!(" · {name}"))
            .unwrap_or_default();
        let entries: Vec<(String, String, String)> = job
            .map(|job| {
                job.entries
                    .iter()
                    .map(|entry| {
                        (
                            entry.partition.clone(),
                            entry.state.clone(),
                            entry_state_label(&entry.state),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let logs = self
            .cooker
            .logs
            .iter()
            .rev()
            .take(LOG_LINES)
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        let running = job.map(|job| !job.finished()).unwrap_or(false);
        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(section(t!("cooker.job").to_string(), palette))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(palette.text))
                            .child(format!(
                                "{state}{current}  {done}/{total}"
                            )),
                    )
                    .when(running, |this| {
                        this.child(
                            NyaButton::new("cooker.stop", t!("cooker.stop").to_string())
                                .small()
                                .compact()
                                .on_click(cx.listener(|this, _, _, _cx| this.cooker_stop())),
                        )
                    }),
            );
        let total = entries.len();
        let mut table = div()
            .w_full()
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgb(palette.border))
            .rounded_sm()
            .overflow_hidden();
        if total > 0 {
            table = table.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .py(px(2.))
                    .border_b_1()
                    .border_color(rgb(palette.border))
                    .text_xs()
                    .text_color(rgb(palette.text_dimmed))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(t!("cooker.table.partition").to_string()),
                    )
                    .child(
                        div()
                            .w(px(88.))
                            .flex_shrink_0()
                            .text_right()
                            .child(t!("cooker.table.state").to_string()),
                    ),
            );
        }
        for (index, (partition, state, label)) in entries.into_iter().enumerate() {
            table = table.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .py(px(2.))
                    .when(index + 1 < total, |this| {
                        this.border_b_1().border_color(rgb(palette.border))
                    })
                    .text_xs()
                    .text_color(rgb(entry_state_color(&state, palette)))
                    .child(div().flex_1().min_w_0().child(partition))
                    .child(
                        div()
                            .w(px(88.))
                            .flex_shrink_0()
                            .text_right()
                            .child(label),
                    ),
            );
        }
        // 全量烧录是一口气写完的：只留汇总与日志，不逐分区列行。
        let show_entries = total > 0 && !job.map(|job| job.all).unwrap_or(false);
        if show_entries {
            body = body.child(table);
        }
        body = body
            .when_some(job.and_then(|job| job.error.clone()), |this, error| {
                this.child(div().text_xs().text_color(rgb(palette.danger)).child(error))
            })
            .when(!logs.is_empty(), |this| {
                this.child(
                    div()
                        .p_1()
                        .rounded_sm()
                        .bg(rgb(palette.terminal_bg))
                        .text_xs()
                        .text_color(rgb(palette.terminal_fg))
                        .child(logs),
                )
            });
        body.into_any_element()
    }
}

fn job_state_label(state: &str) -> String {
    match state {
        "running" => t!("cooker.jobState.running").to_string(),
        "done" => t!("cooker.jobState.done").to_string(),
        "failed" => t!("cooker.jobState.failed").to_string(),
        "stopped" => t!("cooker.jobState.stopped").to_string(),
        "unknown" => t!("cooker.jobState.unknown").to_string(),
        other => other.to_string(),
    }
}

fn entry_state_label(state: &str) -> String {
    match state {
        "pending" => t!("cooker.entryState.pending").to_string(),
        "fetched" => t!("cooker.entryState.fetched").to_string(),
        "writing" => t!("cooker.entryState.writing").to_string(),
        "done" => t!("cooker.entryState.done").to_string(),
        "failed" => t!("cooker.entryState.failed").to_string(),
        "skipped" => t!("cooker.entryState.skipped").to_string(),
        "unknown" => t!("cooker.entryState.unknown").to_string(),
        other => other.to_string(),
    }
}

fn entry_state_color(state: &str, palette: ThemePalette) -> u32 {
    match state {
        "done" => palette.success,
        "failed" => palette.danger,
        "skipped" | "unknown" => palette.warning,
        "writing" | "fetched" => palette.text,
        _ => palette.text_muted,
    }
}

/// 固件下拉里的一行：板级目标（就是烧录时对齐设备的前缀）· 发布距今。
fn firmware_label(catalog: &nyaterm_cooker::model::Catalog) -> String {
    let name = if catalog.target.is_empty() {
        format!("{} / {}", catalog.workspace, catalog.board)
    } else {
        catalog.target.clone()
    };
    let age = human_age(catalog.published);
    if age.is_empty() {
        name
    } else {
        format!("{name} · {age}")
    }
}

fn human_age(unix: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    if unix == 0 || unix > now {
        return String::new();
    }
    let secs = now - unix;
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

fn section(label: String, palette: ThemePalette) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(rgb(palette.text_muted))
        .child(label)
}
