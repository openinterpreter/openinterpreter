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
Other workflow definitions are archived outside the active workflow directory.

| Upstream path | Reason |
| --- | --- |
| `.gitattributes` | Preserve exact branding and engine release manifest bytes on all candidate build hosts. |
| `.github/actions/build-cargo-package-binaries/action.yml` | Allow the Open Interpreter candidate build to require the checked-in dependency lock and branding inputs. |
| `.github/actions/prepare-bazel-ci/action.yml` | Prepare native voice dependencies without cloud authentication or Bazel cache saves. |
| `.github/actions/setup-ci/action.yml` | Keep the runner kernel defaults and require the pinned just distribution. |
| `.github/workflows/README.md` | Document the required checks and their archived predecessors. |
| `.github/workflows/bazel.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/blob-size-policy.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/blocking-ci.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/cargo-deny.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/cargo-v8-tests.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/cla.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/close-stale-contributor-prs.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/codespell.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/issue-deduplicator.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/issue-labeler.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/issue-translator.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/postmerge-ci.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/python-runtime-build.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/python-runtime-release.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/python-sdk-build.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/python-sdk-cli-release.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/python-sdk-release.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/r2-release.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/repo-checks.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/rust-ci-full-nextest-platform.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/rust-ci-full.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/rust-ci.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/rust-release-argument-comment-lint.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/rust-release-provisioned-macos.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/rust-release-windows.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/rust-release.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/rusty-v8-release.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/sdk.yml` | Archive the non-required workflow outside the active workflow directory. |
| `.github/workflows/v8-canary.yml` | Archive the non-required workflow outside the active workflow directory. |
| `README.md` | Preserve the Open Interpreter instructions for the public install entrypoint served from main. |
| `codex-rs/Cargo.lock` | Regenerate offline for new workspace members and dependency edges without changing frozen external pins or checksums. |
| `codex-rs/Cargo.toml` | Register the additive provider catalogue, Chat Completions compatibility and build-time brand crates. |
| `codex-rs/app-server-protocol/schema/json/ClientRequest.json` | Regenerate native Goal request schema definitions. |
| `codex-rs/app-server-protocol/schema/json/codex_app_server_protocol.schemas.json` | Regenerate bundled Goal revision and document schemas. |
| `codex-rs/app-server-protocol/schema/json/codex_app_server_protocol.v2.schemas.json` | Regenerate bundled v2 Goal revision and document schemas. |
| `codex-rs/app-server-protocol/schema/json/v2/ThreadGoalGetResponse.json` | Describe the required, nullable persisted Goal revision. |
| `codex-rs/app-server-protocol/schema/precomputed/app-server-exports-experimental.json.zst` | Regenerate experimental protocol exports for native Goal documents. |
| `codex-rs/app-server-protocol/schema/precomputed/app-server-exports-stable.json.zst` | Regenerate stable protocol exports for persisted Goal revisions. |
| `codex-rs/app-server-protocol/schema/typescript/v2/ThreadGoalGetResponse.ts` | Expose the required, nullable Goal revision in generated types. |
| `codex-rs/app-server-protocol/schema/typescript/v2/index.ts` | Export regenerated native Goal protocol types. |
| `codex-rs/app-server-protocol/src/protocol/common.rs` | Register native managed Goal document requests. |
| `codex-rs/app-server-protocol/src/protocol/v2/thread.rs` | Define persisted Goal revision and document request and receipt types. |
| `codex-rs/app-server/src/message_processor.rs` | Route native managed Goal document requests. |
| `codex-rs/app-server/src/request_processors/thread_goal_processor.rs` | Return persisted revisions and enforce document integrity and conditional mutations. |
| `codex-rs/app-server/tests/suite/v2/thread_goal_empty_responses.rs` | Cover absent, ordinary, and managed Goals with isolated wire fixtures. |
| `codex-rs/app-server/tests/suite/v2/thread_resume.rs` | Expect explicit absent Goal revisions on the wire. |
| `codex-rs/cli/Cargo.toml` | Link the build-time brand constants. |
| `codex-rs/cli/src/main.rs` | Take the command name, `--version` name and product name in top-level help from the brand crate. |
| `codex-rs/cli/src/snapshots/codex__exec_server_args_tests__exec_server_help_documents_remote_options.snap` | Expect the branded command and product name in exec-server help. |
| `codex-rs/config/src/thread_config/remote.rs` | Make the Responses-only remote configuration fixture refuse unrepresentable wire protocols. |
| `codex-rs/ext/goal/src/api.rs` | Coordinate persisted document creation and editing with native Goal mutation and runtime accounting. |
| `codex-rs/ext/goal/src/lib.rs` | Export the native managed Goal service outcomes. |
| `codex-rs/ext/goal/Cargo.toml` | Use the workspace-pinned digest and bounded async file reads for managed Goal documents. |
| `codex-rs/state/src/lib.rs` | Export persisted Goal revision and document contracts. |
| `codex-rs/state/src/model/mod.rs` | Re-export managed Goal storage types. |
| `codex-rs/state/src/model/thread_goal.rs` | Model persisted revision tuples, immutable document metadata, and creation receipts. |
| `codex-rs/state/src/runtime/goals.rs` | Persist Goal revisions and enforce transactional document compare-and-set semantics. |
| `codex-rs/codex-api/src/common.rs` | Let wire adapters borrow the canonical serialized tool declarations. |
| `codex-rs/codex-api/src/lib.rs` | Expose the native Messages request and client modules. |
| `codex-rs/codex-api/src/endpoint/mod.rs` | Register the additive Messages HTTP endpoint. |
| `codex-rs/codex-api/src/sse/mod.rs` | Register the additive Messages event decoder. |
| `codex-rs/core/Cargo.toml` | Link the Chat Completions adapter and use the shared encoded-body observer type. |
| `codex-rs/core/config.schema.json` | Document Chat and Messages and the legacy code-mode yield ceiling. |
| `codex-rs/core/src/client.rs` | Dispatch Chat and Messages through existing request and authorization gates without using first-party workspace routing or metadata; apply the compatibility endpoint rule and the Messages output limit. |
| `codex-rs/core/src/client_tests.rs` | Verify Chat and Messages HTTP dispatch and the absence of Responses-only metadata. |
| `codex-rs/core/src/config/mod.rs` | Preserve the configured code-mode yield ceiling. |
| `codex-rs/core/src/config/runtime_settings_tests.rs` | Load a host-shaped config with both a Chat provider and a code-mode maximum yield. |
| `codex-rs/core/src/lib.rs` | Expose the turn-local committed file change query to Goal accounting. |
| `codex-rs/core/src/tools/code_mode/mod.rs` | Apply the configured yield ceiling without relaxing provider session limits. |
| `codex-rs/core/src/tools/events.rs` | Record exact, committed file changes as turn-local progress evidence; ignore successful no-op patches. |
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
| `codex-rs/tui/src/cli.rs` | Take the product name in interactive help from the brand crate. |
| `codex-rs/utils/home-dir/Cargo.toml` | Link the product identity used for home resolution. |
| `codex-rs/utils/home-dir/src/lib.rs` | Honor INTERPRETER_HOME; Open Interpreter defaults to ~/.openinterpreter and ignores CODEX_HOME, other builds keep upstream resolution. |
| `scripts/codex_package/cli.py` | Require verified engine inputs before building Open Interpreter, finalize the alias after stripping and recheck files before archiving. |
| `scripts/codex_package/layout.py` | Verify a distinct final entrypoint alias and stage reviewed target-specific engine bytes and notices for Open Interpreter only. |
| `scripts/codex_package/test_cli.py` | Exercise post-strip alias byte equality and bundled engine preservation using local fixtures. |
| `scripts/codex_package/test_layout.py` | Exercise finalized entrypoint layout in package archive fixtures. |
| `scripts/codex_package/targets.py` | Assemble the Open Interpreter release layout without changing either upstream variant. |
| `scripts/install/install.ps1` | Preserve the public install entrypoint served from main. |
| `scripts/install/install.sh` | Preserve the public install entrypoint served from main. |
| `scripts/install/test_install_sh.py` | Preserve fixture coverage for the public install entrypoint served from main. |
| `sdk/python/src/openai_codex/generated/v2_all.py` | Mirror required nullable Goal revisions and managed document types in the generated SDK. |
