//! Writes real API responses and stream messages to disk as contract samples.
//!
//! `packages/contracts` validates its schemas against these files, so the
//! TypeScript contracts can never silently drift from what the server emits.
//! The output is deterministic (fixed seed, virtual time driven manually,
//! wall-clock fields normalised) and is checked in; CI fails if regenerating
//! it changes anything.
//!
//! Usage: `cargo run -p aegis-server --bin export-contract-samples [out-dir]`

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use aegis_server::api::{self, AppState};
use aegis_server::application::{ControlAction, StreamMessage, TimelineReason};
use aegis_server::application::{Loaded, SimulationService, Sources};
use aegis_server::build_state;
use aegis_server::config::Config;
use aegis_server::domain::WorkspaceOrigin;
use aegis_server::store::{Storage, Store};
use axum::body::Body;
use axum::http::{header, Method, Request};
use serde_json::{json, Value};
use tower::ServiceExt;

type AnyError = Box<dyn std::error::Error>;

async fn call(
    state: &AppState,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, AnyError> {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("/api/v1{path}"));
    let request = match body {
        Some(body) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            builder.body(Body::from(body.to_string()))?
        }
        None => builder.body(Body::empty())?,
    };
    let response = api::router(state.clone()).oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 32 * 1024 * 1024).await?;
    if !status.is_success() {
        return Err(format!(
            "{path} answered {status}: {}",
            String::from_utf8_lossy(&bytes)
        )
        .into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn advance(state: &AppState, seconds: u64) {
    for _ in 0..seconds * 5 {
        state.service.advance(Duration::from_millis(200));
    }
}

/// Zeroes fields that depend on the wall clock so the output is reproducible.
fn normalise(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, entry) in map.iter_mut() {
                if matches!(
                    key.as_str(),
                    "evaluationMicros" | "uptimeSeconds" | "savedAtMs"
                ) {
                    *entry = json!(0);
                } else {
                    normalise(entry);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalise),
        _ => {}
    }
}

fn write(dir: &Path, name: &str, mut value: Value) -> Result<(), AnyError> {
    normalise(&mut value);
    let mut text = serde_json::to_string_pretty(&value)?;
    text.push('\n');
    std::fs::write(dir.join(format!("{name}.json")), text)?;
    Ok(())
}

async fn export(dir: &Path) -> Result<usize, AnyError> {
    std::fs::create_dir_all(dir)?;
    let state = build_state(Config::from_lookup(|_| None)?)?;
    let get = |path: &'static str| call(&state, Method::GET, path, None);
    let post = |path: &'static str, body: Value| call(&state, Method::POST, path, Some(body));
    let mut written = 0;
    let mut save = |name: &str, value: Value| -> Result<(), AnyError> {
        written += 1;
        write(dir, name, value)
    };

    save(
        "stream-hello",
        serde_json::from_str(&state.service.hello())?,
    )?;
    advance(&state, 8);
    save("health", get("/health").await?)?;
    save("topologies", get("/topologies").await?)?;
    save("recordings", get("/recordings").await?)?;
    save(
        "authorization-catalog",
        get("/demo/authorization/catalog").await?,
    )?;

    // A mid-incident picture: flows, an active incident, unhealthy nodes.
    save(
        "control-response",
        post(
            "/demo/scenarios/start",
            json!({ "scenarioId": "credential-stuffing" }),
        )
        .await?,
    )?;
    advance(&state, 22);
    save(
        "decision-allow",
        post(
            "/demo/authorization/evaluate",
            json!({
                "principal": "User::\"alice\"",
                "action": "Action::\"exportLedger\"",
                "resource": "Ledger::\"acme-ledger-2026\"",
                "context": { "mfa": true },
            }),
        )
        .await?,
    )?;
    save(
        "decision-deny",
        post(
            "/demo/authorization/evaluate",
            json!({
                "principal": "User::\"mallory\"",
                "action": "Action::\"exportLedger\"",
                "resource": "Ledger::\"acme-ledger-2026\"",
            }),
        )
        .await?,
    )?;
    // Two questions that leave the timeline as it was: a denial taken policy
    // by policy, and every request the catalogue describes.
    save(
        "authorization-explanation",
        post(
            "/demo/authorization/explain",
            json!({
                "principal": "User::\"bob\"",
                "action": "Action::\"refundOrder\"",
                "resource": "Order::\"acme-ord-9000\"",
            }),
        )
        .await?,
    )?;
    save(
        "access-matrix",
        post(
            "/demo/authorization/matrix",
            json!({ "context": { "mfa": true } }),
        )
        .await?,
    )?;
    // A fault placed by hand, so the samples below show one in force.
    post(
        "/demo/faults/inject",
        json!({
            "effect": { "type": "latency", "nodes": "node:use-search", "factor": 3.0 },
            "rampMs": 1000,
        }),
    )
    .await?;
    advance(&state, 2);

    save("topology", get("/topology").await?)?;
    save("scenarios", get("/scenarios").await?)?;
    // A custom topology can lack anchors the bundled scenarios need. Export
    // the actual route's diagnostics as well as the all-available catalogue.
    let mut sources = Sources::bundled()?;
    sources.topologies.truncate(1);
    sources.topologies[0].roles.clear();
    let unavailable = AppState {
        service: SimulationService::new(
            Loaded::build(sources, WorkspaceOrigin::Bundled, Vec::new(), Vec::new())?,
            42,
        ),
        ..state.clone()
    };
    save(
        "scenarios-unavailable",
        call(&unavailable, Method::GET, "/scenarios", None).await?,
    )?;
    save("incidents", get("/incidents").await?)?;
    // The incident under way, read back from what is recorded of it so far.
    save("incident-report", get("/incidents/inc-001/report").await?)?;
    save("metrics", get("/metrics").await?)?;
    save("events", get("/events?limit=1000").await?)?;
    save("providers", get("/providers").await?)?;
    save(
        "authorization-decisions",
        get("/demo/authorization/decisions").await?,
    )?;
    save(
        "stream-snapshot",
        serde_json::from_str(&state.service.snapshot_message())?,
    )?;
    // The timeline as what reproduces it, and the same incident run twice
    // on timelines of its own. Neither changes the timeline in use.
    save("session", get("/session").await?)?;
    save(
        "experiment",
        post("/demo/experiments/compare", experiment_request()).await?,
    )?;
    // One fault tried on the platform at rest, also on timelines of its own.
    save(
        "trial",
        post(
            "/demo/experiments/trial",
            json!({ "effect": { "type": "down", "nodes": "node:use-orders-db" }, "rampMs": 1000 }),
        )
        .await?,
    )?;
    // One scenario on the platform in use and on the one a file describes,
    // again on timelines of their own; the file is not applied.
    save(
        "platform-comparison",
        post(
            "/demo/experiments/platforms",
            json!({ "files": [larger_gateway()?], "scenarioId": "ddos-surge" }),
        )
        .await?,
    )?;
    // Where the platform gives: how much demand it takes, and what each
    // service takes with it. Runs of their own again.
    save(
        "headroom",
        post("/demo/experiments/headroom", json!({})).await?,
    )?;
    save(
        "weak-points",
        post("/demo/experiments/weak-points", json!({})).await?,
    )?;
    let events = state.service.events(0, 5, None, None);
    save(
        "stream-events",
        serde_json::from_str(&StreamMessage::Events { data: &events }.encode())?,
    )?;
    let playback = state.service.control(ControlAction::Seek { to_ms: 6000 })?;
    save(
        "stream-timeline",
        serde_json::from_str(
            &StreamMessage::Timeline {
                reason: TimelineReason::Seek,
                playback,
            }
            .encode(),
        )?,
    )?;
    save(
        "stream-lagged",
        serde_json::from_str(&StreamMessage::Lagged { dropped: 12 }.encode())?,
    )?;
    save(
        "stream-pong",
        serde_json::from_str(&StreamMessage::Pong { t: 1234.5 }.encode())?,
    )?;

    // The stress topology exercises the same contracts at scale.
    post(
        "/demo/topology/select",
        json!({ "topologyId": "hyperscale-stress" }),
    )
    .await?;
    advance(&state, 2);
    let stress = get("/topology").await?;
    save(
        "topology-stress-summary",
        json!({
            "id": stress["id"],
            "nodes": stress["nodes"].as_array().map_or(0, Vec::len),
            "edges": stress["edges"].as_array().map_or(0, Vec::len),
            "regions": stress["regions"].as_array().map_or(0, Vec::len),
        }),
    )?;

    // The files the platform comes from, and replacing them while running.
    // Last, because an import leaves the server on another topology.
    save("workspace", get("/workspace").await?)?;
    save(
        "workspace-check",
        post(
            "/demo/workspace/check",
            json!({ "files": tiny_workspace() }),
        )
        .await?,
    )?;
    save(
        "workspace-diff",
        post(
            "/demo/workspace/diff",
            json!({ "files": [policies_without("finance-view-ledger")?] }),
        )
        .await?,
    )?;
    let mut broken = tiny_workspace();
    broken[1]["text"] = json!("{ \"id\": \"slow-door\" }");
    save(
        "workspace-check-invalid",
        post("/demo/workspace/check", json!({ "files": broken })).await?,
    )?;
    // A cloud inventory among the files is surveyed beside the check.
    save(
        "workspace-check-inventory",
        post(
            "/demo/workspace/check",
            json!({ "files": [tiny_inventory()] }),
        )
        .await?,
    )?;
    // The platform the files describe at rest, on a timeline of its own:
    // what an editor shows of a draft. Nothing is applied.
    save(
        "workspace-preview",
        post(
            "/demo/workspace/preview",
            json!({ "files": tiny_workspace() }),
        )
        .await?,
    )?;
    save(
        "workspace-response",
        post(
            "/demo/workspace/import",
            json!({ "files": tiny_workspace() }),
        )
        .await?,
    )?;
    save("workspace-export", get("/workspace/export").await?)?;
    // The imported platform states what its door does about load.
    save("topology-mitigated", get("/topology").await?)?;
    save(
        "stream-timeline-workspace",
        serde_json::from_str(
            &StreamMessage::Timeline {
                reason: TimelineReason::Workspace,
                playback: state.service.playback(),
            }
            .encode(),
        )?,
    )?;

    // Without a database the server keeps nothing, and says so; the engine
    // built for the browser answers the same.
    save("saved-sessions-off", get("/saved-sessions").await?)?;
    // With one, a session saved by name, listed and read back. The engine in
    // the browser has no database, so these come from a state of their own,
    // as `scenarios-unavailable` does.
    let kept = AppState {
        storage: Arc::new(Storage::with(Store::in_memory()?)),
        ..state.clone()
    };
    let exported = call(&kept, Method::GET, "/session", None).await?;
    let file = json!({
        "format": "aegis-session",
        "version": 1,
        "recording": exported["recording"],
        "cursorMs": exported["cursorMs"],
        "view": { "arrangement": "regions" },
    });
    call(
        &kept,
        Method::POST,
        "/demo/saved-sessions/save",
        Some(json!({ "name": "Front desk, at rest", "session": file })),
    )
    .await?;
    save(
        "saved-sessions",
        call(&kept, Method::GET, "/saved-sessions", None).await?,
    )?;
    save(
        "saved-session",
        call(&kept, Method::GET, "/saved-sessions/1", None).await?,
    )?;
    Ok(written)
}

/// One intervention on a bundled scenario: the authentication service given
/// three times its capacity twelve seconds into a credential-stuffing run.
fn experiment_request() -> Value {
    json!({
        "scenarioId": "credential-stuffing",
        "intervention": {
            "effect": { "type": "capacity", "nodes": "node:use-auth", "factor": 3.0 },
            "atMs": 12000,
            "rampMs": 1000,
        },
    })
}

/// The bundled platform as an uploaded file, changed in four places: a
/// gateway three times the size, one more service behind it with a role of
/// its own, and fewer calls to search. The gateway is the one the surge is
/// sized from, so the comparison also has a flood of another size to state.
fn larger_gateway() -> Result<Value, AnyError> {
    let mut topology = Sources::bundled()?
        .topologies
        .into_iter()
        .next()
        .ok_or("there is no bundled topology")?;
    for node in &mut topology.nodes {
        if node.id == "use-gateway" {
            node.capacity_rps = Some(7300.0);
        }
    }
    topology.nodes.push(serde_json::from_value(json!({
        "id": "use-loyalty",
        "name": "Loyalty",
        "type": "microservice",
        "region": "us-east",
        "tier": 4,
        "baseLatencyMs": 9.0,
    }))?);
    for edge in &mut topology.edges {
        if edge.source == "use-gateway" && edge.target == "use-search" {
            edge.weight = 0.1;
        }
    }
    topology.edges.push(serde_json::from_value(json!({
        "source": "use-gateway",
        "target": "use-loyalty",
        "protocol": "grpc",
        "relationship": "call",
        "weight": 0.2,
    }))?);
    topology.edges.push(serde_json::from_value(json!({
        "source": "use-loyalty",
        "target": "use-orders-db",
        "protocol": "sql",
        "relationship": "data",
        "weight": 1.0,
    }))?);
    topology
        .roles
        .insert("resource:Loyalty".to_string(), "use-loyalty".to_string());
    Ok(json!({
        "path": "topologies/helios-commerce.json",
        "text": serde_json::to_string(&topology)?,
    }))
}

/// The bundled policies as an uploaded file, with one of them left out.
fn policies_without(id: &str) -> Result<Value, AnyError> {
    let policies: Vec<Value> = Sources::bundled()?
        .policies
        .iter()
        .filter(|policy| policy.id != id)
        .map(|policy| json!({ "id": policy.id, "content": policy.content }))
        .collect();
    Ok(json!({ "path": "cedar/policies.json", "text": Value::Array(policies).to_string() }))
}

/// The smallest workspace that replaces something: a two-service platform
/// and one scenario written for it. The Cedar files stay the bundled ones.
fn tiny_workspace() -> Vec<Value> {
    let topology = json!({
        "id": "front-desk",
        "name": "Front Desk",
        "description": "Fictional two-service platform used for the contract samples.",
        "dataSource": "synthetic",
        "regions": [{ "id": "lobby", "name": "Lobby", "kind": "cloud", "location": "Ground floor" }],
        "roles": { "primaryGateway": "door" },
        "nodes": [
            { "id": "visitors", "name": "Visitors", "type": "external-client", "region": "lobby", "tier": 0, "baseLatencyMs": 0, "baseRps": 40 },
            { "id": "door", "name": "Door", "type": "api-gateway", "region": "lobby", "tier": 1, "baseLatencyMs": 3,
              "rateLimitRps": 90, "suspiciousFilter": 0.9, "autoscale": { "maxFactor": 3, "seconds": 20 } }
        ],
        "edges": [
            { "source": "visitors", "target": "door", "protocol": "https", "relationship": "route", "weight": 1.0 }
        ]
    });
    let scenario = json!({
        "id": "slow-door",
        "name": "Slow door",
        "summary": "The door takes several times longer to open.",
        "category": "resilience",
        "severity": "warning",
        "durationMs": 20000,
        "rootCause": "role:primaryGateway",
        "targets": ["role:primaryGateway"],
        "phases": [
            {
                "name": "Stiff hinge",
                "atMs": 0,
                "rampMs": 2000,
                "status": "active",
                "effects": [{ "type": "latency", "nodes": "role:primaryGateway", "factor": 6.0 }]
            },
            { "name": "Recovery", "atMs": 12000, "rampMs": 3000, "status": "recovering" }
        ]
    });
    vec![
        json!({ "path": "topologies/front-desk.json", "text": topology.to_string() }),
        json!({ "path": "scenarios/01-slow-door.json", "text": scenario.to_string() }),
    ]
}

/// A small cloud inventory with a selection that chooses, follows a path,
/// and meets a circle: every part of a survey has something in it.
fn tiny_inventory() -> Value {
    let inventory = json!({
        "kind": "aegis-cloud-inventory",
        "version": 1,
        "provider": "oci",
        "name": "front-desk-cloud",
        "collectedAt": "2026-11-21T12:00:00Z",
        "resources": [
            { "id": "door", "name": "Door", "type": "api-gateway", "native": "LoadBalancer", "region": "sa-saopaulo-1", "network": "lobby-vcn", "public": true, "tags": { "env": "prod" } },
            { "id": "desk", "name": "Desk", "type": "container", "native": "ContainerInstance", "region": "sa-saopaulo-1", "network": "lobby-vcn", "members": 2, "tags": { "env": "prod" } },
            { "id": "ledger", "name": "Ledger", "type": "database", "native": "AutonomousDatabase", "region": "sa-saopaulo-1", "network": "lobby-vcn", "tags": { "env": "prod" } },
            { "id": "archive", "name": "Archive", "type": "storage", "native": "Bucket", "region": "sa-saopaulo-1" },
            { "id": "spare", "name": "Spare", "type": "container", "native": "ContainerInstance", "region": "sa-saopaulo-1", "network": "lobby-vcn", "tags": { "env": "test" } }
        ],
        "relations": [
            { "from": "door", "to": "desk", "basis": "routing", "evidence": "backend set desk" },
            { "from": "desk", "to": "ledger", "basis": "network", "evidence": "security rule tcp/1522" },
            { "from": "ledger", "to": "desk", "basis": "network", "evidence": "security rule tcp/8080" },
            { "from": "desk", "to": "archive", "basis": "declared", "evidence": "declared by the operator" }
        ],
        "selection": {
            "networks": ["lobby-vcn", null],
            "tags": [{ "key": "env", "values": ["prod"] }],
            "alongPaths": true,
            "connectedOnly": true
        },
        "notes": ["Fictional inventory used for the contract samples."]
    });
    json!({ "path": "front-desk-cloud.json", "text": inventory.to_string() })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let dir = std::env::args().nth(1).map_or_else(
        || PathBuf::from("packages/contracts/samples"),
        PathBuf::from,
    );
    match export(&dir).await {
        Ok(count) => {
            println!("wrote {count} contract samples to {}", dir.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("export-contract-samples: {error}");
            ExitCode::FAILURE
        }
    }
}
