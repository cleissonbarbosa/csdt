//! The optional database (`AEGIS_DATABASE`): an import kept across a
//! restart, and sessions saved by name. What is kept is input only, and
//! everything taken out of it goes through the checks a file sent to the API
//! goes through.
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aegis_server::api::AppState;
use aegis_server::store::{Store, MAX_SAVED_SESSIONS};
use aegis_server::workspace::{Bundle, SourceFile, FORMAT_VERSION};
use axum::http::StatusCode;
use common::TempDir;
use serde_json::{json, Value};

fn example_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/corner-shop")
}

/// The files of the example workspace, with paths relative to it.
fn corner_shop() -> Vec<SourceFile> {
    let root = example_dir();
    let mut files = Vec::new();
    for part in ["topologies", "scenarios", "recordings", "cedar"] {
        let mut entries: Vec<PathBuf> = fs::read_dir(root.join(part))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            files.push(SourceFile {
                path: format!("{part}/{}", path.file_name().unwrap().to_str().unwrap()),
                text: fs::read_to_string(&path).unwrap(),
            });
        }
    }
    files
}

/// A decision as Cedar gave it, from the contract samples.
fn decision() -> Value {
    let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/contracts/samples/decision-allow.json");
    serde_json::from_str(&fs::read_to_string(sample).unwrap()).unwrap()
}

fn with_database(file: &Path) -> AppState {
    common::state_with(&[("AEGIS_DATABASE", file.to_str().unwrap())])
}

fn advance(state: &AppState, seconds: u64) {
    for _ in 0..seconds * 5 {
        state.service.advance(Duration::from_millis(200));
    }
}

/// The session file the page writes from `GET /session`.
async fn session_file(state: &AppState, workspace: Option<&[SourceFile]>) -> Value {
    let exported = common::get(state, "/api/v1/session").await;
    assert_eq!(exported.status, StatusCode::OK);
    let mut file = json!({
        "format": "aegis-session",
        "version": 1,
        "recording": exported.body["recording"],
        "cursorMs": exported.body["cursorMs"],
        "view": { "arrangement": "regions", "select": "node:use-search" },
    });
    if let Some(files) = workspace {
        file["workspace"] = json!({ "formatVersion": FORMAT_VERSION, "files": files });
    }
    file
}

