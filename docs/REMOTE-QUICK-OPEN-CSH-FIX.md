# Remote quick-open cwd probe: csh wrapper failure

Date: 2026-11-26

Status: root cause confirmed; implementation not started.

## Symptom

On one internal Linux SSH host, the pane's shell reported the correct working
directory, but the pane-header quick-open action always opened
`/home/<user>` as a workspace. The same action worked against ordinary bash
hosts and locally on Windows.

The host uses a csh-based login path. Sharing the host with other users and
accessing shared directories were considered, but neither is the cause.

## Observed process tree

The relevant SSH session had this shape:

```text
1770483 sshd: xuyangt@pts/193
|-- 1770488 /usr/bin/csh -c csh   cwd=/home/xuyangt
|   `-- 1770899 -sh               cwd=/target/project
`-- 1770492 /usr/libexec/openssh/sftp-server
```

Key observations:

```text
readlink /proc/1770488/cwd  -> /home/xuyangt
readlink /proc/1770899/cwd  -> /target/project
```

At an interactive prompt and while running `sleep 300`, both shells shared the
same terminal and SSH session, but the foreground process group identified the
real interactive shell:

```text
PID      PPID     PGID     TPGID    TT       COMMAND
1770488  1770483  1770488  ...      pts/193  /usr/bin/csh -c csh
1770899  1770488  1770899  ...      pts/193  -sh
2500734  1770899  2500734  2500734  pts/193  sleep 300
```

Starting from `TPGID=2500734` and walking up through `PPID` reaches the real
interactive shell `1770899`, not the outer csh wrapper `1770488`.

## Ruled-out causes

- `cd -- <absolute-path>` works in the affected csh and returns status 0.
- The shell's `pwd` and `/proc/<interactive-pid>/cwd` agree.
- `.cshrc` did not add path-like noise to the cwd probe output.
- The complete process listing was about 138,343 bytes, below the existing
  512 KiB probe limit.
- The shared home-directory and shared-filesystem layout does not change
  `readlink /proc/<pid>/cwd`.

## Root cause

`interactive_shell_pid_from_ps` currently returns the first direct shell child
under the SSH session root:

```rust
if let Some(direct) = processes
    .iter()
    .find(|entry| entry.parent == root && entry.pid != probe_branch && is_shell_process(entry))
{
    return Some(direct.pid);
}
```

In this host's process tree, that direct child is the csh wrapper `1770488`.
The actual interactive shell is its child `1770899`. The wrapper remains in the
login directory, so `probe_shell_cwd` reads the wrapper's cwd and quick-open
opens home.

Relevant locations:

- `crates/cob-agent/src/process.rs`: `interactive_shell_pid_from_ps`
- `crates/cob-ssh/src/lib.rs`: `probe_shell_cwd`
- `apps/desktop/src/app/workspaces.rs`: `open_workspace_at_pane`

## Fix plan

1. Add a dedicated process query for shell/cwd probing with these columns:

   ```text
   pid,ppid,pgid,sid,tpgid,tty,args
   ```

2. Keep the existing `PS_COMMAND` and agent-attribution parser separate so
   agent status detection is not changed by this fix.

3. Find the pane's SSH session root and exclude the exec probe branch, as the
   current parser already does.

4. Read the foreground process group from `TPGID`.

5. Starting at the process whose PID is `TPGID`, walk up through `PPID` and
   select the nearest shell in the same session and TTY.

6. Read that shell's cwd with the existing `/proc/<pid>/cwd`, `lsof`, and
   `pwdx` fallbacks.

7. If the enhanced query fails, `tpgid` is unavailable, the foreground process
   has exited, or multiple session branches remain ambiguous, fall back to the
   current selection logic.

Do not use "deepest shell" as the primary rule. Agent and build processes can
spawn shell descendants whose cwd does not represent the pane. Starting from
the foreground process group and walking upward preserves the shell the user
is actually operating.

## Compatibility

- The new probe must be optional and shell-agnostic.
- Try procps/BSD `ps` formats that expose process-group fields.
- If those fields are unsupported, retain the existing probe instead of
  failing quick-open or split.
- The existing POSIX command wrapper (`sh -c`) remains in use, so csh syntax
  is not embedded in the remote commands.
- Apply the fix to both quick-open and split because they share
  `probe_remote_shell_cwd`.

## Tests

Add synthetic process-tree tests for:

1. bash as the direct interactive shell;
2. `csh -c csh -> -sh`, where the outer shell is in home and the inner shell is
   in the workspace;
3. a foreground command such as `sleep`, where `TPGID` points at the command
   and the nearest shell ancestor must be selected;
4. a foreground pipeline where `TPGID` points at its process group;
5. no `tpgid` support, preserving the old fallback behavior;
6. multiple SSH session branches, remaining unavailable rather than guessing.

Acceptance checks:

- quick-open from the affected pane opens the target directory;
- a new split starts in the source pane's target directory;
- bash/zsh/fish servers retain their current behavior;
- quick-open still works while a foreground command or agent is running;
- quick-open never falls back to home when the live shell cwd was available.
