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

A second symptom has the same cause: after splitting a pane and doing nothing,
closing the new pane still shows the "running program will be terminated"
confirmation. The close guard counts the nested interactive shell as a running
program below the csh wrapper.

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

`observe_processes_from_ps` uses the same "first direct shell" selection and
then counts all descendants of that wrapper. Those descendants include the
idle interactive `-sh`, so `running_processes` is at least 1 and the close
guard believes a user program is running. This is not caused by a large global
process count.

Relevant locations:

- `crates/cob-agent/src/process.rs`: `interactive_shell_pid_from_ps`
- `crates/cob-ssh/src/lib.rs`: `probe_shell_cwd`
- `apps/desktop/src/app/workspaces.rs`: `open_workspace_at_pane`

## Fix plan

1. Extend the remote process snapshot, when supported, with these columns:

   ```text
   pid,ppid,pgid,sid,tpgid,tty,args
   ```

2. Keep agent attribution rooted at the SSH session as it is today, but add one
   shared foreground-shell selector used by both `interactive_shell_pid_from_ps`
   and `observe_processes_from_ps`. The close guard currently duplicates the
   same incorrect "first direct shell" selection.

3. Find the pane's SSH session root and exclude the exec probe branch, as the
   current parser already does.

4. Read the foreground process group from `TPGID`.

5. Starting at the process whose PID is `TPGID`, walk up through `PPID` and
   select the nearest shell in the same session and TTY.

6. Read that shell's cwd with the existing `/proc/<pid>/cwd`, `lsof`, and
   `pwdx` fallbacks.

7. Use the selected interactive shell for both cwd lookup and the idle/running
   process count, so the nested real shell is not counted as a running program.

8. If the enhanced query fails, `tpgid` is unavailable, the foreground process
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
7. an idle `csh -c csh -> -sh` pane reporting zero running user programs, so
   closing it does not prompt.

Acceptance checks:

- quick-open from the affected pane opens the target directory;
- a new split starts in the source pane's target directory;
- closing an untouched split pane does not show the running-program
  confirmation;
- bash/zsh/fish servers retain their current behavior;
- quick-open still works while a foreground command or agent is running;
- quick-open never falls back to home when the live shell cwd was available.

## Reproduction without a csh server

The PID-selection rules can be tested entirely from synthetic `ps` output, so
the parser and selector do not require a live csh installation:

```text
910
900 700 sshd: tester@pts/1
901 900 /usr/bin/csh -c csh
902 901 -sh
920 900 sh -c echo $$; ps
```

The enhanced snapshot adds foreground fields:

```text
PID    PPID   PGID   SID    TPGID  TTY      ARGS
900    700    900    900    902    pts/1    sshd: tester@pts/1
901    900    901    901    902    pts/1    /usr/bin/csh -c csh
902    901    902    901    902    pts/1    -sh
920    900    920    900    920    ?        sh -c probe
950    902    950    901    950    pts/1    sleep 300
```

Tests should cover both states:

```text
TPGID=902                  # interactive shell is at its prompt
TPGID=950, parent=902      # a foreground command such as sleep is running
```

The selector must return `902` in both cases, and the running-process count must
exclude the interactive shell itself.

## End-to-end reproduction on a Linux test server

Use a disposable VM or a dedicated test account. Do not change the login shell
of a normal user account.

1. Install a shell implementation that provides csh:

   ```bash
   sudo apt-get install csh openssh-server
   sudo useradd -m cobcsh
   sudo passwd cobcsh
   mkdir -p /home/cobcsh/project
   chown cobcsh:cobcsh /home/cobcsh/project
   ```

2. Create a login-shell wrapper. Its non-interactive form must pass the SSH
   exec command through to csh; only the interactive form creates the nested
   shell:

   ```bash
   sudo tee /usr/local/bin/cobdeck-csh-wrapper >/dev/null <<'EOF'
   #!/bin/sh
   if [ "$1" = "-c" ]; then
       shift
       exec /usr/bin/csh -c "$*"
   fi
   exec /usr/bin/csh -c csh
   EOF
   sudo chmod 755 /usr/local/bin/cobdeck-csh-wrapper
   grep -qxF /usr/local/bin/cobdeck-csh-wrapper /etc/shells ||
       echo /usr/local/bin/cobdeck-csh-wrapper | sudo tee -a /etc/shells
   sudo chsh -s /usr/local/bin/cobdeck-csh-wrapper cobcsh
   ```

   Do not use OpenSSH `ForceCommand` for this test. It also affects exec and
   SFTP channels, which is not how the affected server behaves.

3. Make the inner csh launch the interactive shell used by the affected
   server. Keep this behind `$?prompt` so exec probes do not enter it:

   ```csh
   # /home/cobcsh/.cshrc
   if ($?prompt) then
       exec /bin/sh
   endif
   ```

4. Verify the process shape immediately after login:

   ```bash
   ps -ww -axo pid,ppid,pgid,tpgid,tty,args |
       grep -E 'cobcsh|sshd'
   ```

   Expected shape:

   ```text
   sshd: cobcsh@pts/N
   `-- /usr/bin/csh -c csh
       `-- sh
   ```

   The exact shell name may be `-sh`; either form must be recognized as a
   shell.

5. Move the interactive shell to the test directory:

   ```sh
   cd /home/cobcsh/project
   pwd
   readlink /proc/$$/cwd
   ```

   Both must report `/home/cobcsh/project`, while the outer csh processes must
   still report `/home/cobcsh`.

6. Connect to `cobcsh` from CobDeck and reproduce the failures before applying
   the fix:

   - click the pane-header quick-open action: it opens home instead of
     `/home/cobcsh/project`;
   - split the pane, do nothing, and close the new pane: the running-program
     confirmation appears.

7. After applying the fix, repeat the same steps and require:

   - quick-open opens `/home/cobcsh/project`;
   - a new split starts in `/home/cobcsh/project`;
   - closing an untouched split does not prompt;
   - running a foreground command and then closing the pane still prompts;
   - bash/zsh/fish SSH hosts retain their previous behavior.

8. Clean up all test sessions before removing the disposable account:

   ```bash
   sudo pkill -u cobcsh
   sudo userdel -r cobcsh
   sudo rm -f /usr/local/bin/cobdeck-csh-wrapper
   ```

   Remove the wrapper line from `/etc/shells` as a separate reviewed step.
