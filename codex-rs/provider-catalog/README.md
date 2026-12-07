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
