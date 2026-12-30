//! One upload action. Try a service-only update first. Confirm only if the
//! fallback would interrupt live tasks on this specific Session Host.
use super::{DeckApp, SearchTrigger};
use crate::i18n::{tr, tr_args};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::*;
use crate::remote_server::{HardUpdate, UpdateResult};

impl DeckApp {
    pub(super) fn reinstall_server(
        &mut self,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_server_update(generation, None, window, cx);
    }

    fn run_server_update(
        &mut self,
        generation: u64,
        fallback: Option<HardUpdate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.reinstalling_server || self.host_generation != generation {
            return;
        }
        let Some(remote) = self.host.remote.clone().filter(|r| r.control.is_connected_now()) else {
            self.refresh_connection_status(cx);
            return;
        };
        if fallback.is_some()
            && self.host
                .spaces
                .values()
                .any(|s| s.panes.values().any(|p| p.is_dirty(cx)))
        {
            window.push_notification(
                Notification::warning(tr("软更新失败，请保存文件后重新上传 Server")),
                cx,
            );
            return;
        }
        let host = remote.label();
        self.settings.reinstalling_server = true;
        cx.notify();
        let repair = crate::runtime::runtime().spawn(async move {
            match fallback {
                None => crate::remote_server::repair_remote(&remote).await,
                Some(plan) => crate::remote_server::hard_update(&remote, plan).await,
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = repair.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, |this, window, cx| {
                this.settings.reinstalling_server = false;
                cx.notify();
                if this.host_generation != generation {
                    return;
                }
                this.service_changed(window, cx);
                if this.settings.open {
                    this.refresh_connection_status(cx);
                }
                let notification = match result {
                    Ok(UpdateResult::Uploaded) => {
                        if let Some(root) = this.current_space().and_then(|s| s.remote_root.clone())
                        {
                            this.connect_server_backend(this.host.active_ws.clone(), root, window, cx);
                        }
                        Notification::success(tr_args(
                            "已重新上传 Server 到 {host}",
                            &[("host", host)],
                        ))
                    }
                    Ok(UpdateResult::SoftUpdated) => {
                        Notification::success(tr("Server 已更新，现有会话已保留"))
                    }
                    Ok(UpdateResult::HardUpdated) => {
                        Notification::success(tr("Server 和 Session Host 已重启"))
                    }
                    Ok(UpdateResult::Fallback(plan)) => {
                        if plan.has_tasks() {
                            this.confirm_fallback(generation, plan, window, cx);
                        } else {
                            this.run_server_update(generation, Some(plan), window, cx);
                        }
                        return;
                    }
                    Err(error) => Notification::warning(tr_args(
                        "更新 {host} 上的 Server 失败：{error}",
                        &[("host", host), ("error", format!("{error:#}"))],
                    )),
                };
                window.push_notification(notification, cx);
            });
        })
        .detach();
    }

    fn confirm_fallback(
        &self,
        generation: u64,
        plan: HardUpdate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(remote) = &self.host.remote else {
            return;
        };
        let weak = cx.entity().downgrade();
        let message = tr_args(
            "硬更新将结束 {host} 上托管的 {terminals} 个终端和 {chats} 个 Chat，未保存的进度可能丢失。",
            &[
                ("host", remote.label()),
                ("terminals", plan.reviewed.terminals.len().to_string()),
                ("chats", plan.reviewed.chats.len().to_string()),
            ],
        );
        window.open_dialog(cx, move |dialog, _, _| {
            let weak = weak.clone();
            let plan = plan.clone();
            dialog
                .title(tr("软更新失败，是否继续硬更新？"))
                .w(px(480.))
                .child(Label::new(message.clone()).text_sm())
                .child(Label::new(plan.reason.chars().take(300).collect::<String>()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-hard-update")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-hard-update")
                                .danger()
                                .label(tr("结束会话并更新"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = weak.update(cx, |this, cx| {
                                        this.run_server_update(
                                            generation,
                                            Some(plan.clone()),
                                            window,
                                            cx,
                                        )
                                    });
                                }),
                        ),
                )
        });
    }

    fn service_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.host
            .remote
            .as_ref()
            .and_then(|r| r.client.clone())
            .filter(|c| c.is_session_host())
        else {
            return;
        };
        if client.is_closed() {
            self.stop_file_updates();
            if let Some(root) = self.current_space().and_then(|s| s.remote_root.clone()) {
                self.connect_server_backend(self.host.active_ws.clone(), root, window, cx);
            }
        } else if client.workspace_channel().is_some() {
            self.restart_file_updates(window, cx);
            if self.tool_visible {
                self.start_search(SearchTrigger::Immediate, cx);
            }
        } else {
            self.stop_file_updates();
        }
        self.refresh_tool_panels(cx);
        cx.notify();
    }
}
