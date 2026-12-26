//! CW254: an editor sends the text of a localisation file without its BOM, so the server has to
//! look at the file (#2004).

use super::test_support::*;
use super::*;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use futures_util::stream::StreamExt;

const TEXT: &str = "l_english:\n key:0 \"caf\u{e9}\"\n";

/// A workspace with one localisation file, which is not on disk before a test writes it.
struct LocFixture {
    _workspace: tempfile::TempDir,
    path: PathBuf,
    uri: String,
    backend: Backend,
}

impl LocFixture {
    async fn new() -> Self {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path().join("localisation");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("test_l_english.yml");
        let workspace_uri = crate::paths::path_to_uri(workspace.path());
        let (backend, mut socket) = handshaken_backend_with_workspace(&workspace_uri).await;
        backend.state.index_ready.store(true, Ordering::Relaxed);
        tokio::spawn(async move { while socket.next().await.is_some() {} });
        Self {
            uri: crate::paths::path_to_uri(&path),
            _workspace: workspace,
            path,
            backend,
        }
    }

    fn write(&self, bom: bool) {
        let bom = if bom { "\u{feff}" } else { "" };
        std::fs::write(&self.path, format!("{bom}{TEXT}")).unwrap();
    }

    /// Validates `text` as the open document. Returns the title of the fix for each CW254.
    async fn validate_open(&self, text: &str) -> Vec<Option<String>> {
        open_stale_publication_doc(&self.backend, &self.uri, text);
        let trigger = crate::ValidateTrigger::DidOpen;
        let (diagnostics, _) = self
            .backend
            .parse_and_validate(&self.uri, text, trigger, Some(1))
            .await;
        self.backend.state.documents.lock().remove(&self.uri);
        let cw254 = NumberOrString::String("CW254".to_string());
        diagnostics
            .iter()
            .filter(|d| d.code.as_ref() == Some(&cw254))
            .map(|d| {
                Some(
                    d.data.as_ref()?["cwtoolsFix"]["title"]
                        .as_str()?
                        .to_string(),
                )
            })
            .collect()
    }

    fn document(&self) -> TextDocumentIdentifier {
        TextDocumentIdentifier {
            uri: Url::parse(&self.uri).unwrap(),
        }
    }

    async fn save(&self) {
        let params = DidSaveTextDocumentParams {
            text_document: self.document(),
            text: None,
        };
        self.backend.did_save_impl(params).await;
    }

    async fn close(&self) {
        let params = DidCloseTextDocumentParams {
            text_document: self.document(),
        };
        self.backend.did_close_impl(params).await;
    }

    async fn changed_on_disk(&self) {
        self.backend
            .process_watched_batch(HashSet::from([self.uri.clone()]), Vec::new())
            .await;
    }

    /// Waits out `event` and the validations of the open document that it starts. Returns how
    /// many it started, and whether the file is reported now.
    async fn after(&self, event: impl Future<Output = ()>) -> (u64, bool) {
        let state = &self.backend.state;
        let started_before = state.next_debounce_id.load(Ordering::Relaxed);
        event.await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !state.debounce_handles.lock().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the validation must finish");
        let started = state.next_debounce_id.load(Ordering::Relaxed) - started_before;
        let fixes = state.fixable_edits.lock();
        let reported = fixes
            .get(&self.uri)
            .is_some_and(|fixes| fixes.entries.iter().any(|(code, _)| code == "CW254"));
        (started, reported)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_file_tells_whether_an_open_document_has_a_bom() {
    let fixture = LocFixture::new().await;
    assert!(
        fixture.validate_open(TEXT).await.is_empty(),
        "a document that was never saved has no encoding"
    );

    fixture.write(true);
    assert!(fixture.validate_open(TEXT).await.is_empty());

    fixture.write(false);
    assert_eq!(
        fixture.validate_open(TEXT).await,
        [Some("Add the UTF-8 BOM".to_string())]
    );
    assert!(
        fixture
            .validate_open(&format!("\u{feff}{TEXT}"))
            .await
            .is_empty(),
        "the next save writes the BOM"
    );

    std::fs::write(&fixture.path, b"l_english:\n key:0 \"caf\xe9\"\n").unwrap();
    assert_eq!(
        fixture.validate_open(TEXT).await,
        [None],
        "Windows-1252 has to be converted"
    );
}

/// "Save with Encoding" sends no edit, and neither does a commit hook that adds the BOM.
#[tokio::test(flavor = "multi_thread")]
async fn a_bom_that_comes_or_goes_on_disk_validates_the_open_document_again() {
    let fixture = LocFixture::new().await;
    fixture.write(false);
    open_stale_publication_doc(&fixture.backend, &fixture.uri, TEXT);
    assert_eq!(fixture.after(fixture.save()).await, (1, true));
    assert_eq!(fixture.after(fixture.save()).await, (0, true));
    assert_eq!(fixture.after(fixture.changed_on_disk()).await, (0, true));

    fixture.write(true);
    assert_eq!(fixture.after(fixture.save()).await, (1, false));
    fixture.write(false);
    assert_eq!(fixture.after(fixture.changed_on_disk()).await, (1, true));
    fixture.write(true);
    assert_eq!(fixture.after(fixture.changed_on_disk()).await, (1, false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_file_without_a_bom_is_reported() {
    let fixture = LocFixture::new().await;
    for bom in [false, true, false] {
        fixture.write(bom);
        assert_eq!(fixture.after(fixture.changed_on_disk()).await, (0, !bom));
    }

    open_stale_publication_doc(&fixture.backend, &fixture.uri, TEXT);
    fixture.write(true);
    assert_eq!(fixture.after(fixture.close()).await, (0, false));
    open_stale_publication_doc(&fixture.backend, &fixture.uri, TEXT);
    fixture.write(false);
    assert_eq!(fixture.after(fixture.close()).await, (0, true));
}

/// Another file's edit also validates the open files that it can change, here one without a
/// cached parse.
#[tokio::test(flavor = "multi_thread")]
async fn the_report_survives_an_edit_of_another_file() {
    let fixture = LocFixture::new().await;
    fixture.write(false);
    open_stale_publication_doc(&fixture.backend, &fixture.uri, TEXT);
    let none = HashSet::new();
    let edit =
        fixture
            .backend
            .revalidate_other_open_loc_files("file:///other.yml", &none, &none, &none);
    assert_eq!(fixture.after(edit).await, (0, true));
}