#[tokio::test]
async fn without_a_database_nothing_is_kept_or_written() {
    let state = common::state();
    let workspace = common::get(&state, "/api/v1/workspace").await;
    assert_eq!(workspace.body["kept"], false);
    assert!(workspace.body.get("restoreProblem").is_none());
    let saved = common::get(&state, "/api/v1/saved-sessions").await;
    assert_eq!(saved.status, StatusCode::OK);
    assert_eq!(
        saved.body,
        json!({ "enabled": false, "limit": MAX_SAVED_SESSIONS, "sessions": [] })
    );
    let file = session_file(&state, None).await;
    let refused = common::post(
        &state,
        "/api/v1/demo/saved-sessions/save",
        json!({ "name": "nowhere", "session": file }),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.body["error"]["code"], "storage_disabled");
    let read = common::get(&state, "/api/v1/saved-sessions/1").await;
    assert_eq!(read.status, StatusCode::FORBIDDEN);
    let deleted = common::post(
        &state,
        "/api/v1/demo/saved-sessions/delete",
        json!({ "id": 1 }),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_import_is_opened_again_after_a_restart() {
    let dir = TempDir::new();
    let database = dir.path().join("aegis.ferrous");
    let digest_after_import = {
        let state = with_database(&database);
        let before = common::get(&state, "/api/v1/workspace").await;
        assert_eq!(before.body["kept"], true);
        assert_eq!(before.body["origin"], "bundled");
        let imported = common::post(
            &state,
            "/api/v1/demo/workspace/import",
            json!({ "files": corner_shop() }),
        )
        .await;
        assert_eq!(imported.status, StatusCode::OK, "{}", imported.body);
        assert_eq!(imported.body["workspace"]["origin"], "imported");
        assert_eq!(imported.body["workspace"]["kept"], true);
        state.service.state_digest()
    };
    // The write-ahead log FerrousDB keeps is the only other file.
    let mut written: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    written.sort();
    assert_eq!(written, ["aegis.ferrous", "aegis.ferrous.wal"]);

    let restarted = with_database(&database);
    let workspace = common::get(&restarted, "/api/v1/workspace").await;
    assert_eq!(workspace.body["origin"], "imported");
    assert_eq!(workspace.body["defaultTopologyId"], "corner-shop");
    assert!(workspace.body.get("restoreProblem").is_none());
    assert_eq!(
        restarted.service.state_digest(),
        digest_after_import,
        "the kept files are the platform the import gave"
    );
    // A reset returns to what the server started with, and forgets them.
    let reset = common::post(&restarted, "/api/v1/demo/workspace/reset", json!({})).await;
    assert_eq!(reset.status, StatusCode::OK);
    assert_eq!(reset.body["workspace"]["origin"], "bundled");
    drop(restarted);
    let again = with_database(&database);
    let workspace = common::get(&again, "/api/v1/workspace").await;
    assert_eq!(workspace.body["origin"], "bundled");
}

#[tokio::test]
async fn kept_files_that_no_longer_build_are_said_not_opened() {
    let dir = TempDir::new();
    let database = dir.path().join("aegis.ferrous");
    {
        // As a later version of the files might leave them: no longer valid.
        let store = Store::open(&database).unwrap();
        store
            .keep_import(&Bundle {
                format_version: FORMAT_VERSION,
                files: vec![SourceFile {
                    path: "topologies/broken.json".to_string(),
                    text: "{ \"id\": \"broken\" }".to_string(),
                }],
            })
            .unwrap();
    }
    let state = with_database(&database);
    let workspace = common::get(&state, "/api/v1/workspace").await;
    assert_eq!(workspace.body["origin"], "bundled", "{}", workspace.body);
    let problem = workspace.body["restoreProblem"].as_str().unwrap();
    assert!(problem.contains("broken.json"), "{problem}");
    // Another import replaces them, and the problem with them.
    let imported = common::post(
        &state,
        "/api/v1/demo/workspace/import",
        json!({ "files": corner_shop() }),
    )
    .await;
    assert_eq!(imported.status, StatusCode::OK);
    assert!(imported.body["workspace"].get("restoreProblem").is_none());
}

#[tokio::test]
async fn kept_files_are_not_opened_where_importing_is_off() {
    let dir = TempDir::new();
    let database = dir.path().join("aegis.ferrous");
    {
        let state = with_database(&database);
        let imported = common::post(
            &state,
            "/api/v1/demo/workspace/import",
            json!({ "files": corner_shop() }),
        )
        .await;
        assert_eq!(imported.status, StatusCode::OK);
    }
    let state = common::state_with(&[
        ("AEGIS_DATABASE", database.to_str().unwrap()),
        ("AEGIS_IMPORT", "off"),
    ]);
    let workspace = common::get(&state, "/api/v1/workspace").await;
    assert_eq!(workspace.body["origin"], "bundled");
    assert!(workspace.body["restoreProblem"]
        .as_str()
        .unwrap()
        .contains("AEGIS_IMPORT"));
}

#[tokio::test]
async fn a_saved_session_opens_to_the_same_timeline_as_its_file() {
    let dir = TempDir::new();
    let database = dir.path().join("aegis.ferrous");
    let state = with_database(&database);
    let started = common::post(
        &state,
        "/api/v1/demo/scenarios/start",
        json!({ "scenarioId": "regional-outage" }),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK);
    advance(&state, 12);
    let file = session_file(&state, None).await;

    let saved = common::post(
        &state,
        "/api/v1/demo/saved-sessions/save",
        json!({ "name": "  Outage, first try ", "session": file }),
    )
    .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["id"], 1);
    assert_eq!(saved.body["name"], "Outage, first try");
    assert_eq!(saved.body["topologyId"], "helios-commerce");
    assert_eq!(saved.body["carriesPlatform"], false);

    let listed = common::get(&state, "/api/v1/saved-sessions").await;
    assert_eq!(listed.body["enabled"], true);
    assert_eq!(listed.body["sessions"][0], saved.body);
    let kept = common::get(&state, "/api/v1/saved-sessions/1").await;
    assert_eq!(kept.status, StatusCode::OK);
    assert_eq!(kept.body, file, "the file comes back as it was saved");

    // Opening either simulates the same timeline again.
    let load = |recording: &Value| json!({ "recording": recording, "cursorMs": 6000 });
    let from_file = common::post(
        &state,
        "/api/v1/demo/session/load",
        load(&file["recording"]),
    )
    .await;
    assert_eq!(from_file.status, StatusCode::OK);
    let digest = state.service.state_digest();
    common::post(
        &state,
        "/api/v1/demo/scenarios/reset",
        json!({ "scope": "simulation" }),
    )
    .await;
    let from_store = common::post(
        &state,
        "/api/v1/demo/session/load",
        load(&kept.body["recording"]),
    )
    .await;
    assert_eq!(from_store.status, StatusCode::OK);
    assert_eq!(state.service.state_digest(), digest);

    // It is still there after a restart, and gone once deleted.
    drop(state);
    let restarted = with_database(&database);
    let listed = common::get(&restarted, "/api/v1/saved-sessions").await;
    assert_eq!(listed.body["sessions"].as_array().unwrap().len(), 1);
    let deleted = common::post(
        &restarted,
        "/api/v1/demo/saved-sessions/delete",
        json!({ "id": 1 }),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::OK);
    assert_eq!(deleted.body["sessions"], json!([]));
    let again = common::post(
        &restarted,
        "/api/v1/demo/saved-sessions/delete",
        json!({ "id": 1 }),
    )
    .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    let missing = common::get(&restarted, "/api/v1/saved-sessions/1").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_session_that_carries_its_platform_is_checked_as_an_import() {
    let dir = TempDir::new();
    let state = with_database(&dir.path().join("aegis.ferrous"));
    let file = session_file(&state, Some(&corner_shop())).await;
    let saved = common::post(
        &state,
        "/api/v1/demo/saved-sessions/save",
        json!({ "name": "with its files", "session": file }),
    )
    .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["carriesPlatform"], true);
    // Saving applies nothing.
    let workspace = common::get(&state, "/api/v1/workspace").await;
    assert_eq!(workspace.body["origin"], "bundled");

    let broken = session_file(
        &state,
        Some(&[SourceFile {
            path: "topologies/broken.json".to_string(),
            text: "{ \"id\": \"broken\" }".to_string(),
        }]),
    )
    .await;
    let refused = common::post(
        &state,
        "/api/v1/demo/saved-sessions/save",
        json!({ "name": "broken", "session": broken }),
    )
    .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refused.body["error"]["code"], "invalid_workspace");
}

