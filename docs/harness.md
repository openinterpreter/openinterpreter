# Harnesses in Interpreter Code

Run `/harness` in the local terminal interface. The title names the effective
mode. The selected row shows whether you pinned that mode or chose `auto`.

Selecting a row starts a fresh local chat with the usual `/new` defaults.
This keeps instructions and tool history from the previous chat separate.
The selection applies to that launch and leaves your config file unchanged.
Use `/model` in the new chat to change models.

## Defaults and overrides

| Selection | Behavior |
| --- | --- |
| `auto` (default) | Re-evaluate the model ID on each step. Use `codex` for recognized OpenAI IDs and `minimal` otherwise. |
| `codex` | Keep the upstream prompt and configured tool plan when you switch models. |
| `minimal` | Keep the short base prompt and small tool set when you switch models. |

For example, changing from `openrouter/openai/o3-mini` to `vendor/coder`
in automatic mode changes the harness from `codex` to `minimal`. Switching
back restores `codex`. The provider and wire protocol alone do not identify
the model. The resolver recognizes OpenAI namespaces, GPT, ChatGPT, Codex
and o1/o3/o4 families, including routed IDs like `global.openai.gpt-5.5`.
An opaque deployment alias can hide the family. Pin the harness in that case.

For a single invocation, use one of the following commands.

```sh
interpreter -c harness=codex
interpreter -c harness=minimal
interpreter -c harness=auto
```

To keep a preference across launches, put a top-level setting before any
tables in `~/.openinterpreter/config.toml`.

```toml
harness = "minimal"
```

Remove the setting or set it to `"auto"` to restore automatic selection.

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

Both modes use the same provider, runtime and permission checks. A harness
choice never grants file access or approves a command.

## Published versions

Older builds offered additional emulations. This branch has two active
modes. The historical `terminus-2` loop handled structured terminal actions,
observations and completion confirmation. It is not available here. Neither
`terminus` nor legacy emulation names are accepted as aliases.

[Report a harness issue](https://github.com/openinterpreter/openinterpreter/issues/new)
with the version, public model ID, provider, active harness and a synthetic
reproduction. Omit secrets, private content and raw logs.
