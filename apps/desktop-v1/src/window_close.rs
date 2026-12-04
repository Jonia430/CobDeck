//! Copy for the native window-close guard.

use gpui_kit::SharedString;

use crate::i18n::{tr, tr_args};

pub(crate) const LISTED_FILES: usize = 5;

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
