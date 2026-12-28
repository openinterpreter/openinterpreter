# Required checks

Both workflows run on pull requests and pushes to main with read-only
repository access on GitHub-hosted runners.

- `public-ci.yml` runs Repository smoke and Windows installer architecture
  on Windows x64 and ARM64.
- `cargo-ci.yml` runs fmt + build + test. Linux native voice test inputs
  supplies the SDK and runtime for this check within the same workflow run.

Other workflow definitions and the previous strategy document are preserved
in [workflow-archive](../workflow-archive/). The archived definitions are
inactive. Review their triggers, permissions, dependencies and credentials
before considering any future use.
