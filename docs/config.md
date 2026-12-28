# Interpreter Code configuration

The default file is `~/.openinterpreter/config.toml`. Set `INTERPRETER_HOME`
to an existing directory to choose a different home. For model and tool
selection, see [harness defaults and overrides](harness.md). The
[generated schema](../codex-rs/core/config.schema.json) covers this branch.

The following links describe shared settings in upstream OpenAI Codex.

For basic configuration instructions, see [this documentation](https://developers.openai.com/codex/config-basic).

For advanced configuration instructions, see [this documentation](https://developers.openai.com/codex/config-advanced).

For a full configuration reference, see [this documentation](https://developers.openai.com/codex/config-reference).

## Lifecycle hooks

Admins can set top-level `allow_managed_hooks_only = true` in
`requirements.toml` to ignore user, project, and session hook configs while
still allowing managed hooks from requirements and managed config layers. This
setting is only supported in `requirements.toml`; putting it in `config.toml`
does not enable managed-hooks-only mode.
