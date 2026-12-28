//! Git actions shared by the tool panel, commit viewer and repository dialog.
use super::*;
mod manager;
use crate::backend::RepoCommand;
use cob_server_protocol::{ConflictResolution, GitAction, GitIntegrationAction, GitRepository};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section { Branches, Remotes, Stashes, Worktrees }

#[derive(Clone)]
pub(crate) enum Intent {
    Commit { push: bool },
    Manage(Section),
    Run(RepoCommand),
    StashDiff(String),
    OpenWorktree(String),
    OpenFile(String),
}

fn command_title(command: &RepoCommand) -> String {
    use RepoCommand::*;
    use GitAction::*;
    match command {
        CreateBranch(name) => format!("{}  {name}", tr("新建并切换分支")),
        SwitchBranch(name) => format!("{}  {name}", tr("切换分支")),
        DeleteBranch(name) => format!("{}  {name}", tr("删除已合并的分支")),
        NewWorktree(name) => format!("{}  {name}", tr("新建工作树")),
        Push => tr("推送"),
        Integrate { operation, action, target } => {
            let op = match operation.as_str() {
                "merge" => tr("合并"), "rebase" => tr("变基"), "cherry-pick" => tr("拣选"),
                "revert" => tr("撤销提交"), _ => operation.clone(),
            };
            match action {
                GitIntegrationAction::Start => format!("{op}  {}", target.as_deref().unwrap_or_default()),
                GitIntegrationAction::Continue => format!("{} · {op}", tr("继续")),
                GitIntegrationAction::Abort => format!("{} · {op}", tr("中止")),
            }
        }
        Action(Fetch) => tr("抓取"),
        Action(Pull) => tr("快进拉取"),
        Action(Stash { include_untracked, .. }) => if *include_untracked { tr("储藏更改和未跟踪文件") } else { tr("储藏已跟踪文件") },
        Action(ApplyStash { commit, pop }) => format!("{}  {}", if *pop { tr("弹出储藏") } else { tr("应用储藏") }, commit.chars().take(10).collect::<String>()),
        Action(DropStash { commit }) => format!("{}  {}", tr("删除储藏"), commit.chars().take(10).collect::<String>()),
        Action(SetUpstream { branch, upstream }) => format!("{}  {branch} → {upstream}", tr("设置上游")),
        Action(TrackRemote { remote }) => format!("{}  {remote}", tr("跟踪远端分支")),
        Action(Resolve { path, resolution }) => format!("{}  {path}", match resolution {
            ConflictResolution::Ours => tr("采用 ours 并暂存"),
            ConflictResolution::Theirs => tr("采用 theirs 并暂存"),
            ConflictResolution::MarkResolved => tr("标记为已解决"),
        }),
        Action(Hunk { .. }) => tr("更新差异块"),
    }
}

fn changes_worktree(command: &RepoCommand) -> bool {
    matches!(command,
        RepoCommand::CreateBranch(_) | RepoCommand::SwitchBranch(_) | RepoCommand::Integrate { .. }
        | RepoCommand::Action(GitAction::Pull | GitAction::TrackRemote { .. } | GitAction::Stash { .. }
            | GitAction::ApplyStash { .. } | GitAction::Resolve { .. }))
}

impl DeckApp {
    pub(crate) fn git_intent(&mut self, ws: &str, intent: Intent, window: &mut Window, cx: &mut Context<Self>) {
        if ws != self.active_ws { return; }
        match intent {
            Intent::Commit { push } => self.commit_git(push, window, cx),
            Intent::Manage(section) => self.open_repository(section,window,cx),
            Intent::Run(command) => {
                if matches!(command, RepoCommand::Action(GitAction::Fetch)) {
                    self.run_repo_command(command,window,cx);
                } else {
                    self.confirm_repo_command(command,window,cx);
                }
            }
            Intent::StashDiff(commit) => self.open_commit(ws,&format!("stash:{commit}"),window,cx),
            Intent::OpenFile(path) => self.open_file(ws,&path,window,cx),
            Intent::OpenWorktree(path) => {
                let workspace = if self.is_remote() {
                    self.workspaces.add_remote(path)
                } else {
                    self.workspaces.add_local(PathBuf::from(path))
                };
                match workspace {
                    Ok(workspace) => self.finish_add_workspace(workspace,window,cx),
                    Err(error) => self.workspace_add_failed(error.to_string(),window,cx),
                }
            }
        }
    }

