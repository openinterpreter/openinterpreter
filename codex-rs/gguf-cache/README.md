# GGUF cache integration notes

This library has no runtime callers yet. The five `local` entries in
`provider-catalog/provider_catalog.json` own their public file metadata.
The filenames, revisions, lengths and SHA-256 values from the historical
`rust-v0.0.71` implementation were checked against the corresponding
Hugging Face revision metadata (`siblings[].lfs`). This checks the pins
without downloading weights or running inference.

## Contract

Pass a private model home controlled by the application and an exact bundled
local model ID. The relative layout is `huggingface/<owner>/<repo>/<filename>`.
The caller must keep the root and its contents protected from untrusted
writers for the lifetime of any returned path.

- `cached(root, id, cancel)` does no networking or writes. It returns
  `Ok(None)` for an absent file. It reads the full file on each hit.
- Call `download(root, id, factory, cancel, progress)` only on explicit
  consent. Supply the application's HTTP client factory and a Tokio
  cancellation token. The callback receives byte counts on a miss and
  should return promptly. Reaching the total starts final verification.
  Use only a successful return value as the model path.
- Both operations require the pinned length, GGUF v3 header and SHA-256.
  Invalid existing files produce errors and stay in place. Recovery requires
  separately moving or removing the damaged file before retrying.
- A competing writer gets `Error::Busy`. The per-file lock stays on disk
  after the OS releases it. A cancelled or failed transfer drops its
  staging file. After a crash the next lock holder removes the stale partial
  and starts from zero. Publication never overwrites another file.
- Requests use the pinned public HTTPS revision, no model credentials,
  and a bounded set of HTTPS CDN redirects. An unrecognized redirect fails
  closed. Errors omit request URLs, signed query strings and response bodies.

## Remaining integration

1. Resolve the private model home in the runtime, including compatibility
   with existing model-home overrides. Pass the same root to inspection
   and acquisition. Keep ordinary inspection and startup offline.
2. Expose cache status and a separate explicit acquisition action. Carry
   consent, progress, cancellation, contention and verification failures
   across the app-server boundary and connect them to the model picker.
3. Hand a freshly verified path to the packaged llama.cpp runtime. Implement
   executable discovery, owned-process lifecycle, readiness and model
   identity checks before switching providers.
4. Add the crate to scoped CI test execution and separately validate real
   downloads, cancellation, cache reuse and runtime startup on supported
   platforms before making availability claims.
