//! Scheduling after role and capability checks. Use the wire constants but
//! specify the expected policies independently of the production classifier.
use super::{Connection, config, request_err};
use crate::jobs::{CancelPolicy, JobKind, PendingJob, PendingJobs};
use cob_server_protocol as rpc;
use serde_json::json;
use std::{collections::HashSet, sync::mpsc};

#[test]
fn background_jobs_keep_their_cancellation_and_response_policies() {
    use CancelPolicy::{BeforeExecution, Cooperative, Immediate};
    use JobKind::{AgentDiscovery, GitQuery, GitWrite, Search};

    let cases: &[(&[&str], JobKind, CancelPolicy, bool)] = &[
        (
            &[
                rpc::METHOD_GIT_STATUS,
                rpc::METHOD_GIT_DIFF,
                rpc::METHOD_GIT_LOG,
                rpc::METHOD_GIT_SHOW,
                rpc::METHOD_GIT_BRANCHES,
                rpc::METHOD_GIT_REPOSITORY,
                rpc::METHOD_GIT_STASH_SHOW,
            ],
            GitQuery,
            Immediate,
            true,
        ),
        (
            &[
                rpc::METHOD_GIT_STAGE,
                rpc::METHOD_GIT_UNSTAGE,
                rpc::METHOD_GIT_DISCARD,
                rpc::METHOD_GIT_MERGE,
                rpc::METHOD_GIT_REBASE,
                rpc::METHOD_GIT_CHERRY_PICK,
                rpc::METHOD_GIT_REVERT,
                rpc::METHOD_GIT_COMMIT,
                rpc::METHOD_GIT_PUSH,
                rpc::METHOD_GIT_WORKTREE_CREATE,
                rpc::METHOD_GIT_BRANCH_CREATE,
                rpc::METHOD_GIT_BRANCH_SWITCH,
                rpc::METHOD_GIT_BRANCH_DELETE,
                rpc::METHOD_GIT_ACTION,
            ],
            GitWrite,
            BeforeExecution,
            false,
        ),
        (
            &[rpc::METHOD_FILES_SEARCH, rpc::METHOD_FILES_FIND],
            Search,
            Cooperative,
            false,
        ),
        (
            &[rpc::METHOD_AGENT_DISCOVER],
            AgentDiscovery,
            Immediate,
            false,
        ),
    ];
    let mut seen = HashSet::new();
    for &(methods, expected, cancel, framed) in cases {
        for &method in methods {
            assert!(seen.insert(method), "duplicate method {method}");
            let job =
                JobKind::for_method(method).unwrap_or_else(|| panic!("no worker for {method}"));
            assert_eq!(job, expected, "{method}");
            assert_eq!(job.cancel_policy(), cancel, "{method}");
            assert_eq!(job.uses_git_frames(), framed, "{method}");
        }
    }
}

