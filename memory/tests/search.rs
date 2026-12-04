//! Integration tests for cross-session full-text search.
//!
//! Covers the empty default impl on the trait and the linear scan in
//! `JsonlSessionStore`.
use crate::common;

use swink_agent_memory::{JsonlSessionStore, SessionEntry, SessionSearchOptions, SessionStore};

// ─── helpers ─────────────────────────────────────────────────────────────────

fn make_store() -> (JsonlSessionStore, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = JsonlSessionStore::new(dir.path().to_path_buf()).expect("store");
    (store, dir)
}

fn save_session_with_text(
    store: &JsonlSessionStore,
    session_id: &str,
    title: &str,
    texts: &[&str],
) {
    let meta = common::sample_meta(session_id, title);
    let entries: Vec<SessionEntry> = texts
        .iter()
        .map(|t| SessionEntry::Message(common::user_message_at(t, 1_000)))
        .collect();
    store
        .save_entries(session_id, &meta, &entries)
        .expect("save_entries");
}

// ─── baseline behaviour (no feature gate) ────────────────────────────────────

/// Default `SessionStore::search()` returns empty vec (backward-compat no-op).
///
/// This exercises the trait default; the `JsonlSessionStore` overrides it, but
/// any custom `SessionStore` impl that does NOT override it should return `[]`.
#[test]
fn default_trait_search_returns_empty() {
    use std::io;
    use swink_agent::AgentMessage;
    use swink_agent::CustomMessageRegistry;
    use swink_agent_memory::{LoadOptions, SessionMeta};

    struct NoOpStore;
    impl SessionStore for NoOpStore {
        fn save(
            &self,
            _id: &str,
            _meta: &SessionMeta,
            _messages: &[AgentMessage],
        ) -> io::Result<()> {
            Ok(())
        }
        fn append(&self, _id: &str, _messages: &[AgentMessage]) -> io::Result<()> {
            Ok(())
        }
        fn load(
            &self,
            _id: &str,
            _registry: Option<&CustomMessageRegistry>,
        ) -> io::Result<(SessionMeta, Vec<AgentMessage>)> {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
        fn list(&self) -> io::Result<Vec<SessionMeta>> {
            Ok(vec![])
        }
        fn delete(&self, _id: &str) -> io::Result<()> {
            Ok(())
        }
        fn load_with_options(
            &self,
            _id: &str,
            _options: &LoadOptions,
        ) -> io::Result<(SessionMeta, Vec<SessionEntry>)> {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
    }

    let store = NoOpStore;
    let hits = store
        .search("anything", &SessionSearchOptions::default())
        .expect("search");
    assert!(hits.is_empty(), "default no-op should return empty vec");
}

/// Search on an empty `JsonlSessionStore` returns empty vec.
#[test]
fn jsonl_search_empty_store_returns_empty() {
    let (store, _dir) = make_store();
    let hits = store
        .search("hello", &SessionSearchOptions::default())
        .expect("search");
    assert!(hits.is_empty());
}

/// After saving entries, search finds relevant content.
#[test]
fn jsonl_search_finds_saved_content() {
    let (store, _dir) = make_store();

    save_session_with_text(
        &store,
        "session-alpha",
        "Alpha Session",
        &["the quick brown fox"],
    );
    save_session_with_text(
        &store,
        "session-beta",
        "Beta Session",
        &["lazy dog sits here"],
    );

    let hits = store
        .search("quick fox", &SessionSearchOptions::default())
        .expect("search");

    assert!(
        !hits.is_empty(),
        "should find at least one hit for 'quick fox'"
    );
    assert!(
        hits.iter().any(|h| h.session_id == "session-alpha"),
        "hit should be from session-alpha"
    );
    assert!(
        hits.iter().all(|h| h.session_id != "session-beta"),
        "session-beta should not match 'quick fox'"
    );
}

/// `max_results` option is respected.
#[test]
fn jsonl_search_respects_max_results() {
    let (store, _dir) = make_store();

    // Create 5 sessions each containing the word "apple".
    for i in 0..5u32 {
        let id = format!("session-{i}");
        save_session_with_text(&store, &id, &format!("Session {i}"), &["apple pie recipe"]);
    }

    let opts = SessionSearchOptions::new().with_max_results(2);
    let hits = store.search("apple", &opts).expect("search");
    assert!(
        hits.len() <= 2,
        "should return at most 2 hits, got {}",
        hits.len()
    );
}

/// Session ID filter restricts search to specified sessions.
#[test]
fn jsonl_search_session_id_filter() {
    let (store, _dir) = make_store();

    save_session_with_text(
        &store,
        "target-session",
        "Target",
        &["needle in a haystack"],
    );
    save_session_with_text(&store, "other-session", "Other", &["needle found here too"]);

    let opts = SessionSearchOptions::new().with_session_ids(vec!["target-session".to_string()]);
    let hits = store.search("needle", &opts).expect("search");
    assert!(
        hits.iter().all(|h| h.session_id == "target-session"),
        "all hits should be from target-session"
    );
}

/// Entry type filter only returns matching entry types.
#[test]
fn jsonl_search_entry_type_filter_excludes_non_message_types() {
    let (store, _dir) = make_store();

    let meta = common::sample_meta("mixed-session", "Mixed");
    let entries = vec![
        SessionEntry::Message(common::user_message_at("unique phrase here", 1_000)),
        SessionEntry::Label {
            text: "unique phrase label".to_string(),
            message_index: 0,
            timestamp: 2_000,
        },
    ];
    store
        .save_entries("mixed-session", &meta, &entries)
        .expect("save_entries");

    // Restrict to only "message" entries.
    let opts = SessionSearchOptions::new().with_entry_types(vec!["message".to_string()]);
    let hits = store.search("unique phrase", &opts).expect("search");
    assert!(
        hits.iter().all(|h| h.entry.entry_type_name() == "message"),
        "all hits should be message entries"
    );
}
