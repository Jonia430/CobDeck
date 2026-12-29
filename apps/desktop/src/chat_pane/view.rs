use super::*;
use crate::{file_ops::FileDrag, pane_dock::attach_pane_drag, ui::agent_icon::agent_icon};
use gpui_kit::assets::IconName;
use gpui_kit::base::text::TextView;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _}, h_flex, input::Textarea, label::Label,
    scroll::ScrollableElement as _, v_flex,
};
use gpui_kit::{AnyElement, ClipboardItem, Render, div, px, relative};

impl ChatPane {
    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let topic: SharedString = self.topic().into();
        let heading = h_flex().min_w_0().max_w(relative(0.6)).gap_1()
            .child(agent_icon(&self.record.agent).small())
            .child(Label::new(topic.clone()).text_sm().min_w_0()
                .whitespace_nowrap().overflow_hidden().text_ellipsis());
        let grip=attach_pane_drag(div().id(("chat-drag",cx.entity().entity_id())).h_full().flex_1().min_w_0()
            .flex().items_center().overflow_hidden()
            .child(Icon::new(IconName::GripVertical).xsmall().text_color(muted)),self.drag.clone(),topic);
        h_flex().h(px(36.)).gap_1().px_2().items_center().flex_shrink_0().border_b_1()
            .border_color(cx.theme().border)
            .child(heading)
            .child(grip)
            .child(
                Button::new("chat-split")
                    .xsmall()
                    .ghost()
                    .icon(IconName::PanelRightOpen)
                    .tooltip(tr("在右侧新建对话"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatPaneEvent::Split))),
            )
            .child(
                Button::new("chat-new-terminal")
                    .xsmall()
                    .ghost()
                    .icon(IconName::SquareTerminal)
                    .tooltip(tr("在右侧新建终端"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatPaneEvent::NewTerminal))),
            )
            .children(
                self.zoom
                    .as_ref()
                    .map(|control| control.button("chat-zoom", self.zoomed, cx)),
            )
            .child(
                Button::new("chat-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .tooltip(tr("关闭窗格"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatPaneEvent::Close))),
            )
            .into_any_element()
    }

    fn model_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self
            .models
            .iter()
            .find(|m| Some(&m.id) == self.model.as_ref());
        let mut label = current
            .map(|m| m.name.clone())
            .or_else(|| self.model.clone())
            .unwrap_or_else(|| tr("默认模型"));
        if let Some(level) = &self.effort {
            label.push_str(&format!(" · {level}"));
        }
        Button::new("chat-model")
            .ghost()
            .small()
            .min_w_0()
            .disabled(self.scanning || self.running())
            .child(agent_icon(&self.record.agent).small())
            .child(
                Label::new(label)
                    .text_xs()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis(),
            )
            .child(Icon::new(IconName::ChevronDown).xsmall())
            .on_click(cx.listener(|this, _, window, cx| {
                if this.running() || this.scanning {
                    return;
                }
                this.completion.close();
                this.permissions.open=false;
                this.picker = true;
                if this.can_chat() {
                    this.ensure_connected(cx);
                }
                this.search.update(cx, |s, cx| s.set_value("", window, cx));
                this.search.read(cx).focus_handle(cx).focus(window, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    fn picker_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::{Selectable as _, input::Input};
        let query = self.search.read(cx).value().to_lowercase();
        let mut agents = v_flex()
            .id("chat-agents")
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .p_1()
            .gap_1()
            .border_r_1()
            .border_color(cx.theme().border);
        let mut rows = v_flex()
            .id("chat-models")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .min_w_0();
        for (ix, a) in self
            .catalog
            .iter()
            .enumerate()
            .filter(|(_, a)| a.enabled && self.installed.contains(&a.id))
        {
            let id = a.id.clone();
            let selected = self.record.agent == id;
            let hint = if !selected && (!self.turns.is_empty() || self.restored_session) {
                format!("{} · {}", a.name, tr("新建对话"))
            } else {
                a.name.clone()
            };
            let button = Button::new(("chat-agent", ix))
                .small()
                .ghost()
                .icon(agent_icon(&id))
                .selected(selected)
                .tooltip(hint)
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.search.update(cx, |s, cx| s.set_value("", w, cx));
                    this.choose_agent(id.clone(), cx)
                }));
            if !query.is_empty() && a.name.to_lowercase().contains(&query) {
                rows = rows.child(button.label(a.name.clone()));
            } else {
                agents = agents.child(button);
            }
        }
        let levels = self.effort_levels();
        for (ix, m) in self.models.iter().enumerate() {
            let checked = self.model.as_ref() == Some(&m.id);
            if !m.name.to_lowercase().contains(&query) && !m.id.to_lowercase().contains(&query) {
                continue;
            }
            let id = m.id.clone();
            rows = rows.child(
                h_flex()
                    .id(("chat-choice", ix))
                    .h(px(34.))
                    .flex_shrink_0()
                    .px_2()
                    .cursor_pointer()
                    .when(checked, |row| row.bg(cx.theme().muted))
                    .hover(|s| s.bg(cx.theme().muted))
                    .child(
                        Label::new(m.name.clone())
                            .text_sm()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .when(checked, |row| row.child(Icon::new(IconName::Check).small()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.ready && !this.running()
                            && this.model.as_ref() != Some(&id)
                            && this.command(ChatInput::Model { id: id.clone() }, cx)
                        {
                            this.effort = None;
                            this.model = Some(id.clone());
                            cx.notify();
                        }
                    })),
            );
        }
        if self.models.is_empty() && query.is_empty() {
            rows = rows.child(
                div()
                    .p_3()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.can_chat() && !self.ready && self.error.is_none(){tr("正在加载…")} else if self.can_chat() {
                        tr("默认模型")
                    } else {
                        tr("此 Agent 使用终端交互")
                    }),
            );
        }
        v_flex()
            .absolute()
            .bottom(px(42.))
            .right_0()
            .w(px(390.))
            .max_w(relative(1.))
            .occlude()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.picker = false;
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, e: &gpui_kit::KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    this.picker = false;
                    this.focus(w, cx);
                    cx.notify();
                }
            }))
            .child(
                h_flex()
                    .p_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(Input::new(&self.search).appearance(false).flex_1())
                    .child(
                        Button::new("refresh-chat")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip(tr("重新检测"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.discover(cx);
                                if this.can_chat() {
                                    this.ensure_connected(cx);
                                }
                            })),
                    ),
            )
            .child(h_flex().h(px(184.)).child(agents).child(rows))
            .when(!levels.is_empty(), |panel| {
                let label = self.preview_effort.as_ref().or(self.effort.as_ref())
                    .or_else(|| (levels.len() == 1).then(|| &levels[0]))
                    .cloned().unwrap_or_else(|| tr("默认"));
                panel.child(
                    h_flex().items_center().gap_3().px_3().py_2()
                        .border_t_1().border_color(cx.theme().border)
                        .child(Label::new(tr("思考强度")).text_xs())
                        .child(Label::new(label).text_xs().font_semibold())
                        .when(levels.len() > 1, |row| row.child(
                            v_flex().flex_1().min_w_0().mx_2().gap_1()
                                .child(gpui_kit::component::slider::Slider::new(&self.effort_slider)
                                    .horizontal().accessibility_label(tr("思考强度")))
                                .child(h_flex().w_full().justify_between().children(
                                    levels.iter().map(|_| div().size(px(3.)).rounded_full()
                                        .bg(cx.theme().muted_foreground))
                                ))
                        )),
                )
            })
            .into_any_element()
    }

    fn turn(&self,ix:usize,turn:&Turn,cx:&mut Context<Self>)->AnyElement {
        let muted=cx.theme().muted_foreground;
        let last=ix+1==self.turns.len();
        let pending=last && self.running();
        let mut row=v_flex().w_full().gap_2().py_2().flex_shrink_0()
            .child(h_flex().w_full().justify_end().items_end().gap_1()
                .child(Button::new(("chat-copy-prompt", ix)).xsmall().ghost().icon(IconName::Copy)
                    .tooltip(tr("复制消息")).disabled(turn.prompt.is_empty())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(turn) = this.turns.get(ix) {
                            cx.write_to_clipboard(ClipboardItem::new_string(turn.prompt.clone()));
                        }
                    })))
                .child(div().min_w_0().max_w(relative(0.88)).rounded_lg().px_3().py_2().bg(cx.theme().muted)
                .child(Label::new(turn.prompt.clone()).id(("chat-prompt",ix)).text_sm().whitespace_normal().selectable(true))));
        if let Some(activity)=turn.activities.last() {
            row=row.child(h_flex().gap_1().items_center()
                .child(Button::new(("chat-steps",ix)).ghost().xsmall()
                    .icon(if turn.expanded{IconName::ChevronDown}else{IconName::ChevronRight})
                    .label(format!("{}",turn.activities.len()))
                    .tooltip(tr("查看工具调用"))
                    .on_click(cx.listener(move |this,_,_,cx|{
                        if let Some(t) = this.turns.get_mut(ix) {
                            t.expanded = !t.expanded;
                        }
                        cx.notify();
                    })))
                .child(Label::new(activity.clone()).text_xs().text_color(muted).min_w_0()
                    .overflow_hidden().whitespace_nowrap().text_ellipsis()));
            if turn.expanded {
                row=row.child(v_flex().gap_1().pl_3().border_l_1().border_color(cx.theme().border)
                    .children(turn.activities.iter().enumerate().map(|(i,s)|Label::new(s.clone())
                        .id(("chat-step",ix*100+i)).text_xs().whitespace_normal().selectable(true).text_color(muted))));
            }
        }
        if !turn.reply.is_empty() {
            // Never request an image URL embedded in an agent response.
            row=row.child(TextView::markdown(("chat-answer",ix),turn.reply.clone()).selectable(true)
                .scrollable(false).image_source(crate::markdown::resolver(Default::default())).w_full().text_sm());
        }
        if !pending {
            row=row.child(h_flex().items_center().gap_1()
                .child(Button::new(("chat-copy",ix)).xsmall().ghost().icon(IconName::Copy)
                    .tooltip(tr("复制回复")).disabled(turn.reply.is_empty())
                    .on_click(cx.listener(move |this,_,_,cx|{
                        if let Some(turn)=this.turns.get(ix) { cx.write_to_clipboard(ClipboardItem::new_string(turn.reply.clone())); }
                    })))
                .child(Button::new(("chat-reuse",ix)).xsmall().ghost().icon(IconName::RotateCcw)
                    .tooltip(tr("将问题放回输入框"))
                    .on_click(cx.listener(move |this,_,window,cx|{
                        if let Some(turn)=this.turns.get(ix){this.append_draft(&turn.prompt,window,cx);}
                    })))
                .children(turn.interrupted.then(||Label::new(tr("已中断")).text_xs().text_color(muted))));
        }
        row.into_any_element()
    }

    fn approval(&self,request:&Approval,cx:&mut Context<Self>)->AnyElement {
        let ticket=request.ticket;
        v_flex().flex_shrink_0().mx_3().mb_2().gap_1().px_3().py_2().rounded_lg().border_1().border_color(cx.theme().warning)
            .child(Label::new(request.title.clone()).text_sm().font_semibold().whitespace_normal())
            .child(div().id("chat-approval-detail").max_h(px(130.)).overflow_y_scroll()
                .child(Label::new(request.detail.clone()).id("chat-approval-text").whitespace_normal().selectable(true).text_xs()))
            .when(!request.can_allow, |panel| {
                panel.child(Label::new(tr("请求内容不完整或不支持单次授权，请拒绝后让助手拆分请求。"))
                    .text_xs().whitespace_normal().text_color(cx.theme().warning))
            })
            .child(h_flex().gap_2().justify_end()
                .child(Button::new("chat-deny").xsmall().label(tr("拒绝"))
                    .on_click(cx.listener(move |this,_,_,cx|this.respond(ticket,false,cx))))
                .child(Button::new("chat-allow").xsmall().primary().label(tr("允许一次")).disabled(!request.can_allow)
                    .on_click(cx.listener(move |this,_,_,cx|this.respond(ticket,true,cx)))))
            .into_any_element()
    }

    fn notice_card(&self, text: String, cx: &mut Context<Self>) -> AnyElement {
        let summary = self.account_summary();
        let account = summary.as_ref().and(self.account.as_ref());
        let mut body = v_flex().id("chat-notice-body").flex_1().min_w_0()
            .max_h(px(174.)).overflow_y_scroll().gap_1()
            .child(Label::new(text).id("chat-notice-text").selectable(true)
                .text_sm().whitespace_normal().flex_shrink_0());
        if let Some(summary) = summary {
            body = body.child(Label::new(summary).text_sm().font_semibold()
                .whitespace_normal().flex_shrink_0());
        }
        if let Some(account) = account {
            for window in &account.windows {
                let fraction = f32::from(window.remaining_percent.min(100)) / 100.;
                body = body.child(v_flex().gap_1().flex_shrink_0().w_full()
                    .child(Label::new(usage::window_label(window)).text_xs().whitespace_normal())
                    .child(div().h(px(4.)).w_full().rounded_full().bg(cx.theme().border)
                        .child(div().h_full().w(relative(fraction)).rounded_full()
                            .bg(cx.theme().primary))));
            }
        }
        h_flex().debug_selector(|| "chat-notice".into())
            .items_start().gap_1().mx_3().mb_2().p_2().flex_shrink_0()
            .rounded_md().bg(cx.theme().muted)
            .child(body)
            .when(account.is_some(), |row| row.child(
                Button::new("chat-usage-refresh").ghost().xsmall()
                    .icon(IconName::RefreshCw).tooltip(tr("刷新"))
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_account(cx))),
            ))
            .child(Button::new("chat-notice-close").ghost().xsmall()
                .icon(IconName::X).tooltip(tr("关闭"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.notice = None;
                    this.account = None;
                    cx.notify();
                })))
            .into_any_element()
    }

    fn composer(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.running();
        let draft = self.input.read(cx).value().to_string();
        let active = self.can_chat() && !self.permissions.pending
            && self.processing == 0
            && (!draft.trim().is_empty() || !self.attachments.is_empty());
        let send = Button::new("chat-submit")
            .small()
            .primary()
            .rounded_full()
            .icon(if busy {
                IconName::Square
            } else {
                IconName::ArrowUp
            })
            .disabled(!active && !busy)
            .tooltip(if self.stopping {
                tr("断开此对话")
            } else if busy {
                tr("停止生成")
            } else {
                tr("发送（Enter），换行（Shift+Enter）")
            })
            .on_click(cx.listener(|this, _, window, cx| {
                if this.running() {
                    this.stop(cx);
                } else {
                    this.submit(window, cx);
                }
            }));
        v_flex()
            .flex_shrink_0()
            .mx_3()
            .mb_1()
            .px_2()
            .py_2()
            .gap_1()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_lg()
            .bg(cx.theme().muted.opacity(0.45))
            .relative()
            .capture_action(
                cx.listener(|this, _: &gpui_kit::base::input::Paste, _, cx| {
                    if !this.picker {
                        this.paste(cx)
                    }
                }),
            )
            .capture_action(cx.listener(|this,action:&gpui_kit::base::input::Enter,w,cx|{
                if !action.shift && !action.secondary && !this.input.read(cx).is_composing()
                    && this.input.read(cx).focus_handle(cx).is_focused(w) {
                    if !this.accept_selected(w,cx) { this.submit(w,cx); }
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this,_:&gpui_kit::base::input::MoveUp,_,cx|this.move_completion(true,cx)))
            .capture_action(cx.listener(|this,_:&gpui_kit::base::input::MoveDown,_,cx|this.move_completion(false,cx)))
            .capture_action(cx.listener(|this,_:&gpui_kit::base::input::IndentInline,w,cx|{
                if this.accept_selected(w,cx){cx.stop_propagation();}
            }))
            .capture_action(cx.listener(|this,_:&gpui_kit::base::input::Escape,_,cx|{
                if this.completion.open() || this.permissions.open || this.picker {
                    this.completion.close();
                    this.permissions.open=false;
                    this.picker=false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .when(self.processing > 0, |v| {
                v.child(Label::new(tr("正在处理图片…")).text_xs())
            })
            .when(!self.attachments.is_empty(), |v| {
                v.child(
                    h_flex()
                        .id("chat-attachments")
                        .flex_wrap()
                        .max_h(px(84.))
                        .overflow_y_scroll()
                        .gap_1()
                        .children(self.attachments.iter().enumerate().map(|(i, a)| {
                            let label = a
                                .name
                                .rsplit('/')
                                .next()
                                .unwrap_or(&a.name)
                                .chars()
                                .take(28)
                                .collect::<String>();
                            Button::new(("remove-attachment", i))
                                .small()
                                .tooltip(a.name.clone())
                                .when_some(a.preview.clone(), |b, img| {
                                    b.child(
                                        gpui_kit::img(gpui_kit::ImageSource::Image(img))
                                            .size(px(22.)),
                                    )
                                })
                                .when(a.preview.is_none(), |b| b.label(label))
                                .child(Icon::new(IconName::X).xsmall())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.attachments.remove(i);
                                    cx.notify();
                                }))
                        })),
                )
            })
            .child(
                Textarea::new(&self.input)
                    .appearance(false)
                    .bordered(false)
                    .w_full()
                    .text_sm(),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("chat-attach")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .tooltip(tr("添加附件"))
                            .on_click(cx.listener(|this, _, _, cx| this.pick_files(cx))),
                    )
                    .child(self.permission_button(cx))
                    .child(div().flex_1().min_w_0())
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .child(self.model_picker(cx)),
                    )
                    .child(send),
            )
            // GPUI paints the composer's border after its normal children.
            .children(
                self.permissions.open.then(|| self.permission_panel(cx))
                    .or_else(|| self.picker.then(|| self.picker_panel(cx)))
                    .or_else(|| self.completion_panel(cx))
                    .map(|panel| gpui_kit::deferred(panel).with_priority(gpui_kit::base::POPUP_PRIORITY)),
            )
            .into_any_element()
    }
}