#[test]
fn connection_and_core_calls_stay_off_background_queues() {
    // The role-specific requests are intercepted before ordinary dispatch.
    // Push status must remain available while the write queue is busy.
    let methods = [
        rpc::CAPABILITY_HEALTH,
        rpc::CAPABILITY_ECHO,
        rpc::METHOD_UPGRADE_WHEN_IDLE,
        rpc::METHOD_HOST_INFO,
        rpc::METHOD_HOST_LIST_DIRS,
        rpc::METHOD_HOST_CANONICAL_DIR,
        rpc::METHOD_HOST_STATUS,
        rpc::METHOD_HOST_STOP,
        rpc::METHOD_SERVICE_BIND,
        rpc::METHOD_SERVICE_STOP,
        rpc::METHOD_WORKSPACE_OPEN,
        rpc::METHOD_WORKSPACE_LIST,
        rpc::METHOD_WORKSPACE_CLOSE,
        rpc::METHOD_TREE_ATTACH,
        rpc::METHOD_TREE_UPDATE,
        rpc::METHOD_TREE_RENAME,
        rpc::METHOD_TREE_DELETE,
        rpc::METHOD_TREE_DETACH,
        rpc::METHOD_TREE_RETENTION,
        rpc::METHOD_FILES_LIST,
        rpc::METHOD_FILES_STAT,
        rpc::METHOD_FILES_READ,
        rpc::METHOD_FILES_READ_BYTES,
        rpc::METHOD_FILES_OPEN_PARENT,
        rpc::METHOD_FILES_WRITE,
        rpc::METHOD_FILES_CREATE,
        rpc::METHOD_FILES_RENAME,
        rpc::METHOD_FILES_COPY,
        rpc::METHOD_FILES_DELETE,
        rpc::METHOD_FILES_RESTORE_TRASH,
        rpc::METHOD_FILES_UPLOAD_BEGIN,
        rpc::METHOD_FILES_UPLOAD_CHUNK,
        rpc::METHOD_FILES_UPLOAD_STATUS,
        rpc::METHOD_FILES_UPLOAD_FINISH,
        rpc::METHOD_FILES_UPLOAD_CANCEL,
        rpc::METHOD_FILES_DOWNLOAD_BEGIN,
        rpc::METHOD_FILES_DOWNLOAD_CHUNK,
        rpc::METHOD_FILES_DOWNLOAD_STATUS,
        rpc::METHOD_FILES_DOWNLOAD_FINISH,
        rpc::METHOD_FILES_DOWNLOAD_CANCEL,
        rpc::METHOD_GIT_PUSH_STATUS,
        rpc::METHOD_EVENTS_SUBSCRIBE,
        rpc::METHOD_EVENTS_UNSUBSCRIBE,
        rpc::METHOD_EVENTS_SINCE,
        rpc::METHOD_SESSION_CREATE,
        rpc::METHOD_SESSION_LIST,
        rpc::METHOD_SESSION_ATTACH,
        rpc::METHOD_SESSION_DETACH,
        rpc::METHOD_SESSION_CLOSE,
        rpc::METHOD_SESSION_INPUT,
        rpc::METHOD_SESSION_RESIZE,
        rpc::METHOD_SESSION_ACK,
        rpc::METHOD_SESSION_SET_PALETTE,
        rpc::METHOD_TERMINAL_SNAPSHOT,
        rpc::METHOD_TERMINAL_VIEW,
        rpc::METHOD_AGENT_LIST,
        rpc::METHOD_AGENT_SNAPSHOT,
        rpc::METHOD_AGENT_RESPOND,
        rpc::METHOD_AGENT_SEEN,
        rpc::METHOD_CHAT,
    ];
    for method in methods {
        assert_eq!(JobKind::for_method(method), None, "{method}");
    }
}

#[test]
fn unrecognized_methods_never_start_workers_or_enqueue_writes() {
    let mut connection = Connection::new(config());
    for method in [
        "git.unknown",
        "git.push.more",
        "agent.discover.extra",
        "files.Find",
        "",
    ] {
        assert_eq!(JobKind::for_method(method), None);
        let error = request_err(&mut connection, 42, method, json!({}));
        assert_eq!(error.code, rpc::ErrorCode::UnknownMethod, "{method}");
        assert!(connection.pending.is_empty());
    }
}

#[test]
fn completed_diff_job_preserves_the_end_of_an_oversized_patch() {
    let mut jobs = PendingJobs::default();
    let (tx, receiver) = mpsc::channel();
    jobs.push(PendingJob {
        id: 31,
        kind: JobKind::for_method(rpc::METHOD_GIT_DIFF).unwrap(),
        receiver,
    });
    let patch = format!("{}最后一行\n", "+文\n".repeat(rpc::MAX_FRAME_BYTES / 5 + 1));
    tx.send(Ok(json!({"patch": patch}))).unwrap();
    let mut out = Vec::new();
    jobs.drain_ready(&mut out).unwrap();
    assert!(jobs.is_empty());
    let mut result = String::new();
    let mut count = 0;
    let mut last = false;
    for line in out
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        assert!(!last, "extra response after the final part");
        assert!(line.len() <= rpc::MAX_FRAME_BYTES);
        let rpc::ServerMessage::Response {
            id: 31,
            result: Some(value),
            error: None,
        } = rpc::decode(line).unwrap()
        else {
            panic!("unexpected diff response")
        };
        result.push_str(value["_cob_git_part"].as_str().unwrap());
        last = value["last"].as_bool().unwrap();
        count += 1;
    }
    assert!(count > 1 && last);
    let value: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(value["patch"].as_str().unwrap().len(), patch.len());
    assert!(value["patch"] == patch);
}
