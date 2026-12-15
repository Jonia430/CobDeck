# Remote quick-open cwd probe: csh wrapper failure

Date: 2026-11-26

Status: root cause confirmed; fixed 2026-11-26 and verified at the probe level
against a real fixture (`crates/cob-ssh/tests/csh_wrapper_e2e.rs`). The desktop
GUI pass on the same account is still pending; see "Local reproduction on the
Linux dev host (2026-11-26)" at the end.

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

## Implementation (2026-11-26)

- `PS_COMMAND` (`crates/cob-agent/src/process.rs`) tries
  `ps -ww -axo pid,ppid,pgid,sid,tpgid,tty,args` first, then the BSD spelling
  `sess`/`command`, then the previous `pid,ppid,args` chain. A host whose `ps`
  rejects the wider columns keeps the old snapshot shape.
- Rows carrying the wider columns are parsed into `ProcessEntry::terminal`
  (`pgid`, `sid`, `tpgid`, `tty`); the tty token is the discriminator, so a
  legacy `pid ppid args…` row can never be read as the extended shape.
- One selector, `interactive_shell_pid`, is shared by
  `interactive_shell_pid_from_ps` (quick-open, split) and
  `observe_processes_from_ps` (close guard):
  1. pick the single child branch of the sshd root that owns a terminal
     (exec/SFTP branches have `?`; two terminal branches stay ambiguous);
  2. read its `TPGID`, use the group leader or, when it already exited, any
     member of that process group;
  3. walk up `PPID` to the nearest shell on the same tty and session.
- `foreground_interactive_shell` returns `None` when the columns are missing or
  the foreground process is not under this root; `legacy_interactive_shell`
  then keeps the previous tree-shape rules (direct shell child, else the
  deepest shell in the single wrapper branch), so bash/zsh/fish hosts and
  `ps` variants without process-group columns behave as before.
- Agent attribution still starts at the sshd root and is unchanged.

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

Synthetic process-tree tests live in `crates/cob-agent/src/process.rs`:

- `foreground_columns_keep_a_direct_bash_shell` — bash as the direct
  interactive shell;
- `foreground_group_selects_the_shell_behind_a_csh_wrapper` — `csh -c csh ->
  -sh`, outer shell in home, inner shell in the workspace;
- `foreground_command_resolves_to_the_shell_that_started_it` — `sleep` is the
  foreground group and the nearest shell ancestor wins;
- `foreground_pipeline_resolves_through_its_process_group` and
  `foreground_group_survives_the_group_leader_exiting` — pipeline member,
  including after the group leader exited;
- `interactive_shell_pid_falls_back_without_foreground_columns` — no `tpgid`
  support preserves the old selection;
- `foreground_columns_reject_ambiguous_terminal_branches` — two terminal
  branches stay unavailable rather than guessing;
- `foreground_group_selects_the_shell_behind_a_csh_wrapper` also asserts the
  idle wrapper reports zero running user programs, so closing it does not
  prompt.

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

2. Create a login-shell wrapper. No-PTY exec probes must pass through to csh;
   PTY sessions are treated as interactive logins and ignore `-c`, matching the
   company gateway where the PTY+exec anchor bootstrap does not run:

   ```bash
   sudo tee /usr/local/bin/cobdeck-csh-wrapper >/dev/null <<'EOF'
   #!/bin/sh
   if [ "$1" = "-c" ] && [ ! -t 0 ]; then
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

## Local reproduction on the Linux dev host (2026-11-26)

The fixture and harness below are installed on the development server and left
in place so the fix can be re-validated without the internal host. That host has
no GUI, so the check runs at the probe API level: `SshControl::probe_shell_cwd`
and `SshControl::probe_processes` are exactly what quick-open, split and the
close guard consume; the UI callers only forward their result.

Environment:

- Alibaba Cloud Linux 3, `OpenSSH_8.0p1`: all channels of one connection are
  children of the same `sshd: user@notty`, so an exec probe and the interactive
  shell are siblings under one root, as on the affected host.
- `tcsh` installed with `dnf install tcsh` (`/usr/bin/csh -> tcsh`); SELinux is
  disabled and password authentication stays untouched.
- Disposable account `cobcsh` with a throwaway credential that is deleted
  together with the account (key-only login with
  `/root/cobdeck-csh-fixture/id_ed25519`), home `/home/cobcsh`, target directory
  `/home/cobcsh/project`.
- Login shell `/usr/local/bin/cobdeck-csh-wrapper` (listed in `/etc/shells`);
  `/home/cobcsh/.cshrc` execs `/bin/sh -l` at the prompt (a login `sh`, matching
  the affected host's `-sh`), and `/home/cobcsh/.profile` sets
  `PS1='\u@\h:\w\$ '` so the interactive prompt reads
  `cobcsh@host:~/project$` like the office servers. The wrapper passes only
  no-PTY exec through to csh; a PTY session ignores the supplied `-c` command
  and starts the interactive login, reproducing the confirmed company
  PTY+exec anchor failure.

Observed tree from one connection with the interactive shell in the target
directory:

```text
1406359 sshd: cobcsh@pts/2
├─ 1406361 -usr/bin/csh -c csh                    cwd=/home/cobcsh
│  └─ 1406380 /bin/sh -l                           cwd=/home/cobcsh/project
└─ 1406409 /usr/bin/csh -c sh -c 'echo $$; ps …'  (exec probe branch)
   └─ 1406428 sh -c echo $$; ps …
```

The wrapper's `argv[0]` is `-usr/bin/csh` (login-shell marker); it still
classifies as a shell, so the "first direct shell child" rule selects the
wrapper. This host adds one probe level the affected host did not show
(`sshd → csh → sh -c …`); `probe_root` still resolves the root within
`MAX_PROBE_DEPTH`.

Harness: `crates/cob-ssh/tests/csh_wrapper_e2e.rs`, ignored by default. It
connects through `cob_ssh::connect_session` (the app's one-connection model),
moves the interactive shell to the target directory, and asserts the post-fix
behavior:

- `idle_wrapped_shell_reports_the_live_directory`
- `idle_wrapped_shell_reports_no_running_programs`
- `foreground_command_keeps_the_live_directory_and_counts_as_running`

Run:

```bash
COBDECK_TEST_SSH_HOST=127.0.0.1 COBDECK_TEST_SSH_PORT=22 \
COBDECK_TEST_SSH_USER=cobcsh \
COBDECK_TEST_SSH_KEY=/root/cobdeck-csh-fixture/id_ed25519 \
COBDECK_TEST_CSH_TARGET=/home/cobcsh/project \
cargo test -p cob-ssh --test csh_wrapper_e2e -- --ignored --nocapture
```

Measured against the same fixture:

| Probe | Before the fix | After the fix (2026-11-26) |
| --- | --- | --- |
| idle `probe_shell_cwd` | `/home/cobcsh` | `/home/cobcsh/project` |
| idle `running_processes` | `Some(1)` | `Some(0)` |
| foreground `probe_shell_cwd` | `/home/cobcsh` | `/home/cobcsh/project` |
| foreground `running_processes` | `Some(2)` | `Some(1)` |

All three tests pass after the change. The GUI path is not exercised on this
host (headless), so the click-to-open UI half still needs one manual pass on a
desktop build against the same account.

Cleanup (only after the fix is verified):

```bash
pkill -u cobcsh
userdel -r cobcsh
rm -f /usr/local/bin/cobdeck-csh-wrapper
rm -rf /root/cobdeck-csh-fixture
# remove the wrapper line from /etc/shells as a separate reviewed step
```
