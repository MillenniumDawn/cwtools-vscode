"""Guard the locked Python hooks without requiring an activated environment."""

from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CONFIG = ROOT / ".pre-commit-config.yaml"


def test_python_hooks_use_locked_dev_group_and_preserve_arguments() -> None:
    config = CONFIG.read_text(encoding="utf-8")
    expected = {
        "ruff": ("ruff check --fix", "pre-commit", True),
        "black": ("black", "pre-commit", True),
        "pylint": ("pylint scripts tests/scripts", "pre-commit", False),
        "mypy": ("mypy scripts tests/scripts", "pre-commit", False),
        "pytest": ("pytest", "pre-push", False),
    }
    for hook, (command, stage, passes_filenames) in expected.items():
        block = config.split(f"      - id: {hook}\n", maxsplit=1)[1].split(
            "\n      - id:", maxsplit=1
        )[0]
        assert (
            f"entry: uv run --locked --group dev --python 3.12 {command}\n"
            in block
        )
        assert "language: system" in block
        assert f"stages: [{stage}]" in block
        assert ("pass_filenames: false" not in block) is passes_filenames