impl Render for ChatPane {
    fn render(&mut self,window:&mut Window,cx:&mut Context<Self>) -> impl IntoElement {
        let levels = self.effort_levels();
        if !self.picker || levels.len() < 2 {
            self.slider_model = None;
            self.preview_effort = None;
        } else if self.slider_model != self.model
            || self.effort_slider.read(cx).max_value() != (levels.len() - 1) as f32
        {
            let max = (levels.len() - 1) as f32;
            let index = levels.iter().position(|v| Some(v) == self.effort.as_ref())
                .unwrap_or(levels.len() / 2);
            self.effort_slider.update(cx, |slider, cx| {
                slider.set_max(max, window, cx);
                slider.set_value(index as f32, window, cx);
            });
            self.slider_model = self.model.clone();
            self.preview_effort = None;
        }
        let muted=cx.theme().muted_foreground;
        let mut list=v_flex().id("chat-transcript").flex_1().min_h_0().gap_2().px_4().py_3()
            .overflow_y_scroll().track_scroll(&self.scroll);
        if self.turns.is_empty() && self.available() {
            list = list.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(agent_icon(&self.record.agent).size_8())
                    .child(Label::new(self.title()).text_base().font_semibold())
                    .child(
                        Label::new(if self.can_chat() {
                            if self.restored_session {format!("{} · {}",tr("继续历史会话"),self.record.session.as_deref().unwrap_or_default())}else{tr("在当前工作区开始对话")}
                        } else {
                            tr("此 Agent 使用终端交互")
                        })
                        .text_sm()
                        .text_color(muted),
                    )
                    .children((!self.can_chat()).then(|| {
                        Button::new("chat-terminal-only")
                            .primary()
                            .small()
                            .icon(IconName::SquareTerminal)
                            .label(tr("启动终端"))
                            .on_click(cx.listener(|this, _, _, cx| this.launch_terminal(cx)))
                    })),
            );
        } else {
            list=list.children(self.turns.iter().enumerate().map(|(i,t)|self.turn(i,t,cx)));
        }
        if !self.available() {
            list = list.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(Icon::new(IconName::Bot).size_8().text_color(muted))
                    .child(
                        Label::new(if self.scanning {
                            tr("检测中…")
                        } else if self.locked() {
                            tr("此主机尚未安装该会话的 Agent")
                        } else {
                            tr("未检测到已安装的 Agent，请安装后重新检测")
                        })
                        .text_sm()
                        .text_color(muted),
                    )
                    .when(!self.scanning, |view| {
                        view.child(
                            Button::new("chat-rescan")
                                .small()
                                .icon(IconName::RefreshCw)
                                .label(tr("重新检测"))
                                .on_click(cx.listener(|this, _, _, cx| this.discover(cx))),
                        )
                    }),
            );
        }
        if self.running() {
            list=list.child(h_flex().gap_2().flex_shrink_0().items_center()
                .child(agent_icon(&self.record.agent).small())
                .child(Label::new(if self.stopping {tr("正在停止…")} else if !self.approvals.is_empty(){tr("等待授权")}else{tr("正在处理…")})
                    .text_color(muted).text_sm()));
        }
        let folder = self
            .root
            .rsplit(['/', '\\'])
            .find(|s| !s.is_empty())
            .unwrap_or(&self.root)
            .to_owned();
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_drop(cx.listener(|this, drag: &FileDrag, window, cx| {
                if drag.ws == this.workspace
                    && drag.remote == this.backend.is_remote()
                    && this.can_chat()
                {
                    this.attach_paths(&drag.paths,false,cx);
                    this.focus(window,cx);
                }
            }))
            .on_drop(cx.listener(|this,paths:&gpui_kit::ExternalPaths,w,cx|{
                if this.can_chat(){this.external(paths,cx);this.focus(w,cx);}
            }))
            .child(self.header(cx))
            .child(list.vertical_scrollbar(&self.scroll))
            .children(self.approvals.front().map(|a| self.approval(a, cx)))
            .children(self.error.as_ref().map(|error| {
                div()
                    .id("chat-error")
                    .mx_3()
                    .mb_2()
                    .max_h(px(96.))
                    .overflow_y_scroll()
                    .child(
                        Label::new(error.clone())
                            .id("chat-error-text")
                            .selectable(true)
                            .whitespace_normal()
                            .text_xs()
                            .text_color(cx.theme().danger),
                    )
            }))
            .children(self.notice_text().map(|text| self.notice_card(text, cx)))
            .child(self.composer(cx))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_4()
                    .h(px(28.))
                    .gap_1()
                    .items_center()
                    .text_color(muted)
                    .child(
                        Icon::new(if self.backend.is_remote() {
                            IconName::Server
                        } else {
                            IconName::Folder
                        })
                        .xsmall(),
                    )
                    .child(
                        Label::new(folder)
                            .text_xs()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .child(Icon::new(IconName::GitBranch).xsmall())
                    .child(
                        Label::new(self.branch.clone())
                            .text_xs()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    ),
            )
    }
}
