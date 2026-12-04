//! Copy for the native window-close guard.

use gpui_kit::SharedString;

pub(crate) const LISTED_FILES: usize = 5;

pub(crate) fn window_close_message(titles: &[SharedString]) -> String {
    let mut message = format!("关闭窗口将丢失 {} 个文件中的未保存更改：", titles.len());
    for title in titles.iter().take(LISTED_FILES) {
        message.push_str(&format!("\n• {title}"));
    }
    if titles.len() > LISTED_FILES {
        message.push_str(&format!("\n…另有 {} 个文件", titles.len() - LISTED_FILES));
    }
    message.push_str("\n\n取消后可逐个保存；只有明确选择“不保存并退出”才会关闭窗口。");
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

        assert!(message.contains("6 个文件"));
        assert!(message.contains("• e.rs"));
        assert!(!message.contains("• f.rs"));
        assert!(message.contains("另有 1 个文件"));
        assert!(message.contains("不保存并退出"));
    }

    #[test]
    fn names_every_file_when_the_list_is_short() {
        let titles: Vec<SharedString> = ["one.rs", "two.rs"]
            .into_iter()
            .map(SharedString::from)
            .collect();
        let message = window_close_message(&titles);

        assert!(message.contains("2 个文件"));
        assert!(message.contains("• one.rs"));
        assert!(message.contains("• two.rs"));
        assert!(!message.contains("另有"));
    }
}
