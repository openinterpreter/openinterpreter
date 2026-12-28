# Harnesses in Interpreter Code

Run `/harness` in the local terminal interface. The title names the effective
mode. The selected row shows whether you pinned that mode or chose Auto.
Simple is the display name for `minimal`. It is independent of the Workstation
interface you use.

Selecting a row starts a fresh local chat with the usual `/new` defaults.
This keeps instructions and tool history from the previous chat separate.
The selection applies to that launch and leaves your config file unchanged.
Use `/model` in the new chat to change models. An explicit choice stays
pinned across model changes. A later `/new` uses your launch defaults again.
When resuming after a restart, use the same config or launch override if
you want to keep that harness. Rejoining a live thread preserves its settings.

## Defaults and overrides

| Selection | Behavior |
| --- | --- |
| `auto` (default) | Re-evaluate the model ID on each step. Use `codex` for GPT and ChatGPT IDs outside built-in Local and `minimal` otherwise. |
| `codex` | Keep the upstream prompt and configured tool plan when you switch models. |
| `minimal` | Keep the Simple harness when you switch models. Custom instructions take precedence. |
| `terminus` | Work through one terminal action and observation at a time. Require a separate completion check. |

There are three harnesses. The `auto` policy chooses between Codex and
Simple. Only an explicit selection can start Terminus.

For example, changing from `openrouter/openai/gpt-5` to `vendor/coder`
in automatic mode changes the harness from `codex` to `minimal`. Switching
back restores `codex`. The provider and wire protocol alone do not identify
the model. Only GPT and ChatGPT families select Codex. Standalone Codex
and o-series IDs use `minimal`. Routed GPT IDs include `global.openai.gpt-5.5`.
Built-in Local defaults to `minimal`, even for an OpenAI-looking saved alias.
A custom endpoint named `local` follows the normal model rules. An opaque
deployment alias can hide the family. Pin the harness in that case.

For a single invocation, use one of the following commands.

```sh
interpreter -c harness=codex
interpreter -c harness=minimal
interpreter -c harness=terminus
interpreter -c harness=auto
```

To keep a preference across launches, put a top-level setting before any
tables in `~/.openinterpreter/config.toml`.

```toml
harness = "minimal"
```

Remove the setting or set it to `"auto"` to restore automatic selection.

## Desktop discovery

Desktop clients can query `interpreter/harness/list` with a `providerId` and
optional `model`. Offer only the returned rows. For a known provider, exactly one
row follows automatic routing. Leave explicit choices alone. On rebuilt
servers, use `configName` to pin a choice. The Native row keeps its legacy
`null` ID and maps to `codex`. If the field or method is absent, keep the
client's legacy behavior. Never infer extra choices from the wire enum.

## What changes

The `codex` harness follows [OpenAI Codex](https://github.com/openai/codex)
for model guidance and tool selection. Choose it when you need the full
configured set, including MCP or collaboration tools.

The `minimal` harness reduces the amount of model-specific guidance and tool
metadata sent with a coding task. It uses an original base prompt, the native
`exec_command` and `apply_patch` handlers, and `write_stdin` for resumable
commands. Environment lookup can appear when environment details are deferred.
Custom base instructions still take precedence. Project guidance and permission
instructions remain in context. A host can restrict the tools further.
Internal jobs, workers and host-controlled dynamic-only tool plans keep their
own contracts.

Simple and Terminus retain client-supplied tools in mixed sessions.
Deferred tools need model support for tool search and host permission to
use it. A client that needs a tool on every model should supply it directly. If the
host allows only its own tools, its plan takes precedence and the Terminus
terminal loop stays off. All three harnesses use the same provider, runtime
and permission checks. A harness choice never grants file access or approves
a command.

## If the Linux sandbox cannot start

Codex, Simple and Terminus share the command sandbox. If Bubblewrap reports
a recognized namespace setup failure, Interpreter Code blocks the request and
shows a failed command and a warning. It does not automatically retry that
failure with more access. Switching harnesses cannot fix the host setup.

Check that the host supports Bubblewrap and user namespaces under its managed
policy, or ask your administrator for help. A diagnostic alone cannot establish
the host cause or prove how far a command got. Check the workspace for changes
before requesting another attempt. Ordinary client tools can still work when
the host allows them and they do not require command execution.

## Using Terminus

Choose Terminus for sequential terminal work when you want the model to
review each observation before deciding what to do next. The extra requests
can cost more time and tokens. Use Codex for the wider tool catalog or Simple
for direct patch editing.

The model sends a single JSON action per response. Interpreter Code waits for
the entire response before accepting it. A run goes through the native
`exec_command` handler, including its hooks, sandbox and approvals. The model
gets the normal tool result with output and exit information. It can use one
advertised client tool separately. To finish, the model proposes an answer,
reviews it against the observations and explicitly confirms it in another
response. That confirmation never authorizes a command.

- Commands run in fresh, noninteractive shells with a 180-second timeout and
  a requested output limit of 2,500 tokens. Use foreground commands. There
  is no persistent terminal, stdin channel or background-job control.
- The last requested working directory carries forward within the turn.
  Relative directories resolve from the workspace. Shell variables and
  changes made with `cd` last only for that command.
- Execution requires one selected environment with an allowed shell.
  Plan mode and final-output schemas require another harness.
- A malformed, incomplete or repeated action cannot spend an old request
  ticket. The model gets a short correction and a new ticket. Three consecutive
  invalid responses or 64 steps stop the turn. Inspect the last command result
  before asking the model to continue.
- Interrupt the turn normally to cancel an active command. The native executor
  owns timeout and cleanup. Cancellation cannot undo completed changes.
  A new turn, model switch or user steer clears the working directory and
  pending confirmation. Resuming history never replays a previous command.

## Published versions

Older builds offered additional emulations. The published `terminus-2`
used a persistent terminal and supported batches of keystrokes, screen
capture and a separate summary handoff. This implementation keeps structured
actions, observation, recovery and completion confirmation while using native
one-shot commands. It relies on the normal conversation history and compaction.
Legacy names and action formats are unsupported.

[Report a harness issue](https://github.com/openinterpreter/openinterpreter/issues/new)
with the version, public model ID, provider, active harness and a synthetic
reproduction. Omit secrets, private content and raw logs.