    pub(super) fn confirm_repo_command(&mut self, command: RepoCommand, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else { return; };
        let title = command_title(&command);
        let branch = space.git.branch.clone();
        let ws = self.active_ws.clone();
        let generation = self.host_generation;
        let root = space.root.display().to_string();
        let description = match &command {
            RepoCommand::DeleteBranch(_) => tr("只删除已合并的本地分支。"),
            RepoCommand::NewWorktree(name) => {
                let folder = format!("{}-{}", space.root.file_name().unwrap_or_default().to_string_lossy(), name.replace(['/', '\\'], "-"));
                format!("{}  {}", tr("从 HEAD 创建分支和目录"),space.root.with_file_name(folder).display())
            }
            RepoCommand::Action(GitAction::DropStash { .. }) => tr("此储藏将被删除。请确认不再需要其中的更改。"),
            RepoCommand::Action(GitAction::Resolve { resolution: ConflictResolution::Ours | ConflictResolution::Theirs, .. }) =>
                tr("将用所选版本覆盖工作区文件并暂存。变基时 ours 是目标分支，theirs 是正在重放的提交。"),
            RepoCommand::Integrate { action: GitIntegrationAction::Abort, .. } => tr("中止操作会放弃本次冲突解决中的更改。"),
            RepoCommand::Push => format!("{}  {}", tr("推送到"),space.git.upstream.as_deref().unwrap_or("origin")),
            RepoCommand::Action(GitAction::Pull) => tr("仅允许快进，不创建合并提交。"),
            _ => tr("确认对当前仓库执行此操作？"),
        };
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog,_,cx| {
            let weak = weak.clone();
            let ws = ws.clone();
            let command = command.clone();
            let branch = branch.clone();
            dialog.title(title.clone()).w(px(510.))
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(format!("{root}  ·  {branch}")))
                .child(div().text_sm().child(description.clone()))
                .footer(DialogFooter::new()
                    .child(Button::new("git-cancel").label(tr("取消")).on_click(|_,window,cx|window.close_dialog(cx)))
                    .child(Button::new("git-continue").primary().label(tr("确认")).on_click(move |_,window,cx| {
                        window.close_dialog(cx);
                        let _ = weak.update(cx, |this,cx| {
                            if this.host_generation == generation && this.active_ws == ws
                                && this.current_space().is_some_and(|space|space.git.branch == branch) {
                                this.run_repo_command(command.clone(),window,cx);
                            }
                        });
                    })))
        });
    }

    fn run_repo_command(&mut self, command: RepoCommand, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.active_ws.clone();
        let generation = self.host_generation;
        let Some(space) = self.current_space_mut() else { return; };
        if space.git_operation.is_some() || space.git_committing {
            window.push_notification(Notification::info(tr("另一项 Git 操作正在进行中")),cx);
            return;
        }
        if changes_worktree(&command) && space.panes.values().any(|p|p.is_dirty(cx)) {
            window.push_notification(Notification::info(tr("有未保存的编辑，请先保存再更改工作区")),cx);
            return;
        }
        let Some(backend) = space.backend.clone() else { return; };
        let title = command_title(&command);
        let worktree = matches!(command,RepoCommand::NewWorktree(_));
        space.git_operation = Some(title.clone().into());
        let reply = backend.git_run(command);
        self.refresh_tool_panels(cx);
        cx.spawn_in(window,async move |this,cx| {
            let result = reply.resolve().await;
            let _ = this.update_in(cx, |this,window,cx| {
                if this.host_generation != generation { return; }
                if let Some(space) = this.spaces.get_mut(&ws) { space.git_operation = None; }
                let ok = result.is_ok();
                let notification = match result {
                    Ok(_) => Notification::success(format!("{title} · {}",tr("完成"))),
                    Err(error) => Notification::error(format!("{title} · {error}")),
                };
                window.push_notification(notification,cx);
                if this.active_ws == ws {
                    this.refresh_git(cx);
                    this.check_open_editors(window,cx);
                    this.refresh_tool_panels(cx);
                    if worktree && ok { this.open_repository(Section::Worktrees,window,cx); }
                }
            });
        }).detach();
    }
}
