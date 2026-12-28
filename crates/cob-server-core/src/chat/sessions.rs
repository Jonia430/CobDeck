//! Session discovery runs on the agent host. Never expose a session from
//! another workspace, even if the provider ignores its cwd filter.
use cob_agent::chat::valid_session_id;
use cob_server_protocol::ChatSessionSummary;
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
};

fn same_root(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        a.trim_start_matches(r"\\?\")
            .replace('/', "\\")
            .eq_ignore_ascii_case(&b.trim_start_matches(r"\\?\").replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}
fn summary(id: &str, title: &str) -> Option<ChatSessionSummary> {
    if !valid_session_id(id) {
        return None;
    }
    let title = title.lines().next().unwrap_or_default().trim();
    let title = if title.is_empty() { id } else { title };
    Some(ChatSessionSummary {
        id: id.into(),
        title: title.chars().take(120).collect(),
    })
}
pub(super) fn from_rpc(result: &Value, cwd: &str, codex: bool) -> Vec<ChatSessionSummary> {
    let (key, id) = if codex {
        ("data", "id")
    } else {
        ("sessions", "sessionId")
    };
    result[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            if !same_root(row["cwd"].as_str()?, cwd) {
                return None;
            }
            let title = ["title", "name", "preview"]
                .iter()
                .find_map(|k| row[*k].as_str())
                .unwrap_or_default();
            summary(row[id].as_str()?, title)
        })
        .take(100)
        .collect()
}

pub(super) fn claude(cwd: &str) -> Vec<ChatSessionSummary> {
    project_dir(cwd)
        .map(|dir| claude_dir(&dir, cwd))
        .unwrap_or_default()
}

fn project_dir(cwd: &str) -> Option<std::path::PathBuf> {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|h| h.join(".claude")));
    let config = config?;
    let slug: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    Some(config.join("projects").join(slug))
}
fn claude_dir(dir: &Path, cwd: &str) -> Vec<ChatSessionSummary> {
    let Ok(files) = fs::read_dir(dir) else {
        return vec![];
    };
    let mut paths: Vec<_> = files
        .flatten()
        .filter_map(|entry| {
            let p = entry.path();
            if p.extension()?.to_str()? != "jsonl" || !entry.file_type().ok()?.is_file() {
                return None;
            }
            Some((entry.metadata().ok()?.modified().ok()?, p))
        })
        .collect();
    paths.sort_unstable_by_key(|(time, _)| std::cmp::Reverse(*time));
    paths
        .into_iter()
        .take(150)
        .filter_map(|(_, path)| {
            let id = path.file_stem()?.to_str()?;
            let file = fs::File::open(&path).ok()?;
            for line in BufReader::new(file.take(256 * 1024))
                .lines()
                .map_while(Result::ok)
            {
                let Ok(row) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if row["type"] != "user" || row["isMeta"] == true || row["isSidechain"] == true {
                    continue;
                }
                if row["sessionId"] != id || !same_root(row["cwd"].as_str()?, cwd) {
                    return None;
                }
                let body = &row["message"]["content"];
                let title = body
                    .as_str()
                    .or_else(|| body.pointer("/0/text").and_then(Value::as_str))
                    .unwrap_or_default();
                return summary(id, title);
            }
            None
        })
        .take(100)
        .collect()
}

// Export only user-visible text. Tool payloads, thinking, images and system
// messages never belong in the transcript returned to the desktop.
type Turns = std::collections::VecDeque<(String, String)>;

fn add_text(turns: &mut Turns, user: bool, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    if user {
        if turns.len() >= 32 {
            turns.pop_front();
        }
        turns.push_back((String::new(), String::new()));
    }
    let Some((prompt, reply)) = turns.back_mut() else {
        return;
    };
    let target = if user { prompt } else { reply };
    if !target.is_empty() {
        target.push('\n');
    }
    let limit = 8192usize.saturating_sub(target.len()).min(text.len());
    target.push_str(&text[..text.floor_char_boundary(limit)]);
}

fn content(body: &Value) -> String {
    if let Some(text) = body.as_str() {
        return text.to_owned();
    }
    body.as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn codex_transcript(thread: &Value, cwd: &str) -> Vec<(String, String)> {
    if !same_root(thread["cwd"].as_str().unwrap_or_default(), cwd) {
        return vec![];
    }
    let mut rows = Turns::new();
    for turn in thread["turns"].as_array().into_iter().flatten() {
        for item in turn["items"].as_array().into_iter().flatten() {
            match item["type"].as_str() {
                Some("userMessage") => add_text(&mut rows, true, &content(&item["content"])),
                Some("agentMessage") if item["phase"] != "commentary" => {
                    add_text(&mut rows, false, &content(&item["text"]))
                }
                _ => {}
            }
        }
    }
    rows.into()
}

pub(super) fn claude_transcript(cwd: &str, id: &str) -> Vec<(String, String)> {
    let Some(dir) = project_dir(cwd) else {
        return vec![];
    };
    if !valid_session_id(id) {
        return vec![];
    }
    let path = dir.join(format!("{id}.jsonl"));
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return vec![];
    }
    let Ok(mut file) = fs::File::open(path) else {
        return vec![];
    };
    use std::io::{Seek, SeekFrom};
    const LIMIT: u64 = 8 * 1024 * 1024;
    if file.metadata().is_ok_and(|m| m.len() > LIMIT) {
        let _ = file.seek(SeekFrom::End(-(LIMIT as i64)));
    }
    claude_messages(BufReader::new(file.take(LIMIT)), cwd, id)
}

fn claude_messages(file: impl BufRead, cwd: &str, id: &str) -> Vec<(String, String)> {
    let mut rows = Turns::new();
    for line in file.lines().map_while(Result::ok) {
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if row["sessionId"] != id
            || !same_root(row["cwd"].as_str().unwrap_or_default(), cwd)
            || row["isMeta"] == true
            || row["isSidechain"] == true
        {
            continue;
        }
        if matches!(row["type"].as_str(), Some("user" | "assistant")) {
            add_text(
                &mut rows,
                row["type"] == "user",
                &content(&row["message"]["content"]),
            );
        }
    }
    rows.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn claude_matches_both_cwd_and_session_file() {
        let root = tempfile::tempdir().unwrap();
        for (name, id, cwd) in [
            ("mine", "mine", "/a"),
            ("another", "another", "/b"),
            ("wrong", "other", "/a"),
        ] {
            fs::write(root.path().join(format!("{name}.jsonl")),json!({"type":"user","cwd":cwd,"sessionId":id,"message":{"content":"Hello\nworld"}}).to_string()).unwrap();
        }
        let rows = claude_dir(root.path(), "/a");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Hello");
        assert_eq!(rows[0].id, "mine");
    }
    #[test]
    fn chat_history_only_contains_visible_messages() {
        let lines=[
            json!({"type":"user","cwd":"/a","sessionId":"s","message":{"content":"hello"}}),
            json!({"type":"user","cwd":"/a","sessionId":"s","message":{"content":[{"type":"tool_result","text":"secret"}]}}),
            json!({"type":"assistant","cwd":"/a","sessionId":"s","message":{"content":[{"type":"thinking","text":"hidden"},{"type":"text","text":"reply"}]}}),
            json!({"type":"assistant","cwd":"/b","sessionId":"s","message":{"content":"wrong"}})
        ].map(|v|v.to_string()).join("\n");
        let expected = vec![("hello".to_string(), "reply".to_string())];
        assert_eq!(claude_messages(lines.as_bytes(), "/a", "s"), expected);
        let thread = json!({"cwd":"/a","turns":[{"items":[
            {"type":"userMessage","content":[{"type":"text","text":"hello"}]},
            {"type":"commandExecution","text":"hidden"},{"type":"agentMessage","text":"reply"}]}]});
        assert_eq!(codex_transcript(&thread, "/a"), expected);
        assert!(codex_transcript(&thread, "/b").is_empty());
    }
    #[test]
    fn filters_unrelated_or_invalid_sessions() {
        let rows = from_rpc(
            &json!({"data":[{"id":"mine","cwd":"/a"},{"id":"--option","cwd":"/a"},{"id":"other","cwd":"/b"}]}),
            "/a",
            true,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "mine");
    }
}
