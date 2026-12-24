from __future__ import annotations

import json
import re
from pathlib import Path

import pytest

import rules_pins
from paths import REPO_ROOT
from rules_pins import (
    REJECTED_HEADS,
    parse_games_source,
    parse_manifest,
    refresh_pins,
    replace_pin,
)

PINS = {
    "stellaris": "a" * 40,
    "hoi4": "b" * 40,
    "eu4": "c" * 40,
    "ck3": "d" * 40,
    "ck2": "e" * 40,
    "vic3": "f" * 40,
    "vic2": "1" * 40,
    "imperator": "2" * 40,
    "eu5": "3" * 40,
}

REPOS = {
    "stellaris": "https://github.com/MillenniumDawn/cwtools-stellaris-config",
    "hoi4": "https://github.com/MillenniumDawn/cwtools-hoi4-config",
    "eu4": "https://github.com/MillenniumDawn/cwtools-eu4-config",
    "ck3": "https://github.com/cwtools/cwtools-ck3-config",
    "ck2": "https://github.com/cwtools/cwtools-ck2-config",
    "vic3": "https://github.com/cwtools/cwtools-vic3-config",
    "vic2": "https://github.com/cwtools/cwtools-vic2-config",
    "imperator": "https://github.com/cwtools/cwtools-ir-config",
    "eu5": "https://github.com/kaiser-chris/cwtools-eu5-config",
}

TODAY = "2026-08-07"


def games_source(revision: int = 1) -> str:
    lines = [
        f"export const RULES_MANIFEST_REVISION = {revision};",
        "export const GAMES: GameDef[] = [",
    ]
    for game_id, ref in PINS.items():
        lines.append(f'  {{ id: "{game_id}",')
        lines.append(f'    repo: "{REPOS[game_id]}",')
        lines.append(f"    repoRef: '{ref}', // 2026-01-01")
        lines.append("  },")
    lines.append("];")
    lines.append("export interface RulesRepo {")
    return "\n".join(lines) + "\n"


def manifest(
    revision: int = 1, pins: dict[str, str] | None = None
) -> dict[str, object]:
    return {"schema": 1, "revision": revision, "pins": dict(pins or PINS)}


def game_id_for(repo: str) -> str:
    return next(key for key, value in REPOS.items() if value == repo)


def test_does_not_write_when_every_head_matches() -> None:
    calls: list[str] = []

    def ls_remote(repo: str) -> str:
        calls.append(repo)
        return f"{PINS[game_id_for(repo)]}\tHEAD\n"

    new_source, new_manifest, lines = refresh_pins(
        games_source(), manifest(), ls_remote, TODAY
    )

    assert new_source is None
    assert new_manifest is None
    assert lines == ["rules pins are already current"]
    assert len(calls) == len(PINS)


def test_updates_both_pin_sets_and_increments_once() -> None:
    new_ref = "f" * 40

    def ls_remote(repo: str) -> str:
        if repo == REPOS["hoi4"]:
            return f"{new_ref}\tHEAD\n"
        return f"{PINS[game_id_for(repo)]}\tHEAD\n"

    new_source, new_manifest, lines = refresh_pins(
        games_source(), manifest(), ls_remote, TODAY
    )

    assert new_source is not None
    assert new_manifest is not None
    assert "RULES_MANIFEST_REVISION = 2" in new_source
    assert f"repoRef: '{new_ref}', // {TODAY}" in new_source
    assert new_manifest["revision"] == 2
    assert new_manifest["pins"]["hoi4"] == new_ref
    assert new_manifest["pins"]["stellaris"] == PINS["stellaris"]
    assert lines == [f"- `hoi4` {REPOS['hoi4']}/compare/{PINS['hoi4']}...{new_ref}"]


def test_increments_the_revision_once_when_multiple_games_move() -> None:
    moved = {"hoi4": "f" * 40, "stellaris": "e" * 40}

    def ls_remote(repo: str) -> str:
        game_id = game_id_for(repo)
        return moved.get(game_id, PINS[game_id])

    _source, new_manifest, _lines = refresh_pins(
        games_source(), manifest(), ls_remote, TODAY
    )

    assert new_manifest is not None
    assert new_manifest["revision"] == 2
    assert new_manifest["pins"]["hoi4"] == moved["hoi4"]
    assert new_manifest["pins"]["stellaris"] == moved["stellaris"]


def test_fails_before_fetching_when_the_revision_disagrees() -> None:
    calls: list[str] = []

    def ls_remote(repo: str) -> str:
        calls.append(repo)
        return "0" * 40

    with pytest.raises(
        RuntimeError, match=re.escape("does not match games.ts revision")
    ):
        refresh_pins(games_source(1), manifest(2), ls_remote, TODAY)
    assert not calls


