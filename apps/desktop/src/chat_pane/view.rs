use super::*;
use crate::{file_ops::FileDrag, pane_dock::attach_pane_drag, ui::agent_icon::agent_icon};
use gpui_kit::assets::IconName;
use gpui_kit::base::text::TextView;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _}, h_flex, input::Textarea, label::Label,
    menu::{DropdownMenu as _, PopupMenuItem}, v_flex,
};
use gpui_kit::{AnyElement, ClipboardItem, Render, div, px, relative};

impl ChatPane {
    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let weak = cx.entity().downgrade();
        let available = self.installed.clone();
        let selected = self.record.agent.clone();
        let mut catalog = self
            .catalog
            .iter()
            .filter(|a| a.enabled)
            .map(|a| (a.id.clone(), a.name.clone()))
            .collect::<Vec<_>>();
        catalog.sort_by_key(|(id, _)| (!available.contains(id), chat::driver(id).is_none()));
        let locked = self.locked() || self.scanning;
        let picker = Button::new("chat-agent")
            .small()
            .ghost()
            .icon(if self.available() || self.locked() {
                agent_icon(&selected)
            } else {
                Icon::new(IconName::Bot)
            })
            .label(self.title())
            .disabled(locked)
            .tooltip(if locked {
                tr("在新对话中切换 Agent")
            } else {
                tr("选择 Agent")
            })
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(390.)).min_w(px(230.));
                let mut group = None;
                for (id, name) in &catalog {
                    let installed = available.contains(id);
                    let native = chat::driver(id).is_some();
                    if group != Some((installed, native)) {
                        group = Some((installed, native));
                        let title = match (installed, native) {
                            (true, true) => tr("已安装 · 对话和终端"),
                            (true, false) => tr("已安装 · 终端"),
                            (false, true) => tr("未安装 · 对话和终端"),
                            (false, false) => tr("未安装 · 仅终端"),
                        };
                        menu=menu.label(title);
                    }
                    let weak = weak.clone();
                    let id = id.clone();
                    menu = menu.item(
                        PopupMenuItem::new(name.clone())
                            .icon(agent_icon(&id))
                            .disabled(!installed)
                            .checked(installed && id == selected)
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if this.locked() || !this.installed.contains(&id) {
                                        return;
                                    }
                                    this.disconnect();
                                    this.record.agent = id.clone();
                                    this.preserve_agent = true;
                                    this.error = None;
                                    this.model = None;
                                    this.focus(window, cx);
                                    cx.emit(ChatPaneEvent::Changed);
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });
        let grip=attach_pane_drag(div().id(("chat-drag",cx.entity().entity_id())).h_full().flex_1().min_w_0()
            .flex().items_center().overflow_hidden()
            .child(Icon::new(IconName::GripVertical).xsmall().text_color(muted)),self.drag.clone(),self.title());
        h_flex().h(px(36.)).gap_1().px_2().items_center().flex_shrink_0().border_b_1()
            .border_color(cx.theme().border)
            .child(div().min_w_0().overflow_hidden().child(picker))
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
                Button::new("chat-cli")
                    .xsmall()
                    .ghost()
                    .icon(IconName::SquareTerminal)
                    .label("CLI")
                    .disabled(!self.available())
                    .tooltip(if self.fork_id().is_some() {
                        tr("在终端中打开对话副本")
                    } else {
                        tr("在右侧启动新的 Agent 终端")
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.launch_terminal(cx))),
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

    fn model_picker(&self,cx:&mut Context<Self>)->AnyElement {
        let label=self.model.clone().unwrap_or_else(||tr("默认模型"));
        let choices=self.models.clone();
        let current=self.model.clone();
        let weak=cx.entity().downgrade();
        let enabled = !self.running() && !choices.is_empty();
        if !enabled {
            return Label::new(label).text_xs().text_color(cx.theme().muted_foreground)
                .overflow_hidden().whitespace_nowrap().text_ellipsis().into_any_element();
        }
        Button::new("chat-model").xsmall().ghost().icon(IconName::ChevronDown).label(label)
            .dropdown_menu(move |mut menu,_,_|{
                menu=menu.scrollable(true).max_h(px(320.));
                for model in &choices {
                    let id=model.id.clone();
                    let weak=weak.clone();
                    menu=menu.item(PopupMenuItem::new(model.name.clone()).checked(current.as_ref()==Some(&id))
                        .on_click(move |_,_,cx|{
                            let _=weak.update(cx,|this,cx|{
                                if !this.running() { this.command(ChatInput::Model{id:id.clone()},cx); }
                            });
                        }));
                }
                menu
            }).into_any_element()
    }

    fn turn(&self,ix:usize,turn:&Turn,cx:&mut Context<Self>)->AnyElement {
        let muted=cx.theme().muted_foreground;
        let last=ix+1==self.turns.len();
        let pending=last && self.running();
        let mut row=v_flex().w_full().gap_2().py_2().flex_shrink_0()
            .child(h_flex().w_full().justify_end().child(
                div().max_w(relative(0.88)).rounded_lg().px_3().py_2().bg(cx.theme().muted)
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
            .child(h_flex().gap_2().justify_end()
                .child(Button::new("chat-deny").xsmall().label(tr("拒绝"))
                    .on_click(cx.listener(move |this,_,_,cx|this.respond(ticket,false,cx))))
                .child(Button::new("chat-allow").xsmall().primary().label(tr("允许一次")).disabled(!request.can_allow)
                    .on_click(cx.listener(move |this,_,_,cx|this.respond(ticket,true,cx)))))
            .into_any_element()
    }

    fn composer(&self,cx:&mut Context<Self>)->AnyElement {
        let busy=self.running();
        let active = !self.input.read(cx).value().trim().is_empty();
        let send=Button::new("chat-submit").small().primary().rounded_full()
            .icon(if busy {IconName::Square} else {IconName::ArrowUp})
            .disabled(!active && !busy)
            .tooltip(if self.stopping{tr("断开此对话")}else if busy{tr("停止生成")}else{tr("发送（Enter），换行（Shift+Enter）")})
            .on_click(cx.listener(|this,_,window,cx|if this.running(){this.stop(cx);}else{this.submit(window,cx);}));
        let weak=cx.entity().downgrade();
        let files=self.files.clone();
        let changes=Button::new("chat-files").xsmall().ghost().icon(IconName::GitCompare)
            .label(files.len().to_string()).tooltip(tr("工作区改动"))
            .dropdown_menu(move |mut menu,_,_|{
                let owner=weak.clone();
                menu=menu.max_h(px(340.)).scrollable(true).item(PopupMenuItem::new(tr("打开源代码管理"))
                    .icon(IconName::GitBranch).on_click(move |_,_,cx|{
                        let _=owner.update(cx,|_,cx|cx.emit(ChatPaneEvent::Review));
                    }));
                for (path,staged) in &files {
                    let (path,staged,weak)=(path.clone(),*staged,weak.clone());
                    let label=if staged{format!("{} · {path}",tr("已暂存"))}else{path.clone()};
                    menu=menu.item(PopupMenuItem::new(label).on_click(move |_,_,cx|{
                        let _=weak.update(cx,|_,cx|cx.emit(ChatPaneEvent::Diff{path:path.clone(),staged}));
                    }));
                }
                menu
            });
        v_flex().flex_shrink_0().mx_3().mb_1().px_2().py_2().gap_1().border_1()
            .border_color(cx.theme().border).rounded_lg().bg(cx.theme().muted.opacity(0.45))
            .child(Textarea::new(&self.input).appearance(false).bordered(false).w_full().text_sm())
            .child(h_flex().items_center().gap_1().child(changes)
                .child(div().flex_1().min_w_0())
                .child(div().min_w_0().overflow_hidden().child(self.model_picker(cx))).child(send))
            .into_any_element()
    }
}

impl Render for ChatPane {
    fn render(&mut self,_:&mut Window,cx:&mut Context<Self>) -> impl IntoElement {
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
                            tr("在当前工作区开始对话")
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
                    let text = drag
                        .paths
                        .iter()
                        .map(|path| format!("@{path}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    this.append_draft(&text, window, cx);
                }
            }))
            .child(self.header(cx))
            .child(list)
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
            .children((self.scanning || self.can_chat()).then(|| self.composer(cx)))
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
