"""Regression guards for CodeQL language coverage."""

import json
import re
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CODEQL = REPO_ROOT / ".github" / "workflows" / "codeql.yml"


def test_codeql_scans_every_language_outside_pull_requests() -> None:
    workflow = CODEQL.read_text(encoding="utf-8")
    full = re.search(r"languages=(\[[^\]]*\])' >> \"\$GITHUB_OUTPUT\"", workflow)
    assert full is not None
    assert json.loads(full[1]) == ["javascript-typescript", "rust", "actions", "python"]
    assert "language: ${{ fromJSON(needs.scope.outputs.languages) }}" in workflow
    assert "if: needs.scope.outputs.languages != '[]'" in workflow
    assert "queries: security-extended" in workflow


def test_codeql_pull_request_scope_maps_each_language() -> None:
    workflow = CODEQL.read_text(encoding="utf-8")
    for language in ("javascript-typescript", "rust", "actions", "python"):
        assert f"&& langs+=({language})" in workflow
