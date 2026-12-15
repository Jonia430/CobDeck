# CobDeck Workspace Rules

## Never Kill User Processes

- CobDeck is under active development in this workspace. A CobDeck process the agent did not start belongs to the user and must never be terminated.
- Never kill processes by name or by broad filter. This includes `Stop-Process -Name cobdeck`, `taskkill /IM cobdeck.exe`, `killall cobdeck`, or equivalent commands.
- Never run broad process cleanup that could terminate CobDeck, terminals, packaging tools, editors, or other user-owned processes.
- If a GUI or smoke test must be launched, record the exact PID returned by that launch and use a task-specific state directory.
- Only stop the exact PID created by the current task, after verifying its executable path, working directory, and start time still match that spawned process.
- If the owning PID cannot be established with certainty, do not stop anything. Leave the process running and ask the user.
- Treat every pre-existing process in this workspace as user-owned, even when its name is `cobdeck` or it appears to be a test instance.

## Context Menus: One Definition, Context-Dependent Availability

- Every UI surface must have exactly one context-menu definition. Do not fork separate menu builders for blank area, root rows, item rows, or multi-selection.
- All targets must render the same menu items in the same order. The right-click target may change only the action target, selection count, and each item's enabled/disabled state.
- Items that do not apply to the current target must be shown disabled (greyed out), not omitted or moved into another menu variant.
- Keep the menu builder as the single source of truth; extract pure target/availability helpers and test them when the enablement rules are non-trivial.
