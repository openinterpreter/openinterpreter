"""Exercise Cargo's actual forced BRAND_FILE override without changing the checkout."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib


def main():
    workspace = Path(__file__).resolve().parents[1]
    brand = workspace.parent / "brand" / "brand.toml"
    original = brand.read_text(encoding="utf-8")
    homepage = tomllib.loads(original)["urls"]["homepage"]
    replacement = "https://candidate-brand-fixture.invalid"
    altered = original.replace(f'homepage = "{homepage}"', f'homepage = "{replacement}"', 1)
    assert altered != original
    assert tomllib.loads(altered)["product"] == tomllib.loads(original)["product"]

    with tempfile.TemporaryDirectory(prefix="candidate-brand-") as scratch:
        scratch = Path(scratch)
        override = scratch / "override.toml"
        override.write_text(altered, encoding="utf-8")
        config = scratch / "config.toml"
        config.write_text(
            f"[env]\nBRAND_FILE = {{ value = {json.dumps(str(override))}, force = true }}\n",
            encoding="utf-8",
        )
        target = scratch / "target"
        env = dict(os.environ, BRAND_FILE="brand/brand.toml", CARGO_TARGET_DIR=str(target))

        def cargo(*args):
            return subprocess.run(
                ["cargo", "test", "--locked", "-j", "1", "-p", "codex-brand", *args],
                cwd=workspace,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                check=False,
            )

        ordinary = cargo("--config", str(config))
        assert ordinary.returncode == 0, ordinary.stdout
        assert any(
            replacement in generated.read_text(encoding="utf-8")
            for generated in target.glob("debug/build/codex-brand-*/out/brand.rs")
        ), "ordinary build did not consume the forced homepage"

        candidate = cargo("--features", "candidate")
        assert candidate.returncode == 0, candidate.stdout
        forced = cargo("--features", "candidate", "--config", str(config))
        assert forced.returncode != 0, forced.stdout
        assert "candidate input differs from HEAD:brand/brand.toml" in forced.stdout, forced.stdout
        print("Ordinary override accepted; tracked candidate inputs accepted; forced candidate override rejected.")


if __name__ == "__main__":
    main()
