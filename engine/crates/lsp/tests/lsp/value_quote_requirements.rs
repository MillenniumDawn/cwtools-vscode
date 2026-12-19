use serde_json::json;

use crate::common::TestServer;

#[test]
fn reports_a_missing_value_quote_at_the_script_token() {
    let rel = "common/foo/quote.txt";
    let prefix = "foo = { description = ";
    let rules = r#"
types = { type[foo] = { path = "game/common/foo" } }
foo = { description = "scalar" }
"#;
    let mut server = TestServer::builder()
        .rules(rules)
        .file(rel, "# Open text is checked against the same CWT rules.\n")
        .init_opts(json!({ "deferInitialScan": true }))
        .spawn();
    server.initialized();
    server.open(rel, &format!("{prefix}bare }}"));
    let diagnostic = server.wait_for_diag_object("quote.txt", "CW272");
    assert_eq!(diagnostic["message"], "This value is expected to be quoted");
    assert_eq!(diagnostic["range"]["start"]["character"], prefix.len());
    assert_eq!(diagnostic["range"]["end"]["character"], prefix.len() + 4);
    server.change(rel, 2, &format!("{prefix}\"bare\" }}"));
    let diagnostics = server.wait_for_diags("quote.txt");
    assert!(
        diagnostics.iter().all(|d| d["code"] != "CW272"),
        "{diagnostics:?}"
    );
    server.stop();
}
