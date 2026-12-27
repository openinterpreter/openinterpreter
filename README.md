# Interpreter Code

Interpreter Code is a terminal coding agent from Open Interpreter, built on
[OpenAI Codex](https://github.com/openai/codex). It can inspect a project,
edit files and run checks with your chosen model.

<p align="center">
  <a href="https://discord.gg/Hvz9Axh84z"><img alt="Discord" src="https://img.shields.io/discord/1146610656779440188?style=flat-square&label=Discord" /></a>
  <a href="https://www.openinterpreter.com/docs/terminal?utm_source=github&amp;utm_medium=referral&amp;utm_campaign=readme&amp;utm_content=docs_badge"><img alt="Documentation" src="https://img.shields.io/badge/Documentation-white?style=flat-square" /></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/License-Apache--2.0-white?style=flat-square" /></a>
</p>

## Choosing a harness

A harness supplies the model's base instructions and tools. This branch
selects one automatically when you choose a model, including through a router.

| Model | Default harness | What the model gets |
| --- | --- | --- |
| Recognized OpenAI models outside built-in Local | `codex` | Upstream model instructions and the configured tool set |
| Built-in Local, other models and unrecognized aliases | `minimal` | A short original prompt, shell commands, process input and patch editing |

These are the two automatic choices. Codex keeps the full upstream tool set.
Minimal leaves more context for the task by sending fewer tool definitions.

A third harness, **Terminus**, is opt-in. Choose it for a terminal task where
the model should inspect each command result and double-check its final answer.
It uses structured actions and a fresh shell per command. All three harnesses
use the same execution, sandbox and approval checks.

Use **`/harness`** in a local chat to see the active mode and choose one for
a new chat. To try Terminus for one launch, run
`interpreter -c harness=terminus`. See [harness selection](docs/harness.md)
for routing examples, overrides and the status of older harnesses.

If a model selects the wrong default or struggles with a tool,
[open an issue](https://github.com/openinterpreter/openinterpreter/issues/new)
with the model ID, provider, harness and a small synthetic example. Please
leave out credentials, private code and conversation logs.

## Installation

macOS and Linux:

```bash
curl -fsSL https://www.openinterpreter.com/install | sh
```

Windows:

```powershell
irm https://www.openinterpreter.com/install.ps1 | iex
```

Then type `i` or `interpreter` in your terminal to start a session.

The installers provide published builds. The harnesses described here reflect
the source on this branch and may differ from your installed version.

## Working with Interpreter Code

- Run `interpreter` or `i` in a project to start the terminal interface.
- Use `/model` to choose a model and `/permissions` to review permissions.
- Run `interpreter exec "Explain how the tests are organized"` for a non-interactive task.
- Use `AGENTS.md`, skills, hooks and MCP with the upstream tool set.
- Keep configuration in `~/.openinterpreter/config.toml` or set `INTERPRETER_HOME` to an existing directory.

See the [configuration guide](docs/config.md), [slash commands](docs/slash_commands.md),
[bundled provider catalog](codex-rs/provider-catalog/README.md) and
[fork changes](FORK_DELTA.md). A catalog entry describes a model and its
transport. Access and availability depend on the provider.

## Attribution and license

Interpreter Code is a Rust fork of [OpenAI Codex](https://github.com/openai/codex)
under [Apache-2.0](LICENSE). See [NOTICE](NOTICE) for acknowledgments.
The original Python project continues in a
[community-maintained fork](https://github.com/endolith/open-interpreter).
