---
title: 'Fix shared SSH pane probes and channel starvation'
type: bugfix
ticket: ''
created: '2026-12-14'
status: built
baseline_revision: '801eab62e08919801da35e2a969249e08f21bff3'
route: full
route_source: auto
risk: high
review: 'quick'
review_source: 'pinned'
lenses_ran: [quick]
review_loop_iteration: 0
context:
  - docs/SSH-CONNECTION-REUSE.md
  - docs/CODE-REVIEW-2026-12-14-SSH-RECONNECT.md
  - docs/ARCHITECTURE.md
  - docs/AGENT-STATUS.md
  - docs/LIMITATIONS.md
---

<frozen-after-approval reason="human-owned intent - do not modify unless human renegotiates">

## Intent

**Problem:** The shared SSH transport introduced in `e904c22` lets every pane reuse one `SshControl`, but process probes still walk up to the connection's sshd tree and therefore mix agents, running-process counts, and cwd across panes. Its six-channel semaphore can also be fully retained by shells and SFTP, permanently starving probes, Git, and search.

**Approach:** Give every shared-connection shell a private remote PID anchor and probe only that shell subtree, failing closed when no valid anchor exists. Replace the single channel semaphore with a bounded total budget plus separate shell and SFTP caps that always leave control-channel capacity, and bound every permit wait with an error instead of allowing indefinite UI stalls.

## Boundaries & Constraints

**Always:** Preserve byte ordering and channel draining; strip anchor-marker bytes before terminal rendering; keep permits alive exactly as long as their channels; release partial acquisitions on error/timeout; keep one-pane connections working; report explicit budget errors rather than guessing another pane.

**Never:** Do not implement P0-3 reconnect state management, P1 logging/queue cleanup, or P2 cleanup. Do not guess a shared pane from sshd siblings, change local-pane probing, add a per-pane SSH transport, or carry unrelated Cargo version changes.

## I/O & Edge-Case Matrix

| ID | Scenario | Input / State | Expected Output / Behavior | Error Handling |
|---|---|---|---|---|
| REQ-PROBE-01 | Two anchored panes | One connection, anchors A/B, different agents below each | Each anchor returns only its own agent, count, and shell cwd | No cross-pane fallback |
| REQ-PROBE-02 | Missing anchor | Legacy/fallback shell or anchor PID absent/non-shell | Probe reports `Unavailable` so existing UI state is retained | No sshd-root heuristic |
| REQ-CHANNEL-01 | Control capacity reserved | 6 shells + 1 SFTP + control request | Control exec still acquires and completes within its timeout | Shell/SFTP caps cannot consume its slots |
| REQ-CHANNEL-02 | Budget exhausted | 7th shell or all total permits occupied | Caller receives a readable channel-budget timeout | No indefinite semaphore wait |
| INV-MARKER-01 | Anchored shell startup | Server emits marker around the shell PID | PID is captured and marker is absent from terminal bytes | Fall back to unanchored shell; probe unavailable |

</frozen-after-approval>

## Code Map

- `crates/cob-ssh/Cargo.toml` - add the existing workspace `uuid` dependency for unguessable anchor markers.
- `crates/cob-ssh/src/lib.rs:301` - `SshSession`/`ShellAnchor`, anchored shell startup, channel categories/leases, bounded acquisition, SFTP cache lifetime.
- `crates/cob-agent/src/process.rs:184` - reuse `identify_agent`, `descendant_pids`, `foreground_interactive_shell`, and `legacy_interactive_shell`; add anchored observation without `probe_root`.
- `crates/cob-agent/src/lib.rs:28` - export anchored parser APIs.
- `apps/desktop/src/terminal_pane.rs:212` - carry `SshSession.anchor` through initial sessions and restarts; watcher requires an anchor and stops after shell exit.
- `crates/cob-ssh/tests/ssh_e2e.rs:23` - extend the in-process SSH server to assign distinct shell PIDs and return a two-pane synthetic process tree.
- `crates/cob-ssh/tests/csh_wrapper_e2e.rs:141` and `tests/remote_probe_e2e.rs:65` - update opt-in tests to use the session anchor.
- `docs/ARCHITECTURE.md:158,174-176`, `docs/AGENT-STATUS.md:195`, `docs/LIMITATIONS.md:9,14`, and the review document - remove the obsolete sshd-sibling/single-shell assumptions and mark P0-1/P0-2 resolved after verification.

## Tasks & Acceptance

**Execution:**

