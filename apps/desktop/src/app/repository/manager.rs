use super::{DeckApp, Intent, Section};
use crate::backend::RepoCommand;
use crate::i18n::tr;
use cob_server_protocol::{GitAction, GitIntegrationAction, GitRepository};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

struct Manager {
    owner: WeakEntity<DeckApp>,
    generation: u64,
    ws: String,
    section: Section,
    remote: bool,
    branch: String,
    input: Entity<InputState>,
    message: Entity<InputState>,
    _search: Subscription,
    include_untracked: bool,
    data: Option<Result<GitRepository, String>>,
}

impl DeckApp {
    pub(super) fn open_repository(&self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else { return; };
        let Some(backend) = space.backend.clone() else { return; };
        let owner = cx.entity().downgrade();
        let ws = self.host.active_ws.clone();
        let generation = self.host_generation;
        let branch = space.git.branch.to_string();
        let manager = cx.new(|cx: &mut Context<Manager>| {
            let input = cx.new(|cx| InputState::new(window,cx).placeholder(tr("筛选或输入新分支名")));
            let message = cx.new(|cx|InputState::new(window,cx).placeholder(tr("储藏说明（可选）")));
            let search = cx.subscribe(&input, |_,_,_:&InputEvent,cx|cx.notify());
            let reply = backend.git_repository();
            cx.spawn(async move |this,cx| {
                let result = reply.resolve().await.map_err(|e|e.to_string());
                let _ = this.update(cx,|this,cx|{this.data = Some(result); cx.notify();});
            }).detach();
            Manager {
                owner, generation, ws, section, remote:backend.is_remote(), branch,
                input, message, _search:search, include_untracked:false, data:None,
            }
        });
        window.open_dialog(cx,move |dialog,_,_|dialog.w(px(700.)).title(tr("管理 Git 仓库")).child(manager.clone()));
    }
}

impl Manager {
    fn dispatch(&self, intent:Intent, window:&mut Window, cx:&mut Context<Self>) {
        let owner = self.owner.clone();
        let ws = self.ws.clone();
        let generation = self.generation;
        window.close_dialog(cx);
        window.defer(cx,move |window,cx|{
            let _ = owner.update(cx,|app,cx|{
                if generation == app.host_generation {
                    app.git_intent(&ws,intent,window,cx);
                }
            });
        });
    }

    fn action(&self, ix:usize, label:String, intent:Intent, cx:&mut Context<Self>) -> Button {
        Button::new(SharedString::from(format!("repo-{ix}-{label}"))).xsmall().ghost().label(label)
            .on_click(cx.listener(move |this,_,window,cx|this.dispatch(intent.clone(),window,cx)))
    }

    fn controls(&self,cx:&mut Context<Self>)->AnyElement {
        let row = h_flex().gap_2().w_full();
        if self.section == Section::Stashes {
            return row.child(div().min_w_0().flex_1().child(Input::new(&self.message).small()))
                .child(Button::new("stash-untracked").xsmall().outline().label(tr("包含未跟踪文件"))
                    .selected(self.include_untracked).toggled(self.include_untracked)
                    .on_click(cx.listener(|this,_,_,cx|{this.include_untracked = !this.include_untracked; cx.notify();})))
                .child(Button::new("create-stash").primary().small().label(tr("储藏"))
                    .on_click(cx.listener(|this,_,window,cx|{
                        let message = this.message.read(cx).value().trim().to_owned();
                        this.dispatch(Intent::Run(RepoCommand::Action(GitAction::Stash {message,include_untracked:this.include_untracked})),window,cx);
                    }))).into_any_element();
        }
        let worktree = self.section == Section::Worktrees;
        let branch = self.input.read(cx).value().trim().to_owned();
        let create = self.section == Section::Branches || (worktree && !self.remote);
        row.child(div().min_w_0().flex_1().child(Input::new(&self.input).small()))
            .when(create, |row|row.child(
                Button::new("repository-new").small().primary().disabled(branch.is_empty())
                    .label(if worktree {tr("新建工作树")} else {tr("新建并切换分支")})
                    .on_click(cx.listener(move |this,_,window,cx|{
                        let command = if worktree {RepoCommand::NewWorktree(branch.clone())} else {RepoCommand::CreateBranch(branch.clone())};
                        this.dispatch(Intent::Run(command),window,cx);
                    }))
            )).into_any_element()
    }

