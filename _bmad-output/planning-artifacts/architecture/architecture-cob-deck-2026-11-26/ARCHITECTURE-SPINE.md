---
name: 'Remote workspace backend resolution'
type: architecture-spine
purpose: build-substrate
altitude: feature
paradigm: 'layered ownership — the workspace owns shared backends; panes are clients'
scope: 'CobDeck remote windows: how FILES/SEARCH/GIT and the editor resolve the file and Git backend across tabs, splits and pending panes'
status: final
created: '2026-11-26'
updated: '2026-11-26'
binds: ['apps/desktop: FILES/SEARCH/GIT backend resolution', 'CobDeckApp::workspace_remote_ref', 'CobDeckApp::workspace_remote_git', 'CobDeckApp::files_service']
sources: ['apps/desktop/src/app/remote.rs', 'apps/desktop/src/app/panes.rs', 'apps/desktop/src/app/files.rs', 'apps/desktop/src/app/scm.rs']
companions: []
---

# Architecture Spine — Remote workspace backend resolution

## Design Paradigm

Layered ownership. A remote workspace **scopes** exactly one `RemoteFs` (SFTP) and one Git target (its remote root). Storage stays on the panes until Deferred A, but resolution is workspace-level: panes own transports (`SshControl`, the PTY) and are **clients** of the backend, and right-side panels resolve it through workspace accessors, never through whichever pane happens to be active.

```mermaid
flowchart TD
  W[Remote workspace runtime] -->|scopes exactly one| FS[RemoteFs / SFTP backend]
  W -->|scopes root| G[Git target]
  P1[Pane: connected tab] -->|holds a copy of| FS
  P2[Pane: split, handshake pending] -.->|no backend yet| FS
  PANEL[FILES / SEARCH / GIT] -->|resolve via workspace accessor| FS
  PANEL -->|never reads| P2
```

## Inherited Project Rules

These are settled by `CLAUDE.md` and are read-only here.

| Rule | Source | Binds here |
| --- | --- | --- |
| Exactly one `Terminal` per session; the UI never parses ANSI or keeps a second grid | CLAUDE.md, terminal contract | Panels consume backends only; no terminal state in the resolution |
| The file backend is workspace-scoped, not pane-scoped | `remote.rs` `ensure_remote_workspace` | AD-1, AD-3 |
| Each tab/split opens its own SSH **shell** connection; transport reuse is a proposal | CLAUDE.md; `docs/SSH-CONNECTION-REUSE.md` | AD-4 |
| Right dock branches local vs remote; both branches must reach the same result | CLAUDE.md, desktop state model | AD-1, AD-6 |

## Invariants & Rules

### AD-1 — Right-side panels resolve the workspace backend, not the active pane

- **Binds:** FILES, SEARCH, GIT panel resolution; `workspace_remote_ref`, `workspace_remote`, `workspace_remote_git`, `files_service`, `files_service_ref`; every handler that branches on remote/local.
- **Prevents:** A split that is still connecting (reserved in the layout, absent from `panes`) makes the panels believe the workspace has no backend, blanking them and painting "remote workspace is connecting…" for the whole SSH handshake.
- **Rule:** Resolve the backend with `workspace_remote_ref()`: the active pane's `RemoteFs` if present, otherwise any pane of the active workspace. All panes of a remote workspace hold the same instance, so the fallback is the same backend. No feature module may read `pane.remote_fs`; the audit test `pane_remote_fs_is_read_only_through_the_workspace_accessor` is a tripwire over `src/app.rs` + `src/app/**` for direct field reads (it cannot see destructuring or helpers inside the allowed files — see Deferred).

### AD-2 — "Connecting" is a workspace-level state

- **Binds:** FILES empty state, SEARCH context, GIT panel state, any future panel.
- **Prevents:** Conflating a pane's SSH shell handshake with the workspace's file backend, and showing a reconnect that is not happening.
- **Rule:** A panel shows "remote workspace is connecting…" only while the active workspace has no `RemoteFs` at all (first connection or failed retry). A pane's own connection state belongs to the terminal area (`连接中…` placeholder) and must not reset workspace panels.

### AD-3 — One `RemoteFs` per remote workspace

- **Binds:** `ensure_remote_workspace`, tab and split insertion, workspace switching.
- **Prevents:** A second SFTP subsystem per tab/split, and backend churn on every new pane.
- **Rule:** The first resolution installs the backend; each pane that needs it resolves to that same instance (the active pane immediately, every installed pane at first resolution, later panes lazily when they become active). New tabs/splits never open a backend of their own, and a pane without one is not an error while a sibling already has it.

### AD-4 — Shell transport stays per pane

- **Binds:** `connect_session` for tabs and splits, agent and cwd probes.
- **Prevents:** Reading AD-1/AD-3 as "one SSH connection per workspace" and refactoring transport reuse into the same change.
- **Rule:** Each tab/split keeps its own SSH shell connection. Reusing one transport per remote window remains the separate `docs/SSH-CONNECTION-REUSE.md` decision; it is not implied by the backend being workspace-scoped.

### AD-5 — A backend resolution has an identity, and installation is its only writer

