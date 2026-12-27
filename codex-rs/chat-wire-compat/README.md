# Chat Completions compatibility

The transport, request conversion, stream translation, and fixtures originate
in the old fork at `cc09c2e27612fd23e3247d7e390d53a3a4bcb4d9`. The latest
pre-rebuild source change was `cb85aafa0a03a596733b91b047e8430c8e5b267c`, which
preserved parallel tool calls in synthetic chat streams.

This adapter takes a resolved provider and its auth implementation. It does
not choose a destination or credentials from chat input or request headers.
It uses upstream request authentication, and it does not dispatch if auth
fails or the request needs private Responses-only mechanisms. The legacy
per-request upstream hint is intentionally not carried.

## Built-in Local integration

Core binds the explicit built-in `local` Chat provider after policy checks.
The manager owns one runtime and each client session holds a turn lease
through stream consumption and tool followups. A competing generation, including
nested compaction, fails busy instead of waiting for its own turn to finish.

- Resolve the private cache root as `config.codex_home.join("models")` for
  listing, acquisition and inference. The cache appends
  `huggingface/<owner>/<repo>/<filename>`. Protect the private root from
  replacement and concurrent external writers.
- For one selected ID, first check the manager's `local_model_live` after
  policy admission. On a miss, use `codex_gguf_cache::open_verified`.
  Full discovery checks every bundled entry. Keep it off the targeted send path.
  A live result belongs only to that exact child, file, catalog ID and home.
  Only explicit acquisition may call `codex_gguf_cache::download`. A missing
  or invalid file terminates inference without downloading or switching routes.
- Commit a new selection only after verified readiness. A failed replacement
  may stop the previous process on the single port. The previous selection
  can start again on the next turn. Keep paths and raw errors private.
- The installed host must be in `bin/` with a reviewed native
  `codex-resources/llama.cpp/llama-server[.exe]` under the same package root.
  Installer provenance checks remain required. The manager shuts down the
  engine on exit.

### Preparation

On initialized `codex_ui` stdio, use `interpreter/local/list` with
`{"model":"<exact catalog ID>"}` for single-model admission. Only `{}` lists
the full catalog. The same host, policy, gateway and file checks apply.

For an explicit, downloaded built-in Local selection, the optional
`interpreter/local/prepare` hint requires `{"model":"<exact catalog ID>"}`.
Omitting `prefix` keeps engine-only startup. On a fresh Auto/Minimal root
chat, opt in only when the first system message starts with the matching
stock base. The two accepted strings identify immutable UTF-8 files.

| Prefix | File | Bytes | SHA-256 |
| --- | --- | ---: | --- |
| `simple-v1` | `src/simple-v1.txt` | 4421 | `7f5cf54932a6f02f6229ddc11ffe05d83cde549949a01970c7a1eb683f91f385` |
| `advanced-v1` | `src/advanced-v1.txt` | 11895 | `b75c6982113da7589eb627a924b3a3592870553b8b7a1ce3fcb00aeea4b050b6` |

Omit the field for custom bases, delegated or resumed chats and uncertain
configurations. Never send prompt text or tool definitions in a hint.
On an older server rejecting the field with invalid params, retry once
without it only if the selection is still current.

Only the reviewed Qwen3 1.7B and Qwen2.5 Coder 0.5B Q4_K_M artifacts
can prefill. The owned engine gets one system-only Chat Completions request with caching
enabled and a one-token budget. Its entire response is discarded. Other
models retain startup only. `ready` reports point-in-time engine readiness
and gives no cache statistics. Hints matching both model and prefix share
in-flight work. A completed matching prefill is skipped on the same child, as is any prefill after a
real turn. Foreground sends preempt unfinished preparation. An interrupted,
failed or timed-out (90 seconds) prefill retires the child before the next
turn, which may require fresh verification and startup.

Withdraw with `{"model":null}` on selection or context changes. Withdrawal
and idle expiry act on the matching generation after lease release. Idle
expiry is 60 seconds for a preparation-only engine and five minutes once
used. Listing never renews the lease.
