# Hook events

Every harness reports in one neutral vocabulary. `switchboard-hook <harness> <event>`
takes the neutral name; the installed configs and plugins map each native event to it. The
report column is the `event` field on `events.sock` (see `docs/reports.md`).

| Neutral | Claude Code | Codex | pi | opencode | report |
|---|---|---|---|---|---|
| `SessionStart` | `SessionStart` | `SessionStart` | `session_start`, `session_info_changed`, `model_select` | session selected or renamed | `SessionStart` |
| `SessionEnd` | — | `SessionEnd` | `session_shutdown` | session left or plugin closed | `SessionEnd` |
| `RunStart` | `UserPromptSubmit` | `UserPromptSubmit` | `agent_start` | `session.execution.started` | `RunStart` |
| `RunEnd` | `Stop` | `Stop` | `agent_settled` | `session.execution.succeeded` | `RunEnd` |
| `RunInterrupted` | — | `Interrupt` | — | `session.execution.interrupted` | `RunInterrupted` |
| `RunFailed` | `StopFailure` | — | `agent_settled` after an error | `session.execution.failed` | `RunFailed` |
| `AttentionRaise` | `PermissionRequest` | `PermissionRequest` | `ui_prompt_start`, `herdr:blocked` | `permission.asked`, `form.created` | `AttentionRaise` |
| `AttentionClear` | — | — | `ui_prompt_end`, `herdr:blocked` | `permission.replied`, `form.replied`, `form.cancelled` | `AttentionClear` |
| `ApprovalDenied` | `PermissionDenied` | — | — | — | `ApprovalDenied` |
| `ToolStart` | `PreToolUse` | `PreToolUse` | — | — | — |
| `ToolEnd` | `PostToolUse` | `PostToolUse` | — | — | — |
| `ToolFailed` | `PostToolUseFailure` | — | — | — | — |
| `ChildSpawn` | `SubagentStart` | — | — | — | — |
| `ChildStop` | `SubagentStop` | — | — | — | — |
| `ChildActivity` | — | — | — | — | — |
| `ChildObserved` | — | — | `tool_execution_*` of `subagent` | — | — |
| `Usage` | — | — | `message_end` | — | — |
| `Heartbeat` | — | — | — | — | `Heartbeat` |

- `RunInterrupted` ends the run like `RunEnd`.
- `RunFailed` becomes Limited when the failure is a usage limit.
- `ApprovalDenied`, `ToolEnd` and `ToolFailed` close the call's request like `AttentionClear`.
- These three and `RunInterrupted` are kept for reporters and later use, though the board treats them like `AttentionClear` and `RunEnd` today.
- A Claude Code `ToolEnd` that starts a background task declares it.
- `ToolStart` for a question tool (`AskUserQuestion`, `ExitPlanMode`, `request_user_input`) raises attention.
- A Claude Code `ToolFailed` with `is_interrupt` also ends the run.
- `ChildSpawn` and `ChildStop` rescan transcripts. `ChildActivity` counts as `RunStart`.

Hooks installed by older releases pass native names such as `PreToolUse` or
`PermissionResolved`. Each harness keeps an alias table that maps them to these
names, so those installs keep working.

## Worktrees

`switchboard-hook` also reports the git worktrees that a tool call used. It takes the
paths from the call, finds the nearest git root on disk, and sends only that root, its
repo and how it was used. Commands, patches and file contents are not sent.

| | Claude Code | Codex | pi | opencode | report |
|---|---|---|---|---|---|
| Supported | yes | yes | no | no | no |
| Write | `ToolEnd` of `Edit`, `MultiEdit`, `Write`: `file_path`; `NotebookEdit`: `notebook_path` | `ToolEnd` of `apply_patch`: file lines in `command` | — | — | — |
| Read | `ToolEnd` of `Read`: `file_path`; `Grep`, `Glob`: `path` | — | — | — | — |
| Mention | `ToolStart` of `Bash`: `cd`, `pushd` and `git -C` in `command` | `ToolStart` of `Bash`: `cwd`, and the same commands in `command` | — | — | — |
| Relative paths start at | `cwd` | `cwd` | — | — | — |
| Subagent | `agent_id` | `agent_id` | — | — | — |
| Not counted | failed and denied edits | failed patches, remote and review-only calls | — | — | — |

- A shell command is read at `ToolStart` because Claude Code's `cwd` is the directory
  before the command there, and the directory after it at `ToolEnd`.
- `cd` steps are followed in order. Quotes, `~`, subshells and variables set in the
  command or in the harness's environment are understood. Nothing is run, so a target
  such as `$(...)` is skipped, and so are relative targets after it.
- A `cd` target that does not exist yet is skipped.
- A file changed by a shell command counts as a mention, not a write.
- A home directory that is itself a git repo counts only when the call started there.
- A submodule is a repo of its own.

`docs/live.md` describes the published `worktrees` field.
