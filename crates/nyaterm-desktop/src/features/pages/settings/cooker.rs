//! 「设置 → 烧录」：cookerd 服务器绑定与 agent 常驻。
//!
//! 服务器与凭据的权威在 sidecar 里，这里只读写它的状态；
//! 设备绑定与烧录只在侧边面板，不在这里重复。

use gpui::{AnyElement, Context, IntoElement, div, prelude::*, px, rgb};
use nyaterm_ui::{NyaButton, NyaButtonVariant};
use rust_i18n::t;

use crate::features::NyaTermApp;
use crate::features::pages::settings::panel::SettingsPanel;

#[derive(Clone, PartialEq, Eq)]
pub(in crate::features) struct CookerSettingsView {
    connection: Option<bool>,
    catalog_access: Option<Result<(), String>>,
    server: String,
    autostart: Option<(bool, bool)>,
    busy: bool,
    configuring: bool,
    saved: bool,
    error: Option<String>,
}

impl NyaTermApp {
    pub(in crate::features) fn cooker_settings_view(&self) -> CookerSettingsView {
        CookerSettingsView {
            connection: self.cooker.status.as_ref().map(|status| status.connected),
            catalog_access: self.cooker.catalog_access.clone(),
            server: self
                .cooker
                .status
                .as_ref()
                .map(|status| status.server.clone())
                .unwrap_or_default(),
            autostart: self.cooker.service.as_ref().and_then(|service| {
                Some((
                    service["installed"].as_bool()?,
                    service["enabled"].as_bool()?,
                ))
            }),
            busy: self.cooker.busy,
            configuring: self.cooker.configuring,
            saved: self.cooker.configuration_saved,
            error: self.cooker.error.clone(),
        }
    }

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
        self.text_input("settings.cooker.server", &server, Default::default(), cx);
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
        view: CookerSettingsView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.theme_palette();
        let status_text = match view.connection {
            Some(true) => format!(
                "cooker-agent · {} · cookerd · {}",
                t!("cooker.connected"),
                view.server,
            ),
            Some(false) => t!("cooker.serverDown").to_string(),
            None if view.error.is_some() => t!("cooker.disconnected").to_string(),
            None => t!("cooker.connecting").to_string(),
        };
        let catalog_text = match &view.catalog_access {
            Some(Ok(())) => t!("cooker.catalogReady").to_string(),
            Some(Err(error)) => format!("{} · {error}", t!("cooker.catalogUnavailable")),
            None => t!("cooker.catalogUnchecked").to_string(),
        };
        let autostart_state = match view.autostart {
            Some((_, true)) => t!("cooker.installed"),
            Some((true, false)) => t!("cooker.disabled"),
            Some((false, false)) => t!("cooker.notInstalled"),
            None => "—".into(),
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
        let service_button = if view.autostart.is_some_and(|(installed, _)| installed) {
            NyaButton::new(
                "settings-cooker-uninstall",
                t!("cooker.uninstall").to_string(),
            )
            .variant(NyaButtonVariant::Secondary)
            .form_control()
            .disabled(view.busy || view.configuring || view.autostart.is_none())
            .on_click(cx.listener(|panel, _, _, cx| {
                panel.with_app(cx, |app, _| app.cooker_service("uninstall"))
            }))
        } else {
            NyaButton::new("settings-cooker-install", t!("cooker.install").to_string())
                .variant(NyaButtonVariant::Primary)
                .form_control()
                .disabled(view.busy || view.configuring || view.autostart.is_none())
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
                    .text_color(rgb(if view.connection == Some(true) {
                        palette.success
                    } else {
                        palette.warning
                    }))
                    .child(status_text),
            )
            .child(div().text_xs().text_color(rgb(palette.text_muted)).child(catalog_text))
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
                    .disabled(view.busy || view.configuring)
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
            .when_some(view.error, |form, error| {
                form.child(div().text_xs().text_color(rgb(palette.danger)).child(error))
            })
            .when(view.saved, |form| {
                form.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.success))
                        .child(t!("cooker.configurationSaved").to_string()),
                )
            })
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
