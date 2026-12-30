use super::read::{RawSide};
use super::parse::{parse_file, parse_track};
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_repo(name: &str) -> Option<(PathBuf, GitRepo)> {
    let dir = std::env::temp_dir().join(format!(
        "cob-git-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|error| {
        panic!("cannot create {}: {error}", dir.display());
    });
    let run = |args: &[&str]| {
        let output = git_command()
            .arg("-C")
            .arg(&dir)
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("cannot run git {args:?}: {error}"));
        output.status.success()
    };
    assert!(
        run(&["init"]) || run(&["init", "-b", "main"]),
        "git init failed in {}",
        dir.display()
    );
    assert!(run(&["config", "user.email", "test@example.com"]));
    assert!(run(&["config", "user.name", "Test"]));
    assert!(run(&["config", "core.autocrlf", "false"]));
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    assert!(run(&["add", "a.txt"]));
    assert!(run(&["commit", "-m", "initial"]));
    let repo = GitRepo::new(&dir).unwrap_or_else(|error| {
        panic!("cannot open {}: {error}", dir.display());
    });
    Some((dir, repo))
}

/// An initialised repository whose branch has no commit yet.
fn temp_repo_unborn(name: &str) -> Option<(PathBuf, GitRepo)> {
    let dir = std::env::temp_dir().join(format!(
        "cob-git-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|error| {
        panic!("cannot create {}: {error}", dir.display());
    });
    let run = |args: &[&str]| {
        let output = git_command()
            .arg("-C")
            .arg(&dir)
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("cannot run git {args:?}: {error}"));
        output.status.success()
    };
    assert!(
        run(&["init"]) || run(&["init", "-b", "main"]),
        "git init failed in {}",
        dir.display()
    );
    assert!(run(&["config", "user.email", "test@example.com"]));
    assert!(run(&["config", "user.name", "Test"]));
    let repo = GitRepo::new(&dir).unwrap_or_else(|error| {
        panic!("cannot open {}: {error}", dir.display());
    });
    Some((dir, repo))
}