    fn entries(&self, repo:&GitRepository, cx:&mut Context<Self>) -> Vec<AnyElement> {
        use RepoCommand::*;
        let query = self.input.read(cx).value().trim().to_lowercase();
        let matches = |text:&str|text.to_lowercase().contains(&query);
        let color = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let row = |title:String,sub:String|h_flex().gap_1().py_1().border_b_1().border_color(border)
            .child(v_flex().flex_1().min_w_0()
                .child(div().truncate().text_sm().child(title))
                .when(!sub.is_empty(),|view|view.child(div().truncate().text_xs().text_color(color).child(sub))));
        let mut rows = Vec::new();
        match self.section {
            Section::Branches => {
                for (ix,b) in repo.branches.iter().enumerate().filter(|(_,b)| matches(&b.name)).take(200) {
                    let name = b.name.clone();
                    let title = if b.current {format!("✓  {name}")} else { name.clone() };
                    let upstream = b.upstream.as_deref().map(|s|format!("{s}   ↑{}  ↓{}", b.ahead,b.behind)).unwrap_or_default();
                    let mut item = row(title,upstream);
                    if !b.current {
                        let integrate = |op:&str|Intent::Run(Integrate {
                            operation:op.to_owned(), action:GitIntegrationAction::Start, target:Some(format!("refs/heads/{name}")),
                        });
                        item = item.child(self.action(ix,tr("切换"),Intent::Run(SwitchBranch(name.clone())),cx))
                            .child(self.action(ix,tr("合并"),integrate("merge"),cx))
                            .child(self.action(ix,tr("变基"),integrate("rebase"),cx))
                            .child(self.action(ix,tr("删除"),Intent::Run(DeleteBranch(name)),cx));
                    }
                    rows.push(item.into_any_element());
                }
            }
            Section::Remotes => {
                for (ix,name) in repo.remotes.iter().enumerate().filter(|(_,name)|matches(name)).take(200) {
                    let track = GitAction::TrackRemote {remote:name.clone()};
                    let upstream = GitAction::SetUpstream {branch:self.branch.clone(),upstream:name.clone()};
                    rows.push(row(name.clone(),String::new())
                        .child(self.action(ix,tr("跟踪"),Intent::Run(Action(track)),cx))
                        .child(self.action(ix,tr("设置上游"),Intent::Run(Action(upstream)),cx))
                        .child(self.action(ix,tr("合并"),Intent::Run(Integrate {
                            operation:"merge".into(),action:GitIntegrationAction::Start,target:Some(format!("refs/remotes/{name}"))
                        }),cx)).into_any_element());
                }
            }
            Section::Stashes => {
                for (ix,s) in repo.stashes.iter().enumerate() {
                    let apply = |pop|Intent::Run(Action(GitAction::ApplyStash { commit:s.commit.clone(), pop }));
                    rows.push(row(s.name.clone(),s.date.clone())
                        .child(self.action(ix,tr("查看差异"),Intent::StashDiff(s.commit.clone()),cx))
                        .child(self.action(ix,tr("应用"),apply(false),cx))
                        .child(self.action(ix,tr("弹出"),apply(true),cx))
                        .child(self.action(ix,tr("删除"),Intent::Run(Action(GitAction::DropStash {commit:s.commit.clone()})),cx))
                        .into_any_element());
                }
            }
            Section::Worktrees => {
                for (ix,tree) in repo.worktrees.iter().enumerate().filter(|(_,t)|matches(&t.branch)||matches(&t.path)) {
                    let mut name = if tree.branch.is_empty() {tree.head.chars().take(10).collect()} else {tree.branch.clone()};
                    if tree.current { name = format!("✓  {name}"); }
                    if tree.locked { name.push_str("  🔒"); }
                    rows.push(row(name,tree.path.clone())
                        .child(self.action(ix,tr("打开工作区"),Intent::OpenWorktree(tree.path.clone()),cx).disabled(tree.current))
                        .into_any_element());
                }
            }
        }
        rows
    }
}

impl Render for Manager {
    fn render(&mut self, _window:&mut Window,cx:&mut Context<Self>) -> impl IntoElement {
        let mut sections = h_flex().gap_1();
        for (ix,(section,label)) in [
            (Section::Branches,tr("本地分支")), (Section::Remotes,tr("远端分支")),
            (Section::Stashes,tr("储藏")), (Section::Worktrees,tr("工作树")),
        ].into_iter().enumerate() {
            sections = sections.child(Button::new(("repo-section",ix)).ghost().small().label(label)
                .selected(section == self.section).toggled(section == self.section)
                .on_click(cx.listener(move |this,_,window,cx|{
                    this.input.update(cx,|input,cx|input.set_value("",window,cx));
                    this.section = section; cx.notify();
                })));
        }
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex().id("repository-items").w_full().h(px(310.)).overflow_y_scroll().text_sm();
        list = match &self.data {
            Some(Ok(repo)) => {
                let rows = self.entries(repo,cx);
                if rows.is_empty() { list.text_color(muted).child(tr("没有匹配的项目")) } else { list.children(rows) }
            }
            Some(Err(error)) => list.text_color(cx.theme().danger).child(error.clone()),
            None => list.text_color(muted).child(tr("正在读取仓库…")),
        };
        v_flex().gap_3().w_full()
            .child(sections.child(div().flex_1()).child(div().truncate().text_xs().text_color(muted).child(self.branch.clone())))
            .child(self.controls(cx)).child(list)
    }
}
