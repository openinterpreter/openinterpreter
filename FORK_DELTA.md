# Fork delta

Official Codex base: `6837a0f91427b6e31a8b360befacdab0552bbc36`

List each upstream-tracked path changed, moved, or removed by the fork. Include
the reason for each exact path; directories and globs do not count. Newly added
files do not require entries. When syncing upstream, update the base and review
every entry against the new tree.

The fork also keeps `scripts/install/install-open-interpreter.sh`,
`scripts/install/install-open-interpreter.ps1`, and
`scripts/install/test_install_ps1.ps1` for the public install entrypoint
served from main. These files are not tracked by upstream.

The fork requires `public-ci` and `cargo-ci`, including formatting, an
all-targets workspace build, schema validation, and scoped provider and
compatibility tests.
Upstream workflow guidance does not add fork requirements: full-workspace
Nextest is manual-only and remains an unproven Phase 2 item.

The workspace manifest `codex-rs/Cargo.toml` also registers the verified GGUF
cache crate. Its dependency list is recorded in `codex-rs/Cargo.lock`.

| Upstream path | Reason |
| --- | --- |
| `.gitattributes` | Preserve exact branding and engine release manifest bytes on all candidate build hosts. |
| `.github/actions/build-cargo-package-binaries/action.yml` | Allow the Open Interpreter candidate build to require the checked-in dependency lock and branding inputs. |
| `.github/workflows/README.md` | Document required fork checks and the scope of upstream release workflows. |
| `.github/workflows/bazel.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/blocking-ci.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/postmerge-ci.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/python-runtime-release.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/python-sdk-cli-release.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/python-sdk-release.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/r2-release.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/rust-ci.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/rust-ci-full.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/rust-release.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/rust-release-provisioned-macos.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/rust-release-windows.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/rusty-v8-release.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/sdk.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `.github/workflows/v8-canary.yml` | Restrict upstream-only CI, runner, or release jobs to the official upstream repository. |
| `README.md` | Describe Interpreter Code, current harness defaults and launch options, installation and upstream attribution. |
| `codex-rs/Cargo.lock` | Regenerate offline for new workspace members and dependency edges without changing frozen external pins or checksums. |
| `codex-rs/Cargo.toml` | Register the additive provider catalogue, Chat Completions compatibility, build-time brand and packaged llama-server lifecycle crates. |
| `codex-rs/app-server-protocol/schema/json/ClientRequest.json` | Regenerate native Goal, Interpreter catalog and native Local request schemas. |
| `codex-rs/app-server-protocol/schema/json/ServerNotification.json` | Regenerate the notification union with per-connection Local acquisition progress. |
| `codex-rs/app-server-protocol/schema/json/codex_app_server_protocol.schemas.json` | Regenerate bundled Goal revision, document, Interpreter catalog and native Local schemas. |
| `codex-rs/app-server-protocol/schema/json/codex_app_server_protocol.v2.schemas.json` | Regenerate bundled v2 Goal revision, document, Interpreter catalog and native Local schemas. |
| `codex-rs/app-server-protocol/schema/json/v2/ThreadGoalGetResponse.json` | Describe the required, nullable persisted Goal revision. |
| `codex-rs/app-server-protocol/schema/precomputed/app-server-exports-experimental.json.zst` | Regenerate experimental protocol exports for native Goal documents and Interpreter catalogs. |
| `codex-rs/app-server-protocol/schema/precomputed/app-server-exports-stable.json.zst` | Regenerate stable protocol exports for persisted Goal revisions and Interpreter catalogs. |
| `codex-rs/app-server-protocol/schema/typescript/ClientRequest.ts` | Include Interpreter provider, model, harness and native Local operations in the generated request union. |
| `codex-rs/app-server-protocol/schema/typescript/ServerNotification.ts` | Expose native Local progress in the notification union. |
| `codex-rs/app-server-protocol/schema/typescript/ServerNotificationEnvelope.ts` | Regenerate the notification envelope with native Local progress. |
| `codex-rs/app-server-protocol/schema/typescript/v2/ThreadGoalGetResponse.ts` | Expose the required, nullable Goal revision in generated types. |
| `codex-rs/app-server-protocol/schema/typescript/v2/index.ts` | Export regenerated native Goal and Interpreter catalog protocol types. |
| `codex-rs/app-server-protocol/src/protocol/common.rs` | Register managed Goal documents, Interpreter catalogs, targeted Local listing, engine preparation and cancellable acquisition. |
| `codex-rs/app-server-protocol/src/protocol/v2/mod.rs` | Expose the read-only Interpreter catalog protocol types. |
| `codex-rs/app-server-protocol/src/protocol/v2/thread.rs` | Define persisted Goal revision and document request and receipt types. |
| `codex-rs/app-server/Cargo.toml` | Use the bundled Local catalog, verified GGUF cache and packaged engine discovery. |
| `codex-rs/app-server/src/application_network.rs` | Retain the frozen policy loader alongside the current revision for offline device inspection. |
| `codex-rs/app-server/src/config_manager.rs` | Read local device layers against a current frozen managed snapshot without a cloud request. |
| `codex-rs/app-server/src/config_manager_service.rs` | Share the provider endpoint safety check with Interpreter discovery. |
| `codex-rs/app-server/src/config_manager_service_model_providers.rs` | Reuse the same URL validation for both provider summaries. |
| `codex-rs/app-server/src/message_processor.rs` | Route managed Goal documents, Interpreter catalogs and connection-scoped Local preparation and acquisition with cancellation. |
| `codex-rs/app-server/src/notification_media.rs` | Classify targeted Local progress as media-free. |
| `codex-rs/app-server/src/request_processors.rs` | Expose Local acquisition state to the per-connection dispatcher. |
| `codex-rs/app-server/src/request_processors/catalog_processor.rs` | Share provider selection and catalog isolation across both model list routes. |
| `codex-rs/app-server/src/request_processors/thread_goal_processor.rs` | Return persisted revisions and enforce document integrity and conditional mutations. |
| `codex-rs/app-server/tests/suite/v2/mod.rs` | Register the Interpreter provider, model and harness list integration tests. |
| `codex-rs/app-server/tests/suite/v2/thread_goal_empty_responses.rs` | Cover absent, ordinary, and managed Goals with isolated wire fixtures. |
| `codex-rs/app-server/tests/suite/v2/thread_resume.rs` | Expect explicit absent Goal revisions on the wire. |
| `codex-rs/cli/Cargo.toml` | Link the build-time brand constants. |
| `codex-rs/cli/src/main.rs` | Take the command name, `--version` name and product name in top-level help from the brand crate. |
| `codex-rs/cli/src/snapshots/codex__exec_server_args_tests__exec_server_help_documents_remote_options.snap` | Expect the branded command and product name in exec-server help. |
| `codex-rs/config/src/config_toml.rs` | Accept a typed top-level harness selection. |
| `codex-rs/config/src/lib.rs` | Share the harness registry and endpoint-aware model selection with core and the TUI. |
| `codex-rs/config/src/thread_config/remote.rs` | Make the Responses-only remote configuration fixture refuse unrepresentable wire protocols. |
| `codex-rs/ext/goal/src/api.rs` | Coordinate persisted document creation and editing with native Goal mutation and runtime accounting. |
| `codex-rs/ext/goal/src/lib.rs` | Export the native managed Goal service outcomes. |
| `codex-rs/ext/goal/Cargo.toml` | Use the workspace-pinned digest and bounded async file reads for managed Goal documents. |
| `codex-rs/protocol/src/error.rs` | Provide one path-free Linux sandbox setup error across harnesses. |
| `codex-rs/state/src/lib.rs` | Export persisted Goal revision and document contracts. |
| `codex-rs/state/src/model/mod.rs` | Re-export managed Goal storage types. |
| `codex-rs/state/src/model/thread_goal.rs` | Model persisted revision tuples, immutable document metadata, and creation receipts. |
| `codex-rs/state/src/runtime/goals.rs` | Persist Goal revisions and enforce transactional document compare-and-set semantics. |
| `codex-rs/codex-api/src/common.rs` | Let wire adapters borrow the canonical serialized tool declarations. |
| `codex-rs/codex-api/src/lib.rs` | Expose the native Messages request and client modules. |
| `codex-rs/codex-api/src/endpoint/mod.rs` | Register the additive Messages HTTP endpoint. |
| `codex-rs/codex-api/src/sse/mod.rs` | Register the additive Messages event decoder. |
| `codex-rs/core/Cargo.toml` | Link the Chat Completions adapter and use the shared encoded-body observer type. |
| `codex-rs/core/config.schema.json` | Document harness selection, Chat and Messages and the legacy code-mode yield ceiling. |
| `codex-rs/core/src/agent/control/runtime.rs` | Share the manager's native Local runtime with agent sessions. |
| `codex-rs/core/src/client.rs` | Route verified Local turns without network authentication or fallback. Preserve request and authorization gates, endpoint validation and the Messages output limit for other Chat and Messages providers without first-party workspace routing or metadata. |
| `codex-rs/core/src/client_tests.rs` | Exercise Local route selection and failure handling. Verify Chat and Messages HTTP dispatch and the absence of Responses-only metadata. |
| `codex-rs/core/src/config/mod.rs` | Carry the unresolved harness selection and preserve the configured code-mode yield ceiling. |
| `codex-rs/core/src/config/runtime_settings_tests.rs` | Verify unresolved harness selection, the first Local step, Chat provider settings and the code-mode maximum yield. |
| `codex-rs/core/src/exec.rs` | Classify recognized Linux launcher failures before any permission retry. |
| `codex-rs/core/src/exec_tests.rs` | Check that raw sandbox diagnostics become safe tool errors. |
| `codex-rs/core/src/lib.rs` | Register the harness policy and expose the turn-local committed file change query to Goal accounting. |
| `codex-rs/core/src/sandboxing/mod.rs` | Share Linux launcher classification between command execution paths. |
| `codex-rs/core/src/session/mod.rs` | Resolve the explicit Local catalog ID without startup discovery or model substitution. |
| `codex-rs/core/src/session/session.rs` | Bind explicit built-in Local sessions to the shared runtime after provider policy checks. |
| `codex-rs/core/src/session/startup_prewarm.rs` | Retain instruction provenance when preparing the first model request. |
| `codex-rs/core/src/session/tests.rs` | Register harness coverage and pin the upstream template test to the full harness. |
| `codex-rs/core/src/session/turn.rs` | Apply the active harness per step and hold Terminus actions until the response settles. |
| `codex-rs/core/src/session/world_state.rs` | Keep incremental instructions and model switches aligned with the effective harness. |
| `codex-rs/core/src/thread_manager.rs` | Share Local preparation, verified admission and engine shutdown across managed threads. |
| `codex-rs/core/src/tools/code_mode/mod.rs` | Apply the configured yield ceiling without relaxing provider session limits. |
| `codex-rs/core/src/tools/events.rs` | Track committed file changes for progress and publish actionable sandbox failures as failed items and thread warnings. |
| `codex-rs/core/src/tools/handlers/unified_exec/exec_command.rs` | Return safe sandbox setup guidance to the model without a session handle. |
| `codex-rs/core/src/tools/mod.rs` | Use direct tool calls in Minimal and Terminus. |
| `codex-rs/core/src/tools/orchestrator.rs` | Count sandbox startup denials without entering the approval retry path. |
| `codex-rs/core/src/tools/router.rs` | Keep the one-shot Terminus executor separate from model-callable client tools. |
| `codex-rs/core/src/tools/runtimes/unified_exec/launch.rs` | Use the existing launch failure lifecycle for sandbox setup errors. |
| `codex-rs/core/src/tools/spec_plan.rs` | Retain client tools and apply native shell, sandbox and host policy gates to Minimal and Terminus. |
| `codex-rs/core/src/unified_exec/async_watcher.rs` | Protect launcher previews and report delayed setup failures on command exit. |
| `codex-rs/core/src/unified_exec/async_watcher_tests.rs` | Exercise split launcher output and delayed failure with a synthetic process. |
| `codex-rs/core/src/unified_exec/errors.rs` | Distinguish a launcher failure from a retryable access denial. |
| `codex-rs/core/src/unified_exec/process.rs` | Detect setup failures before classifying ordinary permission denials. |
| `codex-rs/core/src/unified_exec/process_manager.rs` | Preserve terminal setup failures across startup, orchestration and polling. |
| `codex-rs/exec-server-cli/Cargo.toml` | Link the build-time brand constants. |
| `codex-rs/exec-server-cli/src/command.rs` | Take the product name in exec-server help from the brand crate. |
| `codex-rs/exec/Cargo.toml` | Link the build-time brand constants. |
| `codex-rs/exec/src/cli.rs` | Take the product name in exec help from the brand crate. |
| `codex-rs/ext/goal/src/accounting.rs` | Track automatic goal turns without verified progress and compute bounded continuation backoff. |
| `codex-rs/ext/goal/src/extension.rs` | Apply the no-progress circuit breaker when a goal turn completes. |
| `codex-rs/ext/goal/src/runtime.rs` | Preserve Goal-specific backoff and bind continuation to the verified persisted mission document. |
| `codex-rs/ext/goal/templates/goals/continuation.md` | Direct waiting goal turns to use native wakes rather than repeated model polling. |
| `codex-rs/ext/goal/tests/accounting.rs` | Cover the no-progress threshold, delay, and reset behavior. |
| `codex-rs/features/src/feature_configs.rs` | Accept the existing max_exec_yield_time_ms host setting. |
| `codex-rs/login/Cargo.toml` | Link the additive product compatibility profile. |
| `codex-rs/login/src/auth/default_client.rs` | Advertise the product compatibility profile in User-Agent headers without altering package versioning. |
| `codex-rs/login/src/auth/default_client_tests.rs` | Verify that the Codex User-Agent advertises the compatibility profile. |
| `codex-rs/model-provider-info/Cargo.toml` | Link the bundled provider catalogue and product compatibility profile. |
| `codex-rs/model-provider-info/src/lib.rs` | Register Chat and Messages providers without replacing upstream defaults; scope bundled metadata and direct Messages auth to their matching endpoints; advertise the product compatibility version header. |
| `codex-rs/model-provider-info/src/model_provider_info_tests.rs` | Cover compatibility wire configuration, HTTPS or loopback-only endpoints, bundled provider credentials and local metadata, OpenAI provider compatibility version header, direct Messages origin and unchanged upstream defaults. |
| `codex-rs/model-provider/src/capabilities.rs` | Do not offer Responses-hosted tools to Chat and Messages providers. |
| `codex-rs/model-provider/src/capabilities_tests.rs` | Cover hosted-tool capabilities per wire. |
| `codex-rs/model-provider/src/auth.rs` | Send explicit API keys to the direct Messages API as a sensitive x-api-key header. |
| `codex-rs/model-provider/src/auth_tests.rs` | Test direct Messages key header precedence and sensitivity. |
| `codex-rs/model-provider/src/models_endpoint.rs` | Apply the automatic OpenAI compatibility version only after resolving the model catalog URL. |
| `codex-rs/model-provider/src/provider.rs` | Use provider-scoped bundled models for compatibility transports without first-party discovery or runtime auth; apply the compatibility version after Responses workspace routing. |
| `codex-rs/model-provider/src/provider_tests.rs` | Cover Chat catalog scoping and explicit model-catalog precedence. |
| `codex-rs/model-provider/src/request_setup.rs` | Select the direct Messages API-key scheme without changing bearer or OAuth paths; apply the automatic OpenAI compatibility version to final unrouted requests. |
| `codex-rs/model-provider/src/workspace_routing_tests.rs` | Verify the final workspace origin controls the automatic compatibility version and leaves explicit headers intact. |
| `codex-rs/models-manager/Cargo.toml` | Link the additive product compatibility profile. |
| `codex-rs/models-manager/src/lib.rs` | Apply the model discovery compatibility floor to requests and their cache without changing package versions. |
| `codex-rs/models-manager/src/model_info.rs` | Reuse neutral model defaults for known provider catalog entries without emitting unknown-model warnings. |
| `codex-rs/tui/Cargo.toml` | Link the build-time brand constants. |
| `codex-rs/tui/src/app/app_server_event_targets.rs` | Classify desktop-only Local progress as unrelated to a thread. |
| `codex-rs/tui/src/app/event_dispatch.rs` | Route harness changes through local fresh-session startup. |
| `codex-rs/tui/src/app/session_lifecycle.rs` | Apply the selected harness to a fresh chat without editing saved preferences. |
| `codex-rs/tui/src/app_event.rs` | Represent an explicit new chat with a harness selection. |
| `codex-rs/tui/src/app_server_session/launch_overrides.rs` | Project local harness overrides into the existing thread config map and test their scope. |
| `codex-rs/tui/src/app_server_session/startup_launch.rs` | Carry an optional one-chat harness choice. |
| `codex-rs/tui/src/chatwidget.rs` | Register the local harness picker. |
| `codex-rs/tui/src/chatwidget/protocol.rs` | Ignore desktop-only Local progress in chat event handling. |
| `codex-rs/tui/src/chatwidget/slash_dispatch.rs` | Dispatch the harness picker and pause queued input during selection. |
| `codex-rs/tui/src/chatwidget/tests/session_model_selection_tests.rs` | Exercise harness display and selection using picker key events. |
| `codex-rs/tui/src/cli.rs` | Take the product name in interactive help from the brand crate. |
| `codex-rs/tui/src/history_cell/notices.rs` | Keep the canonical sandbox setup warning visible when command output is folded. |
| `codex-rs/tui/src/history_cell/warnings_tests.rs` | Check sandbox guidance in live, compact, raw and expanded transcript views. |
| `codex-rs/tui/src/slash_command.rs` | Expose the harness picker while idle. |
| `codex-rs/utils/home-dir/Cargo.toml` | Link the product identity used for home resolution. |
| `codex-rs/utils/home-dir/src/lib.rs` | Honor INTERPRETER_HOME; Open Interpreter defaults to ~/.openinterpreter and ignores CODEX_HOME, other builds keep upstream resolution. |
| `docs/config.md` | Document Interpreter Code config locations and link harness settings. |
| `docs/slash_commands.md` | Explain the local harness command and model selection. |
| `scripts/codex_package/cli.py` | Require verified engine inputs before building Open Interpreter, finalize the alias after stripping and recheck files before archiving. |
| `scripts/codex_package/layout.py` | Verify a distinct final entrypoint alias and stage reviewed target-specific engine bytes and notices for Open Interpreter only. |
| `scripts/codex_package/test_cli.py` | Exercise post-strip alias byte equality and bundled engine preservation using local fixtures. |
| `scripts/codex_package/test_layout.py` | Exercise finalized entrypoint layout in package archive fixtures. |
| `scripts/codex_package/targets.py` | Assemble the Open Interpreter release layout without changing either upstream variant. |
| `scripts/install/install.ps1` | Preserve the public install entrypoint served from main. |
| `scripts/install/install.sh` | Preserve the public install entrypoint served from main. |
| `scripts/install/test_install_sh.py` | Preserve fixture coverage for the public install entrypoint served from main. |
| `sdk/python/src/openai_codex/generated/notification_registry.py` | Regenerate the notification registry with native Local progress. |
| `sdk/python/src/openai_codex/generated/v2_all.py` | Mirror required nullable Goal revisions, managed documents, Interpreter catalog and native Local types in the generated SDK. |
