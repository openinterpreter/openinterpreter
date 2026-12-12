# Bundled provider catalogue

## Kimi Code credentials

The `kimi-for-coding` provider uses the configured `KIMI_API_KEY` with the
Kimi Code endpoint, without changing the client's identity. Use a Kimi Code
API key, not a Moonshot Platform API key. Kimi documents the
[third-party API-key path](https://www.kimi.com/code/docs/en/#api-access)
separately from device login in its own CLI.

The old client-specific device flow is not used here: its OAuth registration
and platform identifier are those of the Kimi CLI. Adding a browser sign-in
would require a provider-approved OAuth client for this application.

The initial data is carried unchanged from the prior runtime at
`cc09c2e27612fd23e3247d7e390d53a3a4bcb4d9`, where the snapshot was
`codex-rs/model-provider-info/provider_catalog.json` (blob
`3e3d826ab04e3075b8cec8a2b2b56d31096badba`). The input sources are recorded in
the snapshot. It contains metadata, not API keys or live availability evidence.

Registry and inference code must not treat a catalogue entry as a credential
source or an authorization decision. A transport has to support the selected
wire format before it is used. The remote Llama API entry is not a local
llama.cpp engine.

## MiniMax M4

Select `MiniMax-M4` from `/model` to use the M4 catalogue entry for your
configured provider. Each preset has its own model list: `minimax` and
`minimax-cn` use the international and mainland China API endpoints, while
`minimax-coding-plan` and `minimax-cn-coding-plan` are the corresponding Token
Plan presets. All four list M4 with its 1,000,000-token context window. You can
also enter a model ID manually. Selecting a listed model keeps your configured
provider, endpoint and credentials. Availability depends on your account.

M4 accepts text, images and video. Open Interpreter's Messages transport can
send text and inline images; video attachments are unsupported. The picker
has no effort control for this entry and the transport omits `output_config.effort`.
MiniMax defaults to `max` and accepts `low`, `medium`, `high`, `xhigh` and `max`
when a client supplies the field. See the [MiniMax Messages API](https://platform.minimax.io/docs/api-reference/text-anthropic-api).

### 中文

在 `/model` 选择 `MiniMax-M4` 即可沿用当前提供商，无需手动输入模型 ID。
四个预设各有独立的模型列表：`minimax` 和 `minimax-cn` 分别使用国际和中国大陆
API，`minimax-coding-plan` 和 `minimax-cn-coding-plan` 是对应地区的 Token Plan
预设。四个列表均显示 M4 的 100 万 token 上下文窗口。选择模型后，当前端点和凭据
保持不变，实际可用性取决于账户权限。

M4 支持文本、图像和视频输入。Open Interpreter 当前的 Messages 传输层支持文本和内嵌图像，
暂不支持视频附件。模型选择器没有为 M4 提供推理深度选项，传输层也不发送
`output_config.effort`。省略该字段时，MiniMax 默认使用 `max`；API 支持 `low`、`medium`、
`high`、`xhigh` 和 `max` 五档。详见 [MiniMax Messages API](https://platform.minimax.io/docs/api-reference/text-anthropic-api)。
