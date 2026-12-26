#[path = "lsp/common/mod.rs"]
pub mod common;

use common::{TestServer, diagnostics_of};
use cwtools_test_support::cross_game_profiles;
use serde_json::json;
use std::time::Duration;

#[test]
fn lsp_validates_every_supported_game_against_its_pinned_rules() {
    for profile in cross_game_profiles() {
        assert!(profile.config.is_dir(), "{} config missing", profile.game);
        let valid_file = format!("{}/smoke_valid.txt", profile.path);
        let invalid_file = format!("{}/smoke_invalid.txt", profile.path);
        let mut server = TestServer::builder()
            .file(&valid_file, profile.valid)
            .file(&invalid_file, profile.invalid)
            .init_opts(json!({
                "language": profile.game,
                "rulesCache": profile.config.to_string_lossy(),
                "localisationLanguages": ["English"]
            }))
            .deadline(Duration::from_secs(120))
            .spawn_scanned();

        // Open actual fixture contents after the completed startup scan; each
        // version-1 publication proves this named file was validated.
        server.open_as(&valid_file, profile.game, profile.valid);
        let valid_uri = server.uri(&valid_file);
        let valid_publish = server.read_until("valid version-1 diagnostics", |frame| {
            frame["method"] == "textDocument/publishDiagnostics"
                && frame["params"]["uri"] == valid_uri
                && frame["params"]["version"] == 1
        });
        assert!(
            diagnostics_of(&valid_publish).is_empty(),
            "{} positive control diagnostics: {:?}",
            profile.game,
            diagnostics_of(&valid_publish)
        );

        server.open_as(&invalid_file, profile.game, profile.invalid);
        let invalid_uri = server.uri(&invalid_file);
        let invalid_publish = server.read_until("invalid version-1 diagnostics", |frame| {
            frame["method"] == "textDocument/publishDiagnostics"
                && frame["params"]["uri"] == invalid_uri
                && frame["params"]["version"] == 1
        });
        let invalid = diagnostics_of(&invalid_publish);
        assert!(
            invalid.iter().any(|item| item["code"] == "CW263"
                && item["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("'unexpected'"))),
            "{} negative control did not report unexpected property: {invalid:?}",
            profile.game
        );
        let shutdown = server.shutdown();
        assert!(
            shutdown.responded,
            "{} server did not answer shutdown",
            profile.game
        );
        assert!(
            shutdown.status.unwrap().success(),
            "{} server did not exit successfully",
            profile.game
        );
    }
}
