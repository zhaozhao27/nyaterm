//! 「设置 → 烧录」：cookerd 服务器绑定与 agent 常驻。
//!
//! 服务器与凭据的权威在 sidecar 里，这里只读写它的状态；
//! 设备绑定与烧录只在侧边面板，不在这里重复。

use gpui::{AnyElement, Context, IntoElement, div, prelude::*, px, rgb};
use nyaterm_ui::{NyaButton, NyaButtonVariant};
use rust_i18n::t;

use crate::features::NyaTermApp;
use crate::features::cooker::CookerFeatureState;
use crate::features::pages::settings::panel::SettingsPanel;

impl NyaTermApp {
    /// 「设置 → 烧录」的输入在标签激活时创建一次。
    pub(in crate::features) fn ensure_cooker_settings_inputs(&mut self, cx: &mut Context<Self>) {
        // 打开「烧录」设置页就把 sidecar 运行时和状态泵拉起来。
        self.ensure_cooker_pump(cx);
        let server = self
            .cooker
            .status
            .as_ref()
            .map(|status| status.server.clone())
            .unwrap_or_default();
        self.text_input(
            "settings.cooker.server",
            &server,
            Default::default(),
            cx,
        );
        self.text_input(
            "settings.cooker.token",
            "",
            crate::features::text_inputs::TextInputSetup::masked(),
            cx,
        );
    }
}

impl SettingsPanel {
    pub(in crate::features) fn cooker_settings_section(
        &mut self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.theme_palette();
        let Some(app) = self.app_entity() else {
            return div().into_any_element();
        };
        let (connected, server, installed, enabled, busy) = {
            let app = app.read(cx);
            let state: &CookerFeatureState = &app.cooker;
            let status = state.status.as_ref();
            (
                status.map(|status| status.connected).unwrap_or(false),
                status.map(|status| status.server.clone()).unwrap_or_default(),
                state
                    .service
                    .as_ref()
                    .map(|service| service["installed"].as_bool().unwrap_or(false))
                    .unwrap_or(false),
                state
                    .service
                    .as_ref()
                    .map(|service| service["enabled"].as_bool().unwrap_or(false))
                    .unwrap_or(false),
                state.busy,
            )
        };

        let status_text = if connected {
            format!(
                "cooker-agent · {} · cookerd · {server}",
                t!("cooker.connected")
            )
        } else {
            t!("cooker.disconnected").to_string()
        };
        let autostart_state = if enabled {
            t!("cooker.installed")
        } else if installed {
            t!("cooker.disabled")
        } else {
            t!("cooker.notInstalled")
        };
        let server_field = self.existing_text_input_field(
            "settings.cooker.server",
            t!("cooker.server").to_string(),
            false,
        );
        let token_field = self.existing_text_input_field(
            "settings.cooker.token",
            t!("cooker.token").to_string(),
            false,
        );
        let service_button = if installed {
            NyaButton::new(
                "settings-cooker-uninstall",
                t!("cooker.uninstall").to_string(),
            )
            .variant(NyaButtonVariant::Secondary)
            .form_control()
            .disabled(busy)
            .on_click(cx.listener(|panel, _, _, cx| {
                panel.with_app(cx, |app, _| app.cooker_service("uninstall"))
            }))
        } else {
            NyaButton::new("settings-cooker-install", t!("cooker.install").to_string())
                .variant(NyaButtonVariant::Primary)
                .form_control()
                .disabled(busy)
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.with_app(cx, |app, _| app.cooker_service("install"))
                }))
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .max_w(px(560.))
            .child(
                div()
                    .text_size(px(15.))
                    .text_color(rgb(palette.text))
                    .child(t!("settings.cooker").to_string()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(if connected {
                        palette.success
                    } else {
                        palette.warning
                    }))
                    .child(status_text),
            )
            .child(server_field)
            .child(token_field)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.text_dimmed))
                    .child(t!("cooker.tokenHint").to_string()),
            )
            .child(
                NyaButton::new("settings-cooker-save", t!("cooker.save").to_string())
                    .form_control()
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.with_app(cx, |app, cx| {
                            app.cooker_configure_from(
                                cx,
                                "settings.cooker.server",
                                "settings.cooker.token",
                            )
                        })
                    })),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(rgb(palette.text_muted))
                            .child(format!("{} · {}", t!("cooker.autostart"), autostart_state)),
                    )
                    .child(service_button),
            )
            .into_any_element()
    }
}
