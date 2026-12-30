use assert_cmd::Command;
use cwtools_test_support::{cross_game_profiles, scratch_home_env};
use serde_json::Value;
use tempfile::TempDir;

#[test]
fn cli_validates_every_supported_game_against_its_pinned_rules() {
    for profile in cross_game_profiles() {
        assert!(profile.config.is_dir(), "{} config missing", profile.game);
        let workspace = TempDir::new().unwrap();
        let directory = workspace.path().join(profile.path);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("smoke_valid.txt"), profile.valid).unwrap();
        std::fs::write(directory.join("smoke_invalid.txt"), profile.invalid).unwrap();

        let output = Command::cargo_bin("cwtools")
            .unwrap()
            .args([
                "validate",
                "--game",
                profile.game,
                "--directory",
                workspace.path().to_str().unwrap(),
                "--rules",
                profile.config.to_str().unwrap(),
                "--report-type",
                "json",
                "--fail-on",
                "none",
                "--no-vanilla-cache",
            ])
            .envs(scratch_home_env())
            .timeout(std::time::Duration::from_secs(120))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} CLI failed: {}",
            profile.game,
            String::from_utf8_lossy(&output.stderr)
        );
        let records: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "{} CLI did not emit JSON: {error}: {}",
                profile.game,
                String::from_utf8_lossy(&output.stdout)
            )
        });
        let invalid: Vec<_> = records
            .iter()
            .filter(|record| {
                record["file"]
                    .as_str()
                    .is_some_and(|file| file.ends_with("smoke_invalid.txt"))
            })
            .collect();
        assert!(
            invalid.iter().any(|record| record["code"] == "CW263"
                && record["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("'unexpected'"))),
            "{} invalid control did not report unexpected property: {records:?}",
            profile.game
        );
        assert!(
            !records.iter().any(|record| record["file"]
                .as_str()
                .is_some_and(|file| file.ends_with("smoke_valid.txt"))),
            "{} positive control produced diagnostics: {records:?}",
            profile.game
        );
    }
}

#[test]
fn cli_discovers_nested_scripts_from_a_mod_subfolder() {
    for profile in cross_game_profiles() {
        let (folder, script) = match profile.game {
            "hoi4" => ("common/scorers", "country/keep.txt"),
            "stellaris" => ("map", "galaxy/keep.txt"),
            "eu4" => ("history", "wars/keep.txt"),
            game => panic!("missing discovery fixture for {game}"),
        };
        let workspace = TempDir::new().unwrap();
        let directory = workspace.path().join(folder);
        let source = directory.join(script);
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(source, "example = {}\n").unwrap();
        let inventory = workspace.path().join("inventory.json");

        Command::cargo_bin("cwtools")
            .unwrap()
            .args(["validate", "--game", profile.game, "--directory"])
            .arg(&directory)
            .arg("--rules")
            .arg(profile.config)
            .args(["--fail-on", "none", "--no-vanilla-cache", "--inventory"])
            .arg(&inventory)
            .envs(scratch_home_env())
            .timeout(std::time::Duration::from_secs(120))
            .assert()
            .success();

        let inventory: Value = serde_json::from_slice(&std::fs::read(inventory).unwrap()).unwrap();
        let files = inventory["files"].as_array().unwrap();
        assert_eq!(files.len(), 1, "{}: {files:?}", profile.game);
        assert_eq!(files[0]["path"], script, "{}", profile.game);
    }
}
