//! Copy for the native window-close guard.

use gpui_kit::SharedString;

use crate::i18n::{tr, tr_args};

pub(crate) const LISTED_FILES: usize = 5;

pub(crate) fn window_close_running_message(running_terminals: usize) -> String {
    tr_args(
        "有 {terminals} 个终端仍在运行程序。关闭窗口会终止这些程序及其子进程。",
        &[("terminals", running_terminals.to_string())],
    )
}

pub(crate) fn window_close_title(
    titles: &[SharedString],
    running_terminals: usize,
    running_chats: usize,
    open_chats: usize,
) -> String {
    if !titles.is_empty() {
        tr("未保存的更改")
    } else if running_chats > 0 {
        tr("Agent 正在运行")
    } else if open_chats > 0 {
        tr("关闭对话")
    } else if running_terminals > 0 {
        tr("终端仍在运行")
    } else {
        tr("关闭窗口")
    }
}

pub(crate) fn window_close_confirm_label(
    titles: &[SharedString],
    running: bool,
    installing: bool,
) -> String {
    if !titles.is_empty() {
        if installing {
            tr("不保存并安装")
        } else {
            tr("不保存并退出")
        }
    } else if running {
        tr("仍要退出")
    } else {
        tr("确认")
    }
}

/// Describe each kind of work at risk in the same confirmation.
pub(crate) fn window_close_body(
    titles: &[SharedString],
    running_terminals: usize,
    running_chats: usize,
    open_chats: usize,
) -> String {
    let mut warnings = Vec::new();
    if running_chats > 0 {
        warnings.push(tr_args(
            "关闭窗口会中断 {count} 个正在处理任务的 Agent 对话。",
            &[("count", running_chats.to_string())],
        ));
    }
    if open_chats > 0 {
        warnings.push(tr_args(
            "关闭窗口会结束 {count} 个 Agent 对话。",
            &[("count", open_chats.to_string())],
        ));
    }
    if running_terminals > 0 {
        warnings.push(window_close_running_message(running_terminals));
    }
    if !titles.is_empty() {
        warnings.push(window_close_message(titles));
    }
    warnings.join("\n\n")
}

pub(crate) fn window_close_message(titles: &[SharedString]) -> String {
    let mut message = tr_args(
        "关闭窗口将丢失 {count} 个文件中的未保存更改：",
        &[("count", titles.len().to_string())],
    );
    for title in titles.iter().take(LISTED_FILES) {
        message.push_str(&format!("\n• {title}"));
    }
    if titles.len() > LISTED_FILES {
        message.push_str(&format!(
            "\n{}",
            tr_args(
                "…另有 {count} 个文件",
                &[("count", (titles.len() - LISTED_FILES).to_string())],
            )
        ));
    }
    message.push_str("\n\n");
    message.push_str(&tr(
        "取消后可逐个保存；只有明确选择“不保存并退出”才会关闭窗口。",
    ));
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_dirty_files_and_truncates_the_tail() {
        let titles: Vec<SharedString> = ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f.rs"]
            .into_iter()
            .map(SharedString::from)
            .collect();
        let message = window_close_message(&titles);

        assert!(message.contains(&tr_args(
            "关闭窗口将丢失 {count} 个文件中的未保存更改：",
            &[("count", "6".to_string())],
        )));
        assert!(message.contains("• e.rs"));
        assert!(!message.contains("• f.rs"));
        assert!(message.contains(&tr_args(
            "…另有 {count} 个文件",
            &[("count", "1".to_string())],
        )));
        assert!(message.contains(&tr("不保存并退出")));
    }

    #[test]
    fn running_terminals_alone_get_their_own_title_and_body() {
        let titles: Vec<SharedString> = Vec::new();
        let body = window_close_body(&titles, 2, 0, 0);

        assert_eq!(window_close_title(&titles, 2, 0, 0), tr("终端仍在运行"));
        assert_eq!(
            window_close_confirm_label(&titles, true, false),
            tr("仍要退出")
        );
        assert_eq!(
            body,
            tr_args(
                "有 {terminals} 个终端仍在运行程序。关闭窗口会终止这些程序及其子进程。",
                &[("terminals", "2".to_string())],
            )
        );
    }

    #[test]
    fn running_chats_are_reported_separately_from_terminal_processes() {
        let chat_warning = tr_args(
            "关闭窗口会中断 {count} 个正在处理任务的 Agent 对话。",
            &[("count", "2".into())],
        );
        assert_eq!(window_close_title(&[], 0, 2, 0), tr("Agent 正在运行"));
        assert_eq!(window_close_body(&[], 0, 2, 0), chat_warning);
        let mixed = window_close_body(&["draft.rs".into()], 1, 2, 0);
        assert!(mixed.contains(&chat_warning));
        assert!(mixed.contains(&window_close_running_message(1)));
        assert!(mixed.contains("draft.rs"));
    }

    #[test]
    fn idle_chat_conversations_are_disclosed_before_closing() {
        let body = window_close_body(&[], 0, 0, 2);
        assert_eq!(window_close_title(&[], 0, 0, 2), tr("关闭对话"));
        assert_eq!(
            body,
            tr_args(
                "关闭窗口会结束 {count} 个 Agent 对话。",
                &[("count", "2".into())],
            )
        );
    }

    #[test]
    fn combined_risk_discloses_terminals_and_unsaved_files() {
        let titles: Vec<SharedString> = ["one.rs"].into_iter().map(SharedString::from).collect();
        let body = window_close_body(&titles, 1, 0, 0);

        assert_eq!(window_close_title(&titles, 1, 0, 0), tr("未保存的更改"));
        assert_eq!(
            window_close_confirm_label(&titles, true, false),
            tr("不保存并退出")
        );
        assert!(body.contains(&tr_args(
            "有 {terminals} 个终端仍在运行程序。关闭窗口会终止这些程序及其子进程。",
            &[("terminals", "1".to_string())],
        )));
        assert!(body.contains(&tr_args(
            "关闭窗口将丢失 {count} 个文件中的未保存更改：",
            &[("count", "1".to_string())],
        )));
        assert!(body.contains("• one.rs"));
    }

    #[test]
    fn a_clean_window_still_asks_before_closing() {
        let titles: Vec<SharedString> = Vec::new();

        assert_eq!(window_close_title(&titles, 0, 0, 0), tr("关闭窗口"));
        assert_eq!(
            window_close_confirm_label(&titles, false, false),
            tr("确认")
        );
        assert!(window_close_body(&titles, 0, 0, 0).is_empty());
    }

    #[test]
    fn names_every_file_when_the_list_is_short() {
        let titles: Vec<SharedString> = ["one.rs", "two.rs"]
            .into_iter()
            .map(SharedString::from)
            .collect();
        let message = window_close_message(&titles);

        assert!(message.contains(&tr_args(
            "关闭窗口将丢失 {count} 个文件中的未保存更改：",
            &[("count", "2".to_string())],
        )));
        assert!(message.contains("• one.rs"));
        assert!(message.contains("• two.rs"));
        assert!(!message.contains(&tr_args(
            "…另有 {count} 个文件",
            &[("count", "1".to_string())],
        )));
    }
}