def test_fails_before_fetching_when_a_manifest_pin_disagrees() -> None:
    calls: list[str] = []
    bad = dict(PINS, hoi4="f" * 40)

    def ls_remote(repo: str) -> str:
        calls.append(repo)
        return "0" * 40

    with pytest.raises(
        RuntimeError, match=re.escape("manifest pin does not match games.ts")
    ):
        refresh_pins(games_source(), manifest(pins=bad), ls_remote, TODAY)
    assert not calls


def test_parses_the_checked_in_games_file() -> None:
    source = (REPO_ROOT / "extension" / "src" / "host" / "games.ts").read_text(
        encoding="utf-8"
    )
    revision, games = parse_games_source(source)

    assert revision >= 1
    ids = [game.game_id for game in games]
    assert "hoi4" in ids
    assert "stellaris" in ids
    hoi4 = next(game for game in games if game.game_id == "hoi4")
    assert hoi4.repo == REPOS["hoi4"]
    assert re.fullmatch(r"[0-9a-f]{40}", hoi4.repo_ref)


def test_replaces_the_hoi4_multiline_pin() -> None:
    old = "b" * 40
    new = "c" * 40
    source = (
        "repoRef:\n"
        "\t\t\tprocess.env.CWTOOLS_TEST_HOI4_REF ||\n"
        f'\t\t\t"{old}", // 2026-08-05\n'
    )

    updated = replace_pin(source, old, new, TODAY)

    assert f'"{new}", // {TODAY}' in updated
    assert old not in updated


def test_round_trips_manifest_json() -> None:
    text = (REPO_ROOT / "rules-pins-v2.json").read_text(encoding="utf-8")
    parsed = parse_manifest(json.loads(text))

    assert parsed["schema"] == 1
    assert "hoi4" in parsed["pins"]


def test_the_checked_in_legacy_manifest_still_suits_old_versions() -> None:
    text = (REPO_ROOT / "rules-pins.json").read_text(encoding="utf-8")
    pins = parse_manifest(json.loads(text))["pins"]

    assert set(pins) == set(PINS), "4.2.0 rejects any other game list"
    assert pins["stellaris"] == "99147efe8072b331005b50536762dcc0b8573224"
    assert pins["eu4"] == "a85622d368bbb7afca938ed70fdd5eda44aec769"
    assert pins["hoi4"] == "c357fb322f58ed287f0c1f520e933e30701f64f6"


@pytest.mark.parametrize(
    ("game", "legacy_moves"),
    [("ck3", True), ("hoi4", False), ("stellaris", False), ("eu4", False)],
)
def test_a_refresh_leaves_the_frozen_legacy_pins_alone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, game: str, legacy_moves: bool
) -> None:
    head = "9" * 40
    moved = PINS | {game: head}
    for name, text in {
        "GAMES_FILE": games_source(),
        "MANIFEST_FILE": json.dumps(manifest()),
        "LEGACY_MANIFEST_FILE": json.dumps(manifest(7)),
    }.items():
        path = tmp_path / name
        path.write_text(text, encoding="utf-8")
        monkeypatch.setattr(rules_pins, name, path)
    monkeypatch.setattr(rules_pins, "git_ls_remote", lambda _repo: head)

    assert rules_pins.main(["--game", game]) == 0

    current = json.loads((tmp_path / "MANIFEST_FILE").read_text(encoding="utf-8"))
    legacy = json.loads((tmp_path / "LEGACY_MANIFEST_FILE").read_text(encoding="utf-8"))
    assert current == manifest(2, moved)
    assert legacy == (manifest(8, moved) if legacy_moves else manifest(7))


def test_a_rejected_head_is_held_while_other_games_move() -> None:
    rejected = next(iter(REJECTED_HEADS))
    moved = {"hoi4": "9" * 40, "vic3": rejected}

    _source, new_manifest, lines = refresh_pins(
        games_source(),
        manifest(),
        lambda repo: moved.get(game_id_for(repo), PINS[game_id_for(repo)]),
        TODAY,
    )

    assert new_manifest is not None
    assert new_manifest["pins"] == PINS | {"hoi4": moved["hoi4"]}
    assert lines[1].startswith(f"- `vic3` held at {PINS['vic3']}: ")


def test_only_the_named_game_moves() -> None:
    asked: list[str] = []

    def ls_remote(repo: str) -> str:
        asked.append(repo)
        return "9" * 40

    _source, new_manifest, _lines = refresh_pins(
        games_source(), manifest(), ls_remote, TODAY, ["hoi4"]
    )

    assert asked == [REPOS["hoi4"]]
    assert new_manifest is not None
    assert new_manifest["pins"] == PINS | {"hoi4": "9" * 40}


def test_an_unknown_game_is_refused() -> None:
    with pytest.raises(RuntimeError, match="unknown game: hoi5"):
        refresh_pins(games_source(), manifest(), lambda _repo: "", TODAY, ["hoi5"])