#[test]
fn unstage_all_works_before_the_first_commit() {
    let Some((dir, repo)) = temp_repo_unborn("unborn") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    assert!(
        repo.status()
            .unwrap()
            .files
            .iter()
            .any(|file| file.path == "a.txt" && file.staged)
    );
    repo.unstage_all().unwrap();
    let status = repo.status().unwrap();
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "a.txt" && file.unstaged && !file.staged),
        "the file should be untracked again"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn status_stage_unstage_commit() {
    let Some((dir, repo)) = temp_repo("status") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    std::fs::write(dir.join("b.txt"), "new\n").unwrap();
    let status = repo.status().unwrap();
    assert!(status.is_repo);
    assert!(!status.files.is_empty());
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "a.txt" && file.unstaged)
    );
    repo.stage(&["a.txt".to_string()]).unwrap();
    let staged = repo.status().unwrap();
    assert!(
        staged
            .files
            .iter()
            .any(|file| file.path == "a.txt" && file.staged)
    );
    repo.unstage(&["a.txt".to_string()]).unwrap();
    repo.stage(&["a.txt".to_string(), "b.txt".to_string()])
        .unwrap();
    repo.commit("test commit").unwrap();
    let clean = repo.status().unwrap();
    assert!(clean.files.iter().all(|file| file.path != "b.txt"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn status_labels_separate_untracked_and_conflicted_files() {
    let untracked = parse_file("??", "new.txt", None).unwrap();
    assert_eq!(untracked.label, "U");
    assert_eq!(untracked.kind, "untracked");
    assert!(!untracked.staged);

    let conflicted = parse_file("UU", "both.txt", None).unwrap();
    assert_eq!(conflicted.label, "!");
    assert_eq!(conflicted.kind, "conflict");

    let modified = parse_file(" M", "a.txt", None).unwrap();
    assert_eq!(modified.label, "M");
    assert_eq!(modified.kind, "modified");
    assert!(modified.unstaged && !modified.staged);

    let staged = parse_file("M ", "a.txt", None).unwrap();
    assert_eq!(staged.label, "M");
    assert!(staged.staged && !staged.unstaged);

    let ignored = parse_file("!!", "debug.log", None).unwrap();
    assert_eq!(ignored.label, "I");
    assert_eq!(ignored.kind, "ignored");
}

#[test]
fn status_uses_git_ignore_semantics_instead_of_reading_gitignore() {
    let Some((dir, repo)) = temp_repo("ignored-status") else {
        return;
    };
    std::fs::write(dir.join(".gitignore"), "*.log\n!keep.log\nbuild/\n").unwrap();
    std::fs::write(dir.join("ignored.log"), "ignored\n").unwrap();
    std::fs::write(dir.join("keep.log"), "negated\n").unwrap();
    std::fs::create_dir_all(dir.join("build/deep")).unwrap();
    std::fs::write(dir.join("build/deep/output.bin"), "ignored\n").unwrap();
    std::fs::write(dir.join(".git/info/exclude"), "private.txt\n").unwrap();
    std::fs::write(dir.join("private.txt"), "local exclude\n").unwrap();

    let status = repo.status().unwrap();
    let ignored = status.ignore_set();
    assert!(ignored.is_ignored("ignored.log"));
    assert!(ignored.is_ignored("build"));
    assert!(ignored.is_ignored("build/deep/output.bin"));
    assert!(ignored.is_ignored("private.txt"));
    assert!(!ignored.is_ignored("keep.log"));
    assert!(!ignored.is_ignored("a.txt"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn porcelain_v2_status_keeps_ignored_paths_out_of_changes() {
    let status = parse_status(
        "! build/\n! logs/debug.log\n? keep.log\n",
        std::path::PathBuf::from("."),
    );
    assert_eq!(status.ignored, vec!["build/", "logs/debug.log"]);
    assert_eq!(status.files.len(), 1);
    assert_eq!(status.files[0].path, "keep.log");

    let raw = b"! crates/pkg/target/\0! crates/pkg/ignored.log\0! root.log\0";
    let status = parse_status_bytes_with_prefix(
        raw,
        std::path::PathBuf::from("/repo/crates/pkg"),
        b"crates/pkg/",
    );
    assert_eq!(status.ignored, vec!["target/", "ignored.log"]);
    assert!(status.files.is_empty());
}

#[test]
fn stage_records_a_deleted_file() {
    let Some((dir, repo)) = temp_repo("stage-delete") else {
        return;
    };
    std::fs::remove_file(dir.join("a.txt")).unwrap();
    let status = repo.status().unwrap();
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "a.txt" && file.unstaged)
    );
    // `git add -- a.txt` fails for a deletion; `-A` stages it.
    repo.stage(&["a.txt".to_string()]).unwrap();
    let staged = repo.status().unwrap();
    assert!(
        staged
            .files
            .iter()
            .any(|file| file.path == "a.txt" && file.staged && file.index == 'D')
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn status_keeps_utf8_paths_and_escapes_invalid_ones() {
    // `-z` records are NUL-terminated and carry the path bytes directly.
    let status = parse_status_bytes("? 中文.txt\0".as_bytes(), std::path::PathBuf::from("."));
    assert_eq!(status.files.len(), 1);
    assert_eq!(status.files[0].path, "中文.txt");
    assert_eq!(status.files[0].path_bytes(), "中文.txt".as_bytes());

    let raw = b"? bad-\xff-name\0";
    let status = parse_status_bytes(raw, std::path::PathBuf::from("."));
    assert_eq!(status.files.len(), 1);
    // The UI string is valid UTF-8 and shows the escape, not U+FFFD.
    assert_eq!(status.files[0].path, "\"bad-\\377-name\"");
    assert!(!status.files[0].path.contains('\u{fffd}'));
    // Git operations recover the exact bytes.
    assert_eq!(status.files[0].path_bytes(), b"bad-\xff-name");
}

#[test]
fn porcelain_v2_rename_keeps_both_paths() {
    // `<X><score>` is its own field before the tab-separated paths.
    let status = parse_status(
        "2 R. N... 100644 100644 100644 aaaa bbbb R100 new name.txt\told name.txt\n",
        std::path::PathBuf::from("."),
    );
    assert_eq!(status.files.len(), 1);
    assert_eq!(status.files[0].path, "new name.txt");
    assert_eq!(status.files[0].orig_path.as_deref(), Some("old name.txt"));
}

#[test]
fn porcelain_v2_rename_keeps_both_paths_in_the_raw_status() {
    // In the `-z` form the original path is the next NUL-terminated record.
    let status = parse_status_bytes(
        b"2 R. N... 100644 100644 100644 aaaa bbbb R100 new name.txt\0old name.txt\0",
        std::path::PathBuf::from("."),
    );
    assert_eq!(status.files.len(), 1);
    assert_eq!(status.files[0].path, "new name.txt");
    assert_eq!(status.files[0].orig_path.as_deref(), Some("old name.txt"));
}

#[test]
fn a_workspace_prefix_is_stripped_from_raw_status_paths() {
    let status = parse_status_bytes_with_prefix(
        b"1 .M N... 100644 100644 100644 aaaa bbbb crates/pkg/a.txt\0\
              1 .M N... 100644 100644 100644 aaaa bbbb root.txt\0",
        std::path::PathBuf::from("/repo/crates/pkg"),
        b"crates/pkg/",
    );
    assert_eq!(status.files.len(), 1);
    assert_eq!(status.files[0].path, "a.txt");
}

#[test]
fn arg_batches_keeps_each_batch_within_one_command_line() {
    let paths: Vec<Vec<u8>> = (0..10)
        .map(|index| format!("{index}-{}", "x".repeat(5_000)).into_bytes())
        .collect();
    let batches = arg_batches_bytes(&paths);
    assert!(batches.len() >= 3, "the list must be split");
    assert_eq!(
        batches.iter().map(|batch| batch.len()).sum::<usize>(),
        paths.len(),
        "every path appears exactly once"
    );
    for batch in &batches {
        let total: usize = batch.iter().map(|path| path.len() + 3).sum();
        // A single path may exceed the budget; nothing can split it.
        assert!(total <= ARGV_BATCH_BYTES || batch.len() == 1);
    }
}

#[test]
fn a_long_path_list_stages_and_unstages_in_batches() {
    let Some((dir, repo)) = temp_repo("stage-many") else {
        return;
    };
    let mut paths = Vec::new();
    for index in 0..400 {
        let name = format!("f{index:03}-{}.txt", "x".repeat(50));
        std::fs::write(dir.join(&name), "data\n").unwrap();
        paths.push(name);
    }
    let total: usize = paths.iter().map(|path| path.len() + 3).sum();
    assert!(
        total > ARGV_BATCH_BYTES,
        "the fixture must not fit one command line"
    );
    repo.stage(&paths).unwrap();
    let staged = repo
        .status()
        .unwrap()
        .files
        .iter()
        .filter(|file| file.staged && file.index == 'A')
        .count();
    assert_eq!(staged, paths.len(), "every file must be staged");

    repo.unstage(&paths).unwrap();
    assert!(
        repo.status().unwrap().files.iter().all(|file| !file.staged),
        "every file must be unstaged"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn stage_accepts_a_non_ascii_path_reported_by_status() {
    let Some((dir, repo)) = temp_repo("stage-unicode") else {
        return;
    };
    std::fs::write(dir.join("中文.txt"), "new\n").unwrap();
    let status = repo.status().unwrap();
    let path = status
        .files
        .iter()
        .find(|file| file.path == "中文.txt")
        .map(|file| file.path.clone())
        .expect("status should report the decoded path");
    repo.stage(&[path]).unwrap();
    assert!(
        repo.status()
            .unwrap()
            .files
            .iter()
            .any(|file| file.path == "中文.txt" && file.staged)
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn commit_detail_splits_metadata_message_and_patch() {
    let output = concat!(
        "commit abc1234567890\n",
        "Merge: 1111111 2222222\n",
        "Author:     Test <test@example.com>\n",
        "AuthorDate: Wed Dec 16 23:06:04 2026 +0800\n",
        "Commit:     Test <test@example.com>\n",
        "CommitDate: Wed Dec 16 23:06:04 2026 +0800\n",
        "\n",
        "    subject line\n",
        "\n",
        "    body line\n",
        "\n",
        "diff --git a/a.txt b/a.txt\n",
        "--- a/a.txt\n",
        "+++ b/a.txt\n",
        "@@ -1 +1 @@\n",
        "-one\n",
        "+two\n",
    );
    let detail = parse_commit_detail(output);
    assert_eq!(detail.hash, "abc1234567890");
    assert_eq!(detail.author, "Test <test@example.com>");
    assert_eq!(detail.date, "Wed Dec 16 23:06:04 2026 +0800");
    assert_eq!(detail.message, "subject line\n\nbody line");
    assert!(detail.patch.starts_with("diff --git a/a.txt b/a.txt\n"));

    let empty =
        parse_commit_detail("commit abc\nAuthor: A\nAuthorDate: D\n\n    empty commit\n");
    assert_eq!(empty.message, "empty commit");
    assert!(empty.patch.is_empty());
}

#[test]
fn commit_detail_returns_metadata_and_patch() {
    let Some((dir, repo)) = temp_repo("commit-detail") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("change a\n\nmore detail").unwrap();
    let detail = repo.commit_detail("HEAD").unwrap();
    assert_eq!(detail.author, "Test <test@example.com>");
    assert!(!detail.date.is_empty());
    assert_eq!(detail.message, "change a\n\nmore detail");
    assert!(detail.patch.contains("diff --git a/a.txt b/a.txt"));
    assert!(detail.patch.contains("+two"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn commit_options_and_branch_management() {
    let Some((dir, repo)) = temp_repo("commit-options") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit_with(
        "signed commit",
        CommitOptions {
            sign_off: true,
            ..CommitOptions::default()
        },
    )
    .unwrap();
    let shown = repo.show("HEAD").unwrap();
    assert!(shown.contains("Signed-off-by: Test"));

    // Amend replaces the previous commit rather than adding a new one.
    std::fs::write(dir.join("a.txt"), "three\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit_with(
        "amended",
        CommitOptions {
            amend: true,
            ..CommitOptions::default()
        },
    )
    .unwrap();
    let log = repo.log(5).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].subject, "amended");

    let initial_branch = repo.status().unwrap().branch;
    repo.create_branch("feature").unwrap();
    assert_eq!(repo.status().unwrap().branch, "feature");
    let branches = repo.branches_detailed().unwrap();
    assert!(
        branches
            .iter()
            .any(|branch| branch.name == "feature" && branch.current)
    );
    repo.switch_branch(&initial_branch).unwrap();
    repo.delete_branch("feature", false).unwrap();
    assert!(
        repo.branches()
            .unwrap()
            .iter()
            .all(|name| name != "feature")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn status_lists_untracked_files_inside_directories() {
    let Some((dir, repo)) = temp_repo("nested-untracked") else {
        return;
    };
    std::fs::create_dir_all(dir.join("node_modules")).unwrap();
    std::fs::write(dir.join("node_modules/.hunk"), "x").unwrap();

    let status = repo.status().unwrap();
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "node_modules/.hunk")
    );
    assert!(!status.files.iter().any(|file| file.path.ends_with('/')));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn diff_and_discard() {
    let Some((dir, repo)) = temp_repo("discard") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    let diff = repo.diff("a.txt", false).unwrap();
    assert!(diff.text.contains("+two"));
    repo.discard(&["a.txt".to_string()]).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "one\n"
    );
    std::fs::write(dir.join("new.txt"), "new").unwrap();
    repo.discard(&["new.txt".to_string()]).unwrap();
    assert!(!dir.join("new.txt").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn stage_single_hunk() {
    let Some((dir, repo)) = temp_repo("hunks") else {
        return;
    };
    let original = (1..=20)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    std::fs::write(dir.join("a.txt"), &original).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("base").unwrap();
    let changed = original
        .replace("line 2", "line two")
        .replace("line 18", "line eighteen");
    std::fs::write(dir.join("a.txt"), changed).unwrap();
    let hunks = repo.diff_hunks("a.txt", false).unwrap();
    assert_eq!(hunks.len(), 2);
    repo.stage_hunk(&hunks[0]).unwrap();
    let cached = repo.run(&["diff", "--cached"]).unwrap();
    assert!(cached.contains("+line two"));
    assert!(!cached.contains("+line eighteen"));
    // Unstaging uses a hunk parsed from the staged side, so the patch and
    // the side it applies to stay bound together.
    let staged = repo.diff_hunks("a.txt", true).unwrap();
    assert_eq!(staged.len(), 1);
    repo.stage_hunk(&staged[0]).unwrap();
    let cached = repo.run(&["diff", "--cached"]).unwrap();
    assert!(!cached.contains("+line two"));
    let _ = std::fs::remove_dir_all(dir);
}

/// The inline diff action bar stages with `FileDiff::patch_for_hunk` plus
/// `apply_index_hunk_patch`, and unstaging runs the same patch in reverse.
#[test]
fn a_file_diff_hunk_round_trips_through_the_index() {
    let Some((dir, repo)) = temp_repo("hunk-index") else {
        return;
    };
    let original = (1..=20)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    std::fs::write(dir.join("a.txt"), &original).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("base").unwrap();
    let changed = original
        .replace("line 2", "line two")
        .replace("line 18", "line eighteen");
    std::fs::write(dir.join("a.txt"), changed.clone()).unwrap();

    let diff = FileDiff::build(
        "a.txt",
        "a.txt",
        false,
        Some(original.as_bytes()),
        Some(changed.as_bytes()),
        false,
    );
    assert_eq!(diff.hunks.len(), 2);
    let patch = diff.patch_for_hunk(0).unwrap();

    repo.apply_index_hunk_patch(&patch, false).unwrap();
    let cached = repo.run(&["diff", "--cached"]).unwrap();
    assert!(cached.contains("+line two"));
    assert!(!cached.contains("+line eighteen"));

    repo.apply_index_hunk_patch(&patch, true).unwrap();
    let cached = repo.run(&["diff", "--cached"]).unwrap();
    assert!(!cached.contains("+line two"));
    // The working tree still has the change; only the index moved.
    assert!(
        std::fs::read_to_string(dir.join("a.txt"))
            .unwrap()
            .contains("line two")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn branches_and_log() {
    let Some((dir, repo)) = temp_repo("log") else {
        return;
    };
    let branches = repo.branches().unwrap();
    assert!(!branches.is_empty());
    let log = repo.log(5).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].subject, "initial");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn rejects_unsafe_paths() {
    assert!(check_rel_bytes(b"../x").is_err());
    assert!(check_rel_bytes(b"-rf").is_err());
    assert!(check_rel_bytes(b"/etc/passwd").is_err());
    assert!(check_rel_bytes(b"src/main.rs").is_ok());
    #[cfg(windows)]
    {
        // Drive-absolute paths replace the root in `Path::join`, and a
        // colon also opens an NTFS alternate data stream.
        assert!(check_rel_bytes(b"C:/Windows/win.ini").is_err());
        assert!(check_rel_bytes(b"C:\\Windows\\win.ini").is_err());
        assert!(check_rel_bytes(b"file.txt:stream").is_err());
        // Backslash is a path separator only on Windows.
        assert!(check_rel_bytes(b"a\\..\\b").is_err());
    }
}

#[test]
fn a_path_outside_the_worktree_is_refused() {
    let Some((dir, repo)) = temp_repo("escape") else {
        return;
    };
    let outside = dir
        .parent()
        .map(|parent| parent.join("cob-git-escape-outside.txt"))
        .unwrap();
    std::fs::write(&outside, "outside\n").unwrap();

    // A symlink inside the repository that points at a file outside it
    // must not be readable or writable through the hunk helpers.
    let link = dir.join("escape.txt");
    let linked = {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&outside, &link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &link).is_ok()
        }
    };
    if linked {
        assert!(matches!(
            repo.read_worktree(b"escape.txt"),
            Err(error) if error.message().contains("unsafe git path")
        ));
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&outside);
}

fn numbered(lines: usize) -> String {
    (1..=lines).map(|line| format!("line {line}\n")).collect()
}

#[test]
fn large_diff_survives_initial_load_and_edit() {
    let old = "line\n".repeat(25_001);
    let new = format!("{old}added\n");
    let mut diff = FileDiff::build("a", "a", false, Some(old.as_bytes()), Some(new.as_bytes()), false);
    assert!(!diff.truncated);
    assert_eq!(diff.additions, 1);
    diff.update_working_text(&format!("{new}another\n"));
    assert!(!diff.truncated);
    assert_eq!(diff.additions, 2);
}

#[test]
fn editing_working_text_updates_the_alignment() {
    let mut diff = FileDiff::build(
        "f.txt",
        "f.txt",
        false,
        Some(b"one\n"),
        Some(b"two\n"),
        false,
    );
    assert_eq!(diff.additions, 1);
    assert_eq!(diff.deletions, 1);
    diff.update_working_text("three\n");
    assert_eq!(diff.new_lines, vec!["three".to_string()]);
    assert_eq!(diff.additions, 1);
    assert_eq!(diff.deletions, 1);
    assert!(
        diff.rows
            .iter()
            .any(|row| row.new_text.as_deref() == Some("three"))
    );
    assert_eq!(diff.hunks.len(), 1);
}

#[test]
fn editing_working_text_preserves_the_files_line_endings() {
    // The editor buffer is always LF; that must not downgrade a CRLF file
    // when the diff model is recomputed after an edit.
    let mut diff = FileDiff::build(
        "f.txt",
        "f.txt",
        false,
        Some(b"one\r\n"),
        Some(b"two\r\n"),
        false,
    );
    assert!(diff.new_crlf);
    diff.update_working_text("three\n");
    assert!(diff.new_crlf, "editing must not rewrite CRLF as LF");
    assert!(
        diff.worktree_matches(b"three\r\n"),
        "the stale diff must still match the CRLF file it was loaded from"
    );
    assert!(!diff.worktree_matches(b"three\n"));
}

#[test]
fn worktree_matches_rejects_an_eol_or_bom_only_change() {
    let diff = FileDiff::build(
        "f.txt",
        "f.txt",
        false,
        Some(b"one\n"),
        Some(b"two\n"),
        false,
    );
    assert!(diff.worktree_matches(b"two\n"));
    assert!(!diff.worktree_matches(b"two\r\n"));
    assert!(!diff.worktree_matches(b"\xEF\xBB\xBFtwo\n"));
}

#[test]
fn inserted_content_line_keeps_the_space_on_the_blank_line() {
    let diff = FileDiff::build(
        "f.txt",
        "f.txt",
        false,
        Some(b"A\n\nB\n"),
        Some(b"A\nnew line\n \nB\n"),
        false,
    );
    let added = diff.rows.iter().find(|row| {
        row.kind == DiffRowKind::Added && row.new_text.as_deref() == Some("new line")
    });
    assert!(
        added.is_some(),
        "the content line should be a plain addition"
    );
    let modified = diff.rows.iter().find(|row| {
        row.kind == DiffRowKind::Modified
            && row.old_text.as_deref() == Some("")
            && row.new_text.as_deref() == Some(" ")
    });
    assert!(
        modified.is_some(),
        "the old blank line should pair with the new space line"
    );
    assert!(
        !diff.rows.iter().any(|row| {
            row.kind == DiffRowKind::Modified && row.new_text.as_deref() == Some("new line")
        }),
        "the content line must not be paired with the old blank line"
    );
    assert_eq!(diff.hunks.len(), 1);
}

#[test]
fn whitespace_only_line_edit_keeps_following_lines_aligned() {
    let old = "# cobdeck\n\n> desc\n\nimage\n\n## stack\n";
    let new = "# cobdeck\n \n> desc\n\nimage\n\n## stack\n";
    let diff = FileDiff::build(
        "README.md",
        "README.md",
        false,
        Some(old.as_bytes()),
        Some(new.as_bytes()),
        false,
    );
    assert_eq!(diff.hunks.len(), 1);
    let changed: Vec<_> = diff
        .rows
        .iter()
        .filter(|row| row.kind != DiffRowKind::Context)
        .collect();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].kind, DiffRowKind::Modified);
    assert_eq!(changed[0].old_text.as_deref(), Some(""));
    assert_eq!(changed[0].new_text.as_deref(), Some(" "));
    assert_eq!(changed[0].old_line, Some(2));
    assert_eq!(changed[0].new_line, Some(2));
    // `> desc` and everything below it must stay context, not become a
    // false change caused by shifting lines to find a match.
    assert!(diff.rows.iter().any(|row| {
        row.kind == DiffRowKind::Context && row.old_text.as_deref() == Some("> desc")
    }));
    assert!(diff.rows.iter().all(|row| {
        row.kind == DiffRowKind::Context || row.old_text.as_deref() != Some("> desc")
    }));
}

#[test]
fn side_by_side_diff_shows_two_aligned_hunks() {
    let Some((dir, repo)) = temp_repo("side-by-side") else {
        return;
    };
    let base = numbered(20);
    std::fs::write(dir.join("a.txt"), &base).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("base").unwrap();
    let changed = base
        .replace("line 2\n", "line two\n")
        .replace("line 18\n", "line eighteen\n");
    std::fs::write(dir.join("a.txt"), &changed).unwrap();

    let diff = repo.file_diff("a.txt", None, false).unwrap();
    assert!(!diff.binary);
    assert!(!diff.truncated);
    assert_eq!(diff.old_lines.len(), 20);
    assert_eq!(diff.new_lines.len(), 20);
    assert_eq!(diff.hunks.len(), 2);
    assert_eq!(diff.additions, 2);
    assert_eq!(diff.deletions, 2);
    let modified: Vec<_> = diff
        .rows
        .iter()
        .filter(|row| row.kind == DiffRowKind::Modified)
        .collect();
    assert_eq!(modified.len(), 2);
    assert_eq!(modified[0].old_text.as_deref(), Some("line 2"));
    assert_eq!(modified[0].new_text.as_deref(), Some("line two"));
    assert_eq!(modified[0].old_line, Some(2));
    assert_eq!(modified[0].new_line, Some(2));

    let first = &diff.hunks[0];
    assert_eq!(first.old_start(), 0);
    assert_eq!(first.new_start(), 0);
    assert_eq!(first.old_len(), 5);
    assert_eq!(first.new_len(), 5);
    let second = &diff.hunks[1];
    assert_eq!(second.old_start(), 14);
    assert_eq!(second.new_start(), 14);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn revert_one_worktree_hunk_keeps_the_others() {
    let Some((dir, repo)) = temp_repo("revert-hunk") else {
        return;
    };
    let base = numbered(20);
    std::fs::write(dir.join("a.txt"), &base).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("base").unwrap();
    let changed = base
        .replace("line 2\n", "line two\n")
        .replace("line 18\n", "line eighteen\n");
    std::fs::write(dir.join("a.txt"), &changed).unwrap();

    let diff = repo.file_diff("a.txt", None, false).unwrap();
    assert_eq!(diff.hunks.len(), 2);
    repo.revert_worktree_hunk(&diff, 0).unwrap();

    let after = std::fs::read_to_string(dir.join("a.txt")).unwrap();
    assert!(after.contains("line 2\n"));
    assert!(!after.contains("line two"));
    assert!(after.contains("line eighteen"));
    let status = repo.status().unwrap();
    let file = status
        .files
        .iter()
        .find(|file| file.path == "a.txt")
        .unwrap();
    assert!(file.unstaged);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn revert_one_index_hunk_keeps_the_other_staged() {
    let Some((dir, repo)) = temp_repo("revert-index-hunk") else {
        return;
    };
    let base = numbered(20);
    std::fs::write(dir.join("a.txt"), &base).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("base").unwrap();
    let changed = base
        .replace("line 2\n", "line two\n")
        .replace("line 18\n", "line eighteen\n");
    std::fs::write(dir.join("a.txt"), &changed).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();

    let diff = repo.file_diff("a.txt", None, true).unwrap();
    assert_eq!(diff.hunks.len(), 2);
    assert!(diff.patch_for_hunk(0).unwrap().contains("+line two"));
    repo.revert_index_hunk(&diff, 0).unwrap();

    let cached = repo.run(&["diff", "--cached"]).unwrap();
    assert!(!cached.contains("+line two"));
    assert!(cached.contains("+line eighteen"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn applying_a_hunk_patch_undoes_a_revert() {
    let Some((dir, repo)) = temp_repo("apply-hunk-patch") else {
        return;
    };
    let base = numbered(10);
    std::fs::write(dir.join("a.txt"), &base).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("base").unwrap();
    let changed = base.replace("line 2\n", "line two\n");
    std::fs::write(dir.join("a.txt"), &changed).unwrap();

    // Working tree: revert, then apply the same hunk forward to undo it.
    let diff = repo.file_diff("a.txt", None, false).unwrap();
    let patch = diff.patch_for_hunk(0).unwrap();
    repo.revert_worktree_hunk(&diff, 0).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), base);
    repo.apply_worktree_patch(&patch).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), changed);

    // Index: same round trip against the staged side.
    repo.stage(&["a.txt".to_string()]).unwrap();
    let diff = repo.file_diff("a.txt", None, true).unwrap();
    let patch = diff.patch_for_hunk(0).unwrap();
    repo.revert_index_hunk(&diff, 0).unwrap();
    assert!(
        !repo
            .run(&["diff", "--cached"])
            .unwrap()
            .contains("+line two")
    );
    repo.apply_index_patch(&patch).unwrap();
    assert!(
        repo.run(&["diff", "--cached"])
            .unwrap()
            .contains("+line two")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn stash_diff_shows_tracked_and_untracked_changes() {
    let Some((dir, repo)) = temp_repo("stash-diff") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "one\ntwo changed\n").unwrap();
    std::fs::write(dir.join("fresh.txt"), "fresh\n").unwrap();
    repo.stash("view me", true).unwrap();

    let stashes = repo.stash_list().unwrap();
    assert_eq!(stashes.len(), 1);
    assert!(stashes[0].name.contains("view me"));

    let diff = repo.stash_diff(&stashes[0].commit).unwrap();
    assert!(diff.contains("a.txt"));
    assert!(diff.contains("+two changed"));
    assert!(diff.contains("fresh.txt"));
    assert!(diff.contains("+fresh"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn revert_added_and_deleted_files_by_hunk() {
    let Some((dir, repo)) = temp_repo("revert-file-kinds") else {
        return;
    };
    // Staged new file: reverting its only hunk removes it from the index.
    std::fs::write(dir.join("new.txt"), "hello\nworld\n").unwrap();
    repo.stage(&["new.txt".to_string()]).unwrap();
    let added = repo.file_diff("new.txt", None, true).unwrap();
    assert!(!added.old_exists);
    assert_eq!(added.hunks.len(), 1);
    repo.revert_index_hunk(&added, 0).unwrap();
    assert!(repo.run(&["show", ":new.txt"]).is_err());
    let status = repo.status().unwrap();
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "new.txt" && file.index == '?')
    );

    // Unstaged untracked file: reverting its only hunk deletes the file.
    let untracked = repo.file_diff("new.txt", None, false).unwrap();
    assert_eq!(untracked.hunks.len(), 1);
    repo.revert_worktree_hunk(&untracked, 0).unwrap();
    assert!(!dir.join("new.txt").exists());

    // Staged deletion: reverting the hunk restores the index entry.
    std::fs::remove_file(dir.join("a.txt")).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    let deleted = repo.file_diff("a.txt", None, true).unwrap();
    assert!(!deleted.new_exists);
    assert_eq!(deleted.hunks.len(), 1);
    repo.revert_index_hunk(&deleted, 0).unwrap();
    assert!(repo.run(&["show", ":a.txt"]).is_ok());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn revert_index_hunk_with_uneven_line_counts() {
    let Some((dir, repo)) = temp_repo("uneven-index-hunk") else {
        return;
    };
    let base = "a\nb\nc\nd\ne\nf\ng\nh\n";
    std::fs::write(dir.join("a.txt"), base).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("base").unwrap();

    // Two old lines become three new lines.
    let more = "a\nb1\nb2\nb3\ne\nf\ng\nh\n";
    std::fs::write(dir.join("a.txt"), more).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    let diff = repo.file_diff("a.txt", None, true).unwrap();
    assert_eq!(diff.hunks.len(), 1);
    repo.revert_index_hunk(&diff, 0).unwrap();
    assert_eq!(repo.run(&["show", ":a.txt"]).unwrap(), base);
    assert!(!repo.run(&["diff", "--cached"]).unwrap().contains("b1"));

    // Three old lines become one new line.
    let fewer = "a\nb1\ne\nf\ng\nh\n";
    std::fs::write(dir.join("a.txt"), fewer).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    let diff = repo.file_diff("a.txt", None, true).unwrap();
    repo.revert_index_hunk(&diff, 0).unwrap();
    assert_eq!(repo.run(&["show", ":a.txt"]).unwrap(), base);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn discard_staged_rename_protects_new_source_file() {
    let (dir, repo) = temp_repo("discard-rename").unwrap();
    repo.run(&["mv", "a.txt", "b.txt"]).unwrap();
    let paths = ["b.txt".to_string(), "a.txt".to_string()];
    std::fs::write(dir.join("a.txt"), "independent").unwrap();
    let before = repo.run(&["status", "--porcelain"]).unwrap();
    assert!(repo.discard_staged(&paths).is_err());
    assert_eq!(repo.run(&["status", "--porcelain"]).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "independent"
    );
    std::fs::remove_file(dir.join("a.txt")).unwrap();
    repo.discard_staged(&paths).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
    assert!(repo.status().unwrap().files.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn discard_staged_removes_index_and_worktree_changes() {
    let Some((dir, repo)) = temp_repo("discard-staged") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.discard_staged(&["a.txt".to_string()]).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
    let status = repo.status().unwrap();
    assert!(status.files.iter().all(|file| file.path != "a.txt"));

    std::fs::write(dir.join("new.txt"), "new\n").unwrap();
    repo.stage(&["new.txt".to_string()]).unwrap();
    repo.discard_staged(&["new.txt".to_string()]).unwrap();
    assert!(!dir.join("new.txt").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn crlf_worktree_diff_and_revert_preserves_line_endings() {
    let Some((dir, repo)) = temp_repo("crlf") else {
        return;
    };
    let base = "one\r\ntwo\r\nthree\r\n";
    std::fs::write(dir.join("a.txt"), base).unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("crlf").unwrap();
    let changed = "one\r\ntwo changed\r\nthree\r\n";
    std::fs::write(dir.join("a.txt"), changed).unwrap();

    let diff = repo.file_diff("a.txt", None, false).unwrap();
    assert!(!diff.binary);
    assert_eq!(diff.hunks.len(), 1);
    assert_eq!(diff.additions, 1);
    assert_eq!(diff.deletions, 1);
    assert_eq!(diff.rows[0].new_text.as_deref(), Some("one"));
    repo.revert_worktree_hunk(&diff, 0).unwrap();
    let bytes = std::fs::read(dir.join("a.txt")).unwrap();
    assert_eq!(bytes, base.as_bytes());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn refuses_stale_worktree_revert() {
    let Some((dir, repo)) = temp_repo("stale") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    let diff = repo.file_diff("a.txt", None, false).unwrap();
    std::fs::write(dir.join("a.txt"), "three\n").unwrap();
    assert!(repo.revert_worktree_hunk(&diff, 0).is_err());
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "three\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn binary_files_are_marked_not_aligned() {
    let Some((dir, repo)) = temp_repo("binary") else {
        return;
    };
    std::fs::write(dir.join("a.bin"), [0u8, 1, 2, 3]).unwrap();
    repo.stage(&["a.bin".to_string()]).unwrap();
    let diff = repo.file_diff("a.bin", None, true).unwrap();
    assert!(diff.binary);
    assert!(diff.hunks.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn parsed_hunks_are_bound_to_their_path_and_side() {
    let text = "@@ -1,3 +1,3 @@\n line one\n-line two\n+line two changed\n line three\n";
    let hunks = parse_hunks("dir/a.txt", true, text);
    assert_eq!(hunks.len(), 1);
    let hunk = &hunks[0];
    assert_eq!(hunk.path(), "dir/a.txt");
    assert!(hunk.staged());
    assert_eq!(hunk.old_start(), 1);
    assert_eq!(hunk.old_lines(), 3);

    // The patch always names the path the hunk was parsed for.
    let patch = hunk.patch();
    assert!(patch.starts_with("diff --git a/dir/a.txt b/dir/a.txt\n"));
    assert!(patch.contains("@@ -1,3 +1,3 @@"));
}

#[test]
fn a_patch_keeps_the_missing_final_newline_markers() {
    let diff = FileDiff::build("a.txt", "a.txt", false, Some(b"one"), Some(b"two"), false);
    let patch = diff.patch_for_hunk(0).unwrap();
    assert!(
        patch.contains("-one\n\\ No newline at end of file\n"),
        "{patch}"
    );
    assert!(
        patch.contains("+two\n\\ No newline at end of file\n"),
        "{patch}"
    );
}

#[test]
fn a_file_comparison_keeps_the_selected_left_and_right_order() {
    let diff = FileDiff::compare(
        "right.txt",
        "left.txt",
        Some(b"left\n"),
        Some(b"right\n"),
        false,
    );
    assert!(diff.is_comparison);
    assert_eq!(diff.old_path, "left.txt");
    assert_eq!(diff.path, "right.txt");
    assert_eq!(diff.old_lines, vec!["left"]);
    assert_eq!(diff.new_lines, vec!["right"]);
    assert_eq!(diff.hunks.len(), 1);
}

#[test]
fn a_crlf_patch_keeps_carriage_returns() {
    let diff = FileDiff::build(
        "a.txt",
        "a.txt",
        false,
        Some(b"one\r\nold\r\n"),
        Some(b"one\r\nnew\r\n"),
        false,
    );
    let patch = diff.patch_for_hunk(0).unwrap();
    assert!(patch.contains(" one\r\n"), "{patch}");
    assert!(patch.contains("-old\r\n"), "{patch}");
    assert!(patch.contains("+new\r\n"), "{patch}");
}

#[test]
fn patch_headers_quote_paths_git_would_misparse() {
    let diff = FileDiff::build(
        "a\"b.txt",
        "a\"b.txt",
        false,
        Some(b"one\n"),
        Some(b"two\n"),
        false,
    );
    let patch = diff.patch_for_hunk(0).unwrap();
    assert!(
        patch.starts_with("diff --git \"a/a\\\"b.txt\" \"b/a\\\"b.txt\"\n"),
        "{patch}"
    );
    assert!(patch.contains("--- \"a/a\\\"b.txt\"\n"), "{patch}");
}

#[test]
fn a_stash_is_applied_by_commit_after_its_position_shifts() {
    let Some((dir, repo)) = temp_repo("stash-shift") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "one\nfirst\n").unwrap();
    repo.stash("first", false).unwrap();
    let first = repo.stash_list().unwrap()[0].commit.clone();
    std::fs::write(dir.join("a.txt"), "one\nsecond\n").unwrap();
    repo.stash("second", false).unwrap();

    // The first entry is now stash@{1}; applying its old position would
    // apply "second" instead.
    repo.stash_apply(&first, false).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "one\nfirst\n"
    );

    repo.stash_drop(&first).unwrap();
    let remaining = repo.stash_list().unwrap();
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].name.contains("second"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unstage_works_before_the_first_commit() {
    let Some((dir, repo)) = temp_repo_unborn("unstage-unborn") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.unstage(&["a.txt".to_string()]).unwrap();
    let status = repo.status().unwrap();
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "a.txt" && file.unstaged && !file.staged),
        "the file should be untracked again"
    );
    assert!(dir.join("a.txt").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn discard_staged_works_before_the_first_commit() {
    let Some((dir, repo)) = temp_repo_unborn("discard-unborn") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.discard_staged(&["a.txt".to_string()]).unwrap();
    assert!(!dir.join("a.txt").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn git_editor_is_pinned_so_a_command_never_opens_one() {
    let Some((dir, repo)) = temp_repo("editor-env") else {
        return;
    };
    let editor = repo.run(&["var", "GIT_EDITOR"]).unwrap();
    assert_eq!(editor.trim(), "true");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_hung_command_is_killed_at_its_deadline() {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("ping");
        command.args(["-n", "30", "127.0.0.1"]);
        command
    } else {
        let mut command = Command::new("sleep");
        command.arg("30");
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().unwrap();
    let started = Instant::now();
    let result = wait_with_timeout(child, None, Duration::from_millis(200));
    assert!(result.is_err());
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_subdirectory_workspace_keeps_paths_relative_to_the_workspace() {
    let dir = std::env::temp_dir().join(format!(
        "cob-git-subdir-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("crates/pkg")).unwrap();
    let run = |args: &[&str]| {
        git_command()
            .arg("-C")
            .arg(&dir)
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
    };
    run(&["init"])
        .or_else(|| run(&["init", "-b", "main"]))
        .unwrap();
    run(&["config", "user.email", "test@example.com"]).unwrap();
    run(&["config", "user.name", "Test"]).unwrap();
    run(&["config", "core.autocrlf", "false"]).unwrap();
    // The setting that used to make status report repository-root paths.
    run(&["config", "status.relativePaths", "false"]).unwrap();
    std::fs::write(dir.join("crates/pkg/a.txt"), "one\n").unwrap();
    std::fs::write(dir.join("root.txt"), "root\n").unwrap();
    run(&["add", "-A"]).unwrap();
    run(&["commit", "-m", "initial"]).unwrap();
    std::fs::write(dir.join("crates/pkg/a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(dir.join("root.txt"), "root changed\n").unwrap();

    let repo = GitRepo::new(dir.join("crates/pkg")).unwrap();
    let status = repo.status().unwrap();
    let paths: Vec<&str> = status.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, vec!["a.txt"]);
    let diff = repo.file_diff("a.txt", None, false).unwrap();
    assert_eq!(diff.new_lines, vec!["one".to_string(), "two".to_string()]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_in_progress_revert_is_detected() {
    let Some((dir, repo)) = temp_repo("revert-head") else {
        return;
    };
    std::fs::write(dir.join(".git/REVERT_HEAD"), "0".repeat(40)).unwrap();
    assert_eq!(repo.operation(), GitOperation::Revert);
    assert_eq!(repo.operation().label(), "revert");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_in_progress_merge_and_cherry_pick_are_detected() {
    let Some((dir, repo)) = temp_repo("merge-head") else {
        return;
    };
    std::fs::write(dir.join(".git/MERGE_HEAD"), "0".repeat(40)).unwrap();
    assert_eq!(repo.operation(), GitOperation::Merge);
    assert_eq!(repo.operation().label(), "merge");
    // `status` carries the operation into the SCM view model, not just the
    // standalone probe.
    assert_eq!(repo.status().unwrap().operation, GitOperation::Merge);

    std::fs::remove_file(dir.join(".git/MERGE_HEAD")).unwrap();
    std::fs::write(dir.join(".git/CHERRY_PICK_HEAD"), "0".repeat(40)).unwrap();
    assert_eq!(repo.operation(), GitOperation::CherryPick);
    assert_eq!(repo.operation().label(), "cherry-pick");
    assert!(repo.operation().is_active());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_in_progress_rebase_is_detected_in_both_backends() {
    let Some((dir, repo)) = temp_repo("rebase-head") else {
        return;
    };
    // The merge backend (interactive rebase, the modern default).
    std::fs::create_dir_all(dir.join(".git/rebase-merge")).unwrap();
    assert_eq!(repo.operation(), GitOperation::Rebase);
    assert_eq!(repo.operation().label(), "rebase");
    assert_eq!(repo.status().unwrap().operation, GitOperation::Rebase);

    // The apply backend (`git rebase --apply`, `git am`).
    std::fs::remove_dir_all(dir.join(".git/rebase-merge")).unwrap();
    std::fs::create_dir_all(dir.join(".git/rebase-apply")).unwrap();
    assert_eq!(repo.operation(), GitOperation::Rebase);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_conflicted_merge_reports_the_merge_operation() {
    let Some((dir, repo)) = temp_repo("merge-conflict") else {
        return;
    };
    let run = |args: &[&str]| {
        git_command()
            .arg("-C")
            .arg(&dir)
            .args(args)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    };
    let branch = git_command()
        .arg("-C")
        .arg(&dir)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    assert!(!branch.is_empty(), "cannot read the initial branch name");
    assert!(run(&["branch", "side"]));
    std::fs::write(dir.join("a.txt"), "from the main branch\n").unwrap();
    assert!(run(&["commit", "-am", "main edit"]));
    assert!(run(&["checkout", "side"]));
    std::fs::write(dir.join("a.txt"), "from the side branch\n").unwrap();
    assert!(run(&["commit", "-am", "side edit"]));

    // A real conflicting merge leaves MERGE_HEAD behind, exactly as the
    // SCM "Continue" action expects to find it.
    assert!(!run(&["merge", &branch]), "the merge must conflict");
    assert_eq!(repo.operation(), GitOperation::Merge);
    let status = repo.status().unwrap();
    assert_eq!(status.operation, GitOperation::Merge);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn reverting_a_stale_index_hunk_is_refused() {
    let Some((dir, repo)) = temp_repo("stale-index") else {
        return;
    };
    std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    let diff = repo.file_diff("a.txt", None, true).unwrap();
    // Stage a second edit after the diff was loaded.
    std::fs::write(dir.join("a.txt"), "one\nthree\n").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    let error = repo.revert_index_hunk(&diff, 0).unwrap_err();
    assert!(
        error.message().contains("staged content changed"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn diff_hunk_operations_require_an_existing_hunk() {
    let diff = FileDiff::build(
        "a.txt",
        "a.txt",
        false,
        Some(b"one\n"),
        Some(b"two\n"),
        false,
    );
    assert!(diff.reverted_worktree_bytes(9).is_err());
    assert!(diff.patch_for_hunk(9).is_err());
}

#[test]
fn branches_carry_ahead_and_behind_from_the_track_string() {
    let branches = parse_branches_detailed(
        "main\torigin/main\t[ahead 1, behind 2]\t*\n\
             feature\torigin/feature\t\t\n\
             local\t\t[gone]\t\n\
             tracking\torigin/tracking\t[ahead 5]\t\n\
             behind\torigin/behind\t[behind 3]\t",
    );
    assert_eq!(branches.len(), 5);

    assert_eq!(branches[0].name, "main");
    assert!(branches[0].current);
    assert_eq!(branches[0].upstream.as_deref(), Some("origin/main"));
    assert_eq!((branches[0].ahead, branches[0].behind), (1, 2));

    assert!(!branches[1].current);
    assert_eq!(branches[1].upstream.as_deref(), Some("origin/feature"));
    assert_eq!((branches[1].ahead, branches[1].behind), (0, 0));

    // A gone upstream stays a branch but is neither ahead nor behind.
    assert_eq!(branches[2].upstream, None);
    assert_eq!((branches[2].ahead, branches[2].behind), (0, 0));

    assert_eq!((branches[3].ahead, branches[3].behind), (5, 0));
    assert_eq!((branches[4].ahead, branches[4].behind), (0, 3));

    // A malformed count must not panic or leak into the other side.
    assert_eq!(parse_track("[ahead two, behind 4]"), (0, 4));
    assert_eq!(parse_track(""), (0, 0));
}

#[test]
fn a_hunk_patch_handles_crlf_and_a_missing_final_newline() {
    let Some((dir, repo)) = temp_repo("patch-line-endings") else {
        return;
    };
    // The committed side and the edited side both end without a newline
    // and use CRLF, the combination `git apply` is strict about.
    std::fs::write(dir.join("a.txt"), b"one\r\ntwo").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();
    repo.commit("base").unwrap();
    std::fs::write(dir.join("a.txt"), b"one\r\nTWO").unwrap();
    repo.stage(&["a.txt".to_string()]).unwrap();

    let diff = repo.file_diff("a.txt", None, true).unwrap();
    let patch = diff.patch_for_hunk(0).unwrap();
    assert!(patch.contains("\\ No newline at end of file"), "{patch}");
    // A terminated line keeps its CRLF; the unterminated last line carries
    // no CR at all, because the CR is part of the newline it lacks.
    assert!(patch.contains(" one\r\n"), "context lost CRLF: {patch}");
    assert!(
        patch.contains("+TWO\n"),
        "the last line gained a CR: {patch}"
    );

    // Reverting the staged hunk runs `git apply --cached --reverse`; the
    // marker and the CRLF endings must satisfy it.
    repo.revert_index_hunk(&diff, 0).unwrap();
    assert_eq!(repo.run(&["show", ":a.txt"]).unwrap(), "one\r\ntwo");

    // Applying the same patch forward restores the staged change.
    repo.apply_index_patch(&patch).unwrap();
    assert!(repo.run(&["show", ":a.txt"]).unwrap().contains("TWO"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_unknown_revision_is_classified_from_the_failure() {
    let Some((dir, repo)) = temp_repo("unknown-revision") else {
        return;
    };
    let error = repo.show("deadbeef").unwrap_err();
    assert_eq!(error.kind(), GitErrorKind::UnknownRevision, "{error}");
    assert_eq!(error.to_string(), error.message());

    // A path absent from a known tree stays a missing side, not an
    // unknown revision.
    assert!(matches!(
        repo.read_blob(None, b"missing.txt"),
        Ok(RawSide::Missing)
    ));
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_permission_denied_blob_read_is_not_reported_as_missing() {
    use std::os::unix::fs::PermissionsExt;
    let Some((dir, repo)) = temp_repo("permission") else {
        return;
    };
    let path = dir.join("secret.txt");
    std::fs::write(&path, b"secret\n").unwrap();
    repo.stage(&["secret.txt".to_string()]).unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o000);
    std::fs::set_permissions(&path, permissions).unwrap();

    // Root can read anything; the permission failure cannot be produced.
    if std::fs::File::open(&path).is_ok() {
        let _ = std::fs::remove_dir_all(dir);
        return;
    }

    let error = repo.read_worktree(b"secret.txt").unwrap_err();
    assert_eq!(error.kind(), GitErrorKind::PermissionDenied, "{error}");
    // A permission failure must surface through the diff path instead of
    // turning into "the file is absent".
    let error = repo.file_diff("secret.txt", None, false).unwrap_err();
    assert_eq!(error.kind(), GitErrorKind::PermissionDenied, "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_new_executable_file_gets_its_real_mode() {
    let Some((dir, repo)) = temp_repo("exec-mode") else {
        return;
    };
    std::fs::write(dir.join("tool.sh"), b"#!/bin/sh\necho hi\n").unwrap();
    // `update-index --chmod=+x` sets the index bit explicitly, so this
    // works on Windows too (core.filemode is not involved).
    assert!(repo.run(&["add", "tool.sh"]).is_ok());
    assert!(repo.run(&["update-index", "--chmod=+x", "tool.sh"]).is_ok());

    let diff = repo.file_diff("tool.sh", None, true).unwrap();
    assert!(!diff.old_exists);
    assert_eq!(diff.new_mode, Some(0o100755));
    let patch = diff.patch_for_hunk(0).unwrap();
    assert!(patch.contains("new file mode 100755"), "{patch}");

    // `git apply` accepts the emitted header and removes the new entry.
    repo.revert_index_hunk(&diff, 0).unwrap();
    assert!(repo.run(&["diff", "--cached", "--quiet"]).is_ok());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_mode_change_is_carried_into_the_patch() {
    let Some((dir, repo)) = temp_repo("mode-change") else {
        return;
    };
    std::fs::write(dir.join("tool.sh"), b"one\n").unwrap();
    assert!(repo.run(&["add", "tool.sh"]).is_ok());
    assert!(repo.run(&["update-index", "--chmod=+x", "tool.sh"]).is_ok());
    repo.commit("executable").unwrap();

    std::fs::write(dir.join("tool.sh"), b"two\n").unwrap();
    assert!(repo.run(&["add", "tool.sh"]).is_ok());
    assert!(repo.run(&["update-index", "--chmod=-x", "tool.sh"]).is_ok());

    let diff = repo.file_diff("tool.sh", None, true).unwrap();
    assert_eq!(diff.old_mode, Some(0o100755));
    assert_eq!(diff.new_mode, Some(0o100644));
    let patch = diff.patch_for_hunk(0).unwrap();
    assert!(
        patch.contains("old mode 100755\nnew mode 100644"),
        "{patch}"
    );

    // Reverse-applying must undo both the content and the mode change.
    repo.revert_index_hunk(&diff, 0).unwrap();
    assert!(repo.run(&["diff", "--cached", "--quiet"]).is_ok());
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_non_utf8_path_is_staged_and_read_back_exactly() {
    use std::os::unix::ffi::OsStrExt;
    let Some((dir, repo)) = temp_repo("raw-path") else {
        return;
    };
    let name: &[u8] = b"bad-\xff-name";
    let path = dir.join(std::ffi::OsStr::from_bytes(name));
    std::fs::write(&path, b"hello\n").unwrap();

    let status = repo.status().unwrap();
    let file = status
        .files
        .iter()
        .find(|file| file.path_bytes().as_slice() == name)
        .unwrap_or_else(|| {
            panic!(
                "status lost the raw path; saw {:?}",
                status
                    .files
                    .iter()
                    .map(|file| &file.path)
                    .collect::<Vec<_>>()
            )
        });
    assert!(!file.path.contains('\u{fffd}'));

    // The public String API decodes the escaped form back to the exact
    // bytes, so staging works without an app-layer change.
    repo.stage(std::slice::from_ref(&file.path)).unwrap();
    let status = repo.status().unwrap();
    let staged = status
        .files
        .iter()
        .find(|file| file.path_bytes().as_slice() == name)
        .expect("the staged entry must keep its raw path");
    assert!(staged.staged);

    // Reading the index side of the diff also uses the exact bytes.
    let diff = repo.file_diff(&file.path, None, true).unwrap();
    assert!(!diff.binary);
    assert_eq!(diff.new_lines, vec!["hello".to_string()]);
    let _ = std::fs::remove_dir_all(dir);
}