- **Binds:** `PaneRuntime.remote_fs` / `remote_root`, `attach_remote_fs`, `ensure_remote_workspace`, `remote_backend_generation`, `remote_fs_pending`.
- **Prevents:** Divergent installation paths that give panes of one workspace different backends or roots, and a resolution started on a dead connection (or another workspace) installing itself after a reconnect or switch.
- **Rule:** Only `app/remote.rs` installs a backend on a pane and only `app/panes.rs` reads it through the workspace accessors. A resolution is identified by `(host id, remote_backend_generation, active workspace id)`; a late result whose identity no longer matches is dropped **and releases `remote_fs_pending`**, so a superseded resolution can never block a later attempt. `remote_home_generation` is not a substitute — choosing a remote folder bumps it too.

### AD-6 — The right dock is workspace-scoped; shell-typed Git is out of scope

- **Binds:** GIT panel target, SEARCH context, FILES root.
- **Prevents:** Making the GIT panel follow an individual pane's live cwd, which would split the SCM path base from the workspace-relative paths the editor and file service use.
- **Rule:** FILES, SEARCH and GIT all describe the active workspace. `git` commands typed into a shell are the shell's own behavior and never feed back into the dock. Follow-the-pane-cwd is a separate decision (see Deferred).

### AD-7 — An open editor tab keeps the backend it opened with

- **Binds:** `OpenFile.remote`, `files_service_for`, editor open/save/reload/diff.
- **Prevents:** A workspace switch, a pending pane, or a backend recovery re-pointing an already-open tab at another backend, so a save or conflict check runs against the wrong root.
- **Rule:** A tab's backend is captured at open time (`OpenFile.remote` → `files_service_for`). Save, reload, etag checks and diffs use that captured backend; only a new open resolves the current workspace backend through `workspace_remote_ref()`.

## Consistency Conventions

| Concern | Convention |
| --- | --- |
| Naming | Workspace-scoped accessors use the `workspace_remote*` prefix; `active_*` names imply pane scope and are not used for backend resolution |
| State | A pane under connection is in `pending_panes` and absent from `panes`; panels must not treat that absence as a workspace state |
| Errors | A backend failure is a flat window field (`remote_fs_error`) that owns the sidebar banner only while its message is the one displayed; a successful re-resolution or leaving the workspace clears it, and neither clears an unrelated error |
| Local/remote parity | Local uses `self.fs` (workspace-scoped already); remote uses `workspace_remote*`; both expose the same `FilesService` surface |

## Stack

| Name | Version |
| --- | --- |
| Rust | edition 2024, MSRV 1.90 (workspace `Cargo.toml`); channel pinned by `rust-toolchain.toml` |
| gpui-fast / gpui-fast-platform | 0.1.19 |
| libghostty-vt | 1.0.1 (default kernel on Windows GNU; other targets fall back to alacritty) |
| alacritty_terminal | 0.26, vendored patch |

## Structural Seed

```text
apps/desktop/src/app/
  panes.rs     # workspace_remote_ref / workspace_remote / workspace_remote_git, files_service*
  remote.rs    # ensure_remote_workspace, attach_remote_fs, pending splits, retries
  files.rs     # FILES render and tree sync (consumes files_service_ref)
  scm.rs       # GIT refresh (consumes workspace_remote_git)
  search.rs    # SEARCH context (consumes workspace_remote)
```

```mermaid
sequenceDiagram
  participant U as User
  participant L as Layout
  participant R as remote.rs
  participant P as Panes
  participant D as FILES/SEARCH/GIT
  U->>L: split pane
  L->>R: split_remote_pane (reserve, set active, pending_panes)
  D->>P: workspace_remote_ref()
  Note over D,P: sibling pane still owns the RemoteFs → panels keep painting
  R-->>L: finish_remote_connection → ensure_remote_workspace
  R->>P: attach shared RemoteFs to the new pane
  Note over D: no banner, no reconnect, no tree reset
```

## Deferred

| Deferred | Why it can wait | Revisit when |
| --- | --- | --- |
| A: move `RemoteFs` ownership into the workspace runtime (`SpaceRuntime` / `HostState`) | The documented invariant already holds through the accessor; moving storage touches every whole-state swap path and buys only a type-level guarantee | The same pane-scoped drift reappears, or a swap path starts dropping the backend |
| GIT panel follows the active pane's live cwd | Changes the SCM path base (cwd-relative vs workspace-relative), needs a remote cwd probe strategy (no OSC 7 today), and cannot open files outside the workspace | Product decides the GIT panel should describe the shell's cwd rather than the workspace |
| One re-connectable SSH transport per remote window | Current per-pane connections keep `probe_agent` / `probe_shell_cwd` correct; proposal only | `docs/SSH-CONNECTION-REUSE.md` is promoted to an accepted design |
| Refreshing panels when a backend is attached late | AD-1 makes the panels never lose the backend, so no refresh is needed for the pending-split case | A future path can leave a pane without a backend while its siblings have one and no accessor fallback applies |
| A pending split's reserved layout node survives a host switch or "move to new window" | The landing path removes the `pending_panes` marker and kills the session, but the node lives in the stashed host's layout; removing it needs the host slot's layout | A host switch/pop-out during a split is exercised, or a permanent empty half-split is reported |
| Structural encapsulation of `PaneRuntime.remote_fs` | The audit is a tripwire; a private field in its own module would let the compiler enforce AD-1, at the cost of a constructor and moved initialization | The audit is bypassed, or `PaneRuntime` grows more shared fields |
| Per-host ownership of `remote_fs_error` | It is cleared on workspace and host switches; it remains a flat window field because only one host's banner is shown | A per-host error surface is needed |