#[tokio::test]
async fn what_a_session_file_may_not_hold_is_refused_before_it_is_kept() {
    let dir = TempDir::new();
    let state = with_database(&dir.path().join("aegis.ferrous"));
    let file = session_file(&state, None).await;
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut changed = file.clone();
        change(&mut changed);
        changed
    };
    let save = |name: &str, session: Value| json!({ "name": name, "session": session });
    let long_name = "x".repeat(121);
    let cases = [
        (save("   ", file.clone()), StatusCode::BAD_REQUEST),
        (save("two\nlines", file.clone()), StatusCode::BAD_REQUEST),
        (save(&long_name, file.clone()), StatusCode::BAD_REQUEST),
        (
            save("later", changed(&|f| f["version"] = json!(2))),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        // What does not read as a session file is refused as any body is.
        (
            save("another format", changed(&|f| f["format"] = json!("other"))),
            StatusCode::BAD_REQUEST,
        ),
        (
            save("extra", changed(&|f| f["outcome"] = json!("contained"))),
            StatusCode::BAD_REQUEST,
        ),
        (
            // A decision is Cedar's to give, never a file's.
            save(
                "an outcome",
                changed(&|f| {
                    f["recording"]["commands"] = json!([{
                        "atMs": 0,
                        "command": { "type": "recordDecision", "decision": decision() },
                    }]);
                }),
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ];
    for (body, status) in cases {
        let reply = common::post(&state, "/api/v1/demo/saved-sessions/save", body.clone()).await;
        assert_eq!(reply.status, status, "{body}: {}", reply.body);
        if body["name"] == "an outcome" {
            let message = reply.body["error"]["message"].as_str().unwrap();
            assert!(message.contains("may only contain"), "{message}");
        }
    }
    let listed = common::get(&state, "/api/v1/saved-sessions").await;
    assert_eq!(listed.body["sessions"], json!([]), "nothing was kept");
}