- [x] `crates/cob-ssh/Cargo.toml`, `crates/cob-ssh/src/lib.rs` - add `ShellAnchor`; launch shared shells through a marker-producing exec wrapper with safe `request_shell` fallback; add total=10, shell=6, SFTP=1 channel leases with deadline-based acquisition and lifetime ownership.
- [x] `crates/cob-agent/src/process.rs`, `crates/cob-agent/src/lib.rs` - add anchored agent/process observation and cwd selection; validate anchor existence and shell identity; expose safe anchored entry points.
- [x] `apps/desktop/src/terminal_pane.rs` - propagate anchors into each pane watcher; return immediately without one; stop probing after session exit; never call unanchored shared probes.
- [x] `crates/cob-ssh/tests/ssh_e2e.rs`, `crates/cob-ssh/tests/csh_wrapper_e2e.rs`, `crates/cob-ssh/tests/remote_probe_e2e.rs` - cover distinct anchors, two-agent isolation, cwd/count isolation, missing anchors, channel reservation, and acquisition timeout.
- [x] `docs/ARCHITECTURE.md`, `docs/AGENT-STATUS.md`, `docs/LIMITATIONS.md`, `docs/CODE-REVIEW-2026-12-14-SSH-RECONNECT.md` - document the anchored model and split budget, then mark the two resolved findings.

**Acceptance Criteria:**

- REQ-PROBE-01: WHEN two panes share one SSH connection and run different agents, the system shall attribute each agent, process count, and cwd only from that pane's anchor subtree.
- REQ-PROBE-02: WHEN a pane has no valid shell anchor or the anchored PID is no longer a shell, the system shall report the probe as unavailable without changing the prior badge.
- REQ-CHANNEL-01: WHEN six shells and one SFTP subsystem are open, the system shall still admit a control exec within the configured acquisition deadline.
- REQ-CHANNEL-02: WHEN shell capacity or the total channel budget is exhausted, the system shall return a readable timeout error and shall not queue the operation indefinitely.
- INV-MARKER-01: WHEN an anchored shell is opened, the system shall capture its PID while keeping all anchor-marker bytes out of the terminal stream and preserving any surrounding shell output.

## Design Notes

The shell wrapper prints `RS + random-token + PID + US`, then `exec`s `${SHELL:-/bin/sh} -l`; an unparsable marker closes that attempt and retries `request_shell` once with no anchor. Anchored observation treats the PID as the subtree root, chooses the deepest interactive shell only within that subtree, and treats a missing/non-shell root as unavailable.

Channel capacity uses independent acquisition caps plus a total cap: shell 6, SFTP 1, total 10. This leaves at least three total slots for exec/probe traffic when all long-lived slots are full; a channel lease owns its category and total permits until the shell task or cached SFTP channel ends. Eventual server rejection above its `MaxSessions` remains an explicit, surfaced error.

## Verification

**Commands:**

- `cargo test -p cob-agent` - expected: anchored isolation and invalid-anchor tests pass.
- `cargo test -p cob-ssh` - expected: anchor capture, shared two-pane attribution, and channel-budget tests pass; opt-in real-host tests remain ignored unless configured.
- `cargo check -p cobdeck` - expected: desktop integration compiles without warnings.
- `cargo test -p cobdeck` - expected: existing desktop tests pass.
- `cargo fmt --all -- --check` - expected: formatting clean.
- `scripts/check-layers.ps1` - expected: layer rules pass.

## Implementation Notes

2026-12-14: Implemented PID capture as a tokenized marker on the PTY exec request instead of a remote PID file. The marker is removed before terminal feed, and fallback `request_shell` leaves the anchor empty so shared probes fail closed.

The channel lease acquires its category permit before the total permit: shell 6, SFTP 1, total 10. This prevents a waiting seventh shell from retaining a control slot. All exec/SFTP/shell acquisition, channel open and command request paths share one caller deadline.

`cargo test -p cob-ssh` passed all 16 unit tests and 4 in-process SSH E2E tests; the real-host opt-in tests remain ignored. `cargo test -p cob-agent process::tests` passed 46/46. The full `cob-agent` suite has 9 pre-existing temp-file `PermissionDenied` failures outside `process.rs`. `cargo test -p cobdeck` passed 183/184; the sole failure is the unrelated diff-selection test failing to create a temp directory under an inherited Windows ACL. `cargo check -p cobdeck`, `cargo fmt --check` and `check-layers` passed.

## Review Triage Log

- 2026-12-14 quick: the reviewer subagent did not receive its task payload (host collaboration failure). Manual fallback inspected the full diff, plan, context documents, callers, channel lease lifetimes, anchor parsing and tests; no verified findings remained.
