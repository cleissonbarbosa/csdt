use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use std::sync::Arc;

use crate::application::access;
use crate::application::diff::{compare, Diff};
use crate::application::experiment::{Experiment, Trial};
use crate::application::limits::{Headroom, WeakPoints};
use crate::application::platforms::PlatformComparison;
use crate::application::preview::WorkspacePreview;
use crate::application::session::{SessionExport, SessionFile};
use crate::application::{ControlAction, EvaluateEngine, EvaluateInput, Loaded, ResetScope};
use crate::authorization::{
    CatalogAction, CatalogContextKey, CatalogPrincipal, CatalogResource, CatalogTenant,
};
use crate::domain::{
    AccessMatrix, AuthorizationDecision, AuthorizationExplanation, AuthorizationRequest,
    AuthzError, DataSource, EngineInfo, EngineKind, Incident, IncidentReport, IntegrationStatus,
    MetricsReport, PlaybackState, PolicyDecisionPoint, PolicyInfo, RecordingSummary, SavedSession,
    SavedSessions, Scenario, SecurityEvent, Severity, Topology, TopologySummary, WorkspaceCheck,
    WorkspaceProblem, WorkspaceStatus, SCHEMA_VERSION,
};
use crate::incidents::recordings::Recording;
use crate::incidents::Effect;
use crate::store::{self, StoreError, MAX_SAVED_SESSIONS};
use crate::workspace::inventory::Survey;
use crate::workspace::{
    self, bundle_of, sorting, surveys, Bundle, SortedFile, SourceFile, FORMAT_VERSION,
};

use super::error::ApiError;
use super::AppState;
use crate::application::PROTOCOL_VERSION;

type ApiResult<T> = Result<Json<T>, ApiError>;

/// Longest identifier accepted in a path or query parameter.
const MAX_ID_LEN: usize = 128;
const DEFAULT_EVENT_LIMIT: usize = 200;
const MAX_EVENT_LIMIT: usize = 1000;

/// Runs CPU-bound work where it does not hold up other requests: on the
/// blocking pool of the server. The in-browser engine has one thread and one
/// caller, so there it simply runs, as it does when the same engine is driven
/// natively without a runtime (its tests).
#[cfg(not(target_arch = "wasm32"))]
async fn off_the_workers<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ()> {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => runtime.spawn_blocking(work).await.map_err(|_| ()),
        Err(_) => Ok(work()),
    }
}

#[cfg(target_arch = "wasm32")]
async fn off_the_workers<T>(work: impl FnOnce() -> T) -> Result<T, ()> {
    Ok(work())
}

fn check_id(kind: &str, id: &str) -> Result<(), ApiError> {
    let valid = !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.' | b'>'));
    if valid {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!("invalid {kind}")))
    }
}

// -- reads ------------------------------------------------------------------

pub async fn health(State(state): State<AppState>) -> Json<Value> {
    let playback = state.service.playback();
    Json(json!({
        "status": "ok",
        "service": "aegis-server",
        "version": env!("CARGO_PKG_VERSION"),
        "schemaVersion": SCHEMA_VERSION,
        "protocolVersion": PROTOCOL_VERSION,
        "mode": "demo",
        "uptimeSeconds": state.started.elapsed().as_secs(),
        "topologyId": state.service.topology_id(),
        "tick": playback.tick,
        "authorizationEngine": state.service.assets().cedar.engine(),
    }))
}

pub async fn topology(State(state): State<AppState>) -> Json<Topology> {
    Json(state.service.topology())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopologiesResponse {
    active_id: String,
    topologies: Vec<TopologySummary>,
}

pub async fn topologies(State(state): State<AppState>) -> Json<TopologiesResponse> {
    Json(TopologiesResponse {
        active_id: state.service.topology_id(),
        topologies: state.service.topologies(),
    })
}

pub async fn metrics(State(state): State<AppState>) -> Json<MetricsReport> {
    Json(state.service.metrics())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventsQuery {
    #[serde(default)]
    after_seq: u64,
    limit: Option<usize>,
    node_id: Option<String>,
    min_severity: Option<Severity>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventsResponse {
    schema_version: &'static str,
    events: Vec<SecurityEvent>,
    playback: PlaybackState,
}

pub async fn events(
    State(state): State<AppState>,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> ApiResult<EventsResponse> {
    let Query(query) = query?;
    if let Some(node_id) = &query.node_id {
        check_id("nodeId", node_id)?;
    }
    let limit = query
        .limit
        .unwrap_or(DEFAULT_EVENT_LIMIT)
        .clamp(1, MAX_EVENT_LIMIT);
    Ok(Json(EventsResponse {
        schema_version: SCHEMA_VERSION,
        events: state.service.events(
            query.after_seq,
            limit,
            query.node_id.as_deref(),
            query.min_severity,
        ),
        playback: state.service.playback(),
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IncidentsResponse {
    schema_version: &'static str,
    incidents: Vec<Incident>,
}

pub async fn incidents(State(state): State<AppState>) -> Json<IncidentsResponse> {
    Json(IncidentsResponse {
        schema_version: SCHEMA_VERSION,
        incidents: state.service.incidents(),
    })
}

/// One incident of the timeline in use, read back from its record: where it
/// began, what the scenario prescribed, what followed in the model and how
/// it ended.
pub async fn incident_report(
    State(state): State<AppState>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<IncidentReport> {
    let Path(id) = id?;
    check_id("incident id", &id)?;
    Ok(Json(state.service.incident_report(&id)?))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenariosResponse {
    scenarios: Vec<Scenario>,
    active_scenario_id: Option<String>,
}

pub async fn scenarios(State(state): State<AppState>) -> Json<ScenariosResponse> {
    let snapshot = state.service.snapshot();
    Json(ScenariosResponse {
        scenarios: state.service.scenarios(),
        active_scenario_id: snapshot.incident.map(|i| i.scenario_id),
    })
}

pub async fn recordings(State(state): State<AppState>) -> Json<Vec<RecordingSummary>> {
    Json(state.service.recordings())
}

pub async fn providers(State(state): State<AppState>) -> Json<Vec<IntegrationStatus>> {
    Json(state.providers.statuses().await)
}

// -- providers --------------------------------------------------------------

pub async fn provider_connect(
    State(state): State<AppState>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Vec<IntegrationStatus>> {
    let Path(id) = id?;
    check_id("provider id", &id)?;
    state.providers.get(&id)?.connect().await?;
    Ok(Json(state.providers.statuses().await))
}

pub async fn provider_disconnect(
    State(state): State<AppState>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Vec<IntegrationStatus>> {
    let Path(id) = id?;
    check_id("provider id", &id)?;
    state.providers.get(&id)?.disconnect().await?;
    Ok(Json(state.providers.statuses().await))
}

// -- simulation control -----------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartScenarioBody {
    scenario_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlResponse {
    playback: PlaybackState,
}

pub async fn scenario_start(
    State(state): State<AppState>,
    body: Result<Json<StartScenarioBody>, JsonRejection>,
) -> ApiResult<ControlResponse> {
    let Json(body) = body?;
    check_id("scenarioId", &body.scenario_id)?;
    let playback = state.service.start_scenario(&body.scenario_id)?;
    Ok(Json(ControlResponse { playback }))
}

/// A fault to place by hand: one effect, in the format a scenario phase
/// writes it in.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InjectFaultBody {
    effect: Effect,
    #[serde(default)]
    ramp_ms: u64,
}

pub async fn fault_inject(
    State(state): State<AppState>,
    body: Result<Json<InjectFaultBody>, JsonRejection>,
) -> ApiResult<ControlResponse> {
    let Json(body) = body?;
    let playback = state.service.inject_fault(body.effect, body.ramp_ms)?;
    Ok(Json(ControlResponse { playback }))
}

/// Which faults to lift: what `effect` touches, or with none, all of them.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClearFaultsBody {
    #[serde(default)]
    effect: Option<Effect>,
}

pub async fn fault_clear(
    State(state): State<AppState>,
    body: Result<Json<ClearFaultsBody>, JsonRejection>,
) -> ApiResult<ControlResponse> {
    let Json(body) = body?;
    let playback = state.service.clear_faults(body.effect)?;
    Ok(Json(ControlResponse { playback }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResetBody {
    #[serde(default)]
    scope: ResetScope,
}

pub async fn scenario_reset(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> ApiResult<ControlResponse> {
    // The body is optional: an empty request resets the whole simulation.
    let scope = if body.iter().all(u8::is_ascii_whitespace) {
        ResetScope::default()
    } else {
        serde_json::from_slice::<ResetBody>(&body)
            .map_err(|e| ApiError::bad_request(format!("invalid reset request: {e}")))?
            .scope
    };
    let playback = state.service.reset(scope)?;
    Ok(Json(ControlResponse { playback }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ControlKind {
    Play,
    Pause,
    Step,
    Seek,
    SetSpeed,
    Replay,
    Live,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlBody {
    action: ControlKind,
    to_ms: Option<u64>,
    speed: Option<f64>,
}

impl ControlBody {
    /// Each action accepts exactly the parameters it needs and no others.
    fn into_action(self) -> Result<ControlAction, ApiError> {
        let plain = |action: ControlAction| {
            if self.to_ms.is_some() || self.speed.is_some() {
                Err(ApiError::bad_request("this action takes no parameters"))
            } else {
                Ok(action)
            }
        };
        match self.action {
            ControlKind::Play => plain(ControlAction::Play),
            ControlKind::Pause => plain(ControlAction::Pause),
            ControlKind::Step => plain(ControlAction::Step),
            ControlKind::Replay => plain(ControlAction::Replay),
            ControlKind::Live => plain(ControlAction::Live),
            ControlKind::Seek => match (self.to_ms, self.speed) {
                (Some(to_ms), None) => Ok(ControlAction::Seek { to_ms }),
                _ => Err(ApiError::bad_request(
                    "seek requires `toMs` and nothing else",
                )),
            },
            ControlKind::SetSpeed => match (self.speed, self.to_ms) {
                (Some(speed), None) if speed.is_finite() => Ok(ControlAction::SetSpeed { speed }),
                _ => Err(ApiError::bad_request(
                    "setSpeed requires a finite `speed` and nothing else",
                )),
            },
        }
    }
}

pub async fn playback_control(
    State(state): State<AppState>,
    body: Result<Json<ControlBody>, JsonRejection>,
) -> ApiResult<ControlResponse> {
    let Json(body) = body?;
    let playback = state.service.control(body.into_action()?)?;
    Ok(Json(ControlResponse { playback }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectTopologyBody {
    topology_id: String,
}

pub async fn topology_select(
    State(state): State<AppState>,
    body: Result<Json<SelectTopologyBody>, JsonRejection>,
) -> ApiResult<ControlResponse> {
    let Json(body) = body?;
    check_id("topologyId", &body.topology_id)?;
    let playback = state.service.select_topology(&body.topology_id)?;
    Ok(Json(ControlResponse { playback }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoadRecordingBody {
    recording_id: String,
}

pub async fn recording_load(
    State(state): State<AppState>,
    body: Result<Json<LoadRecordingBody>, JsonRejection>,
) -> ApiResult<ControlResponse> {
    let Json(body) = body?;
    check_id("recordingId", &body.recording_id)?;
    let service = state.service.clone();
    // Re-simulating a recording is CPU work; keep it off the async workers.
    let playback = off_the_workers(move || service.load_recording(&body.recording_id))
        .await
        .map_err(|()| internal("recording could not be loaded"))??;
    Ok(Json(ControlResponse { playback }))
}

// -- sessions and experiments -----------------------------------------------

/// The timeline in use as a seed and a command list: what reproduces it.
pub async fn session(State(state): State<AppState>) -> Json<SessionExport> {
    Json(state.service.session())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoadSessionBody {
    recording: Recording,
    /// Where to put the cursor. With one, the timeline waits there, paused.
    cursor_ms: Option<u64>,
}

/// Replaces the timeline with the one a session describes. It is simulated
/// again from its seed and commands: nothing in the body states an outcome.
pub async fn session_load(
    State(state): State<AppState>,
    body: Result<Json<LoadSessionBody>, JsonRejection>,
) -> ApiResult<ControlResponse> {
    let Json(body) = body?;
    let service = state.service.clone();
    let playback = off_the_workers(move || service.load_session(&body.recording, body.cursor_ms))
        .await
        .map_err(|()| internal("the session could not be loaded"))??;
    Ok(Json(ControlResponse { playback }))
}

/// The one thing the second run of a comparison does differently.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InterventionBody {
    effect: Effect,
    /// When to place it, counted from the start of the incident.
    at_ms: u64,
    #[serde(default)]
    ramp_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompareBody {
    scenario_id: String,
    intervention: InterventionBody,
}

/// Runs a scenario twice with the same seed, once as it is and once with
/// one fault placed, and reports both. The timeline in use is not touched.
pub async fn experiment_compare(
    State(state): State<AppState>,
    body: Result<Json<CompareBody>, JsonRejection>,
) -> ApiResult<Experiment> {
    let Json(body) = body?;
    check_id("scenarioId", &body.scenario_id)?;
    let service = state.service.clone();
    let experiment = off_the_workers(move || {
        service.compare_intervention(
            &body.scenario_id,
            body.intervention.effect,
            body.intervention.at_ms,
            body.intervention.ramp_ms,
        )
    })
    .await
    .map_err(|()| internal("the comparison could not be run"))??;
    Ok(Json(experiment))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrialBody {
    effect: Effect,
    #[serde(default)]
    ramp_ms: u64,
}

/// Tries one fault on the platform at rest and reports what the engine
/// recorded: which services left normal, in what order, and how far the
/// platform's figures went. The timeline in use is not touched.
pub async fn experiment_trial(
    State(state): State<AppState>,
    body: Result<Json<TrialBody>, JsonRejection>,
) -> ApiResult<Trial> {
    let Json(body) = body?;
    let service = state.service.clone();
    let trial = off_the_workers(move || service.try_fault(body.effect, body.ramp_ms))
        .await
        .map_err(|()| internal("the trial could not be run"))??;
    Ok(Json(trial))
}

/// A question that takes no figures: it is asked of the platform in use.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NothingBody {}

/// How many times its ordinary demand the platform in use takes before an
/// objective is missed: a fixed ladder of multiples, narrowed between the
/// last that held and the first that did not, each a run of its own. The
/// timeline in use is not touched.
pub async fn experiment_headroom(
    State(state): State<AppState>,
    body: Result<Json<NothingBody>, JsonRejection>,
) -> ApiResult<Headroom> {
    let Json(NothingBody {}) = body?;
    let service = state.service.clone();
    let headroom = off_the_workers(move || service.find_headroom())
        .await
        .map_err(|()| internal("the limit could not be looked for"))??;
    Ok(Json(headroom))
}

/// Every service of the platform in use taken out in turn, as a trial takes
/// one out, with what left normal each time. The timeline in use is not
/// touched.
pub async fn experiment_weak_points(
    State(state): State<AppState>,
    body: Result<Json<NothingBody>, JsonRejection>,
) -> ApiResult<WeakPoints> {
    let Json(NothingBody {}) = body?;
    let service = state.service.clone();
    let points = off_the_workers(move || service.find_weak_points())
        .await
        .map_err(|()| internal("the services could not be tried"))??;
    Ok(Json(points))
}

// -- workspace --------------------------------------------------------------

pub async fn workspace(State(state): State<AppState>) -> Json<WorkspaceStatus> {
    Json(status_of(&state, &state.service.loaded()))
}

/// The status of files in use, with what only the API knows: whether an
/// import is kept in a database, and what start-up could not open again.
fn status_of(state: &AppState, loaded: &Loaded) -> WorkspaceStatus {
    let mut status = loaded.status(state.config.import_enabled);
    status.kept = state.storage.store().is_some();
    status.restore_problem = state.storage.restore_problem();
    status
}

/// The files in use as one bundle, to save, edit and import again.
pub async fn workspace_export(State(state): State<AppState>) -> ApiResult<Bundle> {
    bundle_of(&state.service.loaded().sources)
        .map(Json)
        .map_err(|_| internal("the files in use could not be written out"))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportBody {
    files: Vec<SourceFile>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceResponse {
    workspace: WorkspaceStatus,
    playback: PlaybackState,
}

fn internal(message: &'static str) -> ApiError {
    ApiError::new(
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        message,
    )
}

fn import_allowed(state: &AppState) -> Result<(), ApiError> {
    if state.config.import_enabled {
        Ok(())
    } else {
        Err(ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            "import_disabled",
            "importing is switched off on this server (AEGIS_IMPORT)",
        ))
    }
}

/// Why uploaded files were not turned into something to run on.
enum ImportFailure {
    /// The files are not a valid workspace; the problem is theirs.
    Invalid(WorkspaceProblem),
    Api(ApiError),
}

impl From<ImportFailure> for ApiError {
    fn from(failure: ImportFailure) -> Self {
        match failure {
            ImportFailure::Api(error) => error,
            ImportFailure::Invalid(problem) => Self::new(
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_workspace",
                match problem.path {
                    Some(path) => format!("{path}: {}", problem.message),
                    None => problem.message,
                },
            ),
        }
    }
}

/// Sorts, parses and compiles uploaded files over what the server started
/// with, exactly as start-up does with a directory. Nothing is applied.
async fn build_import(state: &AppState, files: Vec<SourceFile>) -> Result<Loaded, ImportFailure> {
    if files.is_empty() {
        return Err(ImportFailure::Api(ApiError::bad_request(
            "no files were sent",
        )));
    }
    let base = Arc::clone(&state.service.initial().sources);
    // Parsing policies and compiling topologies is CPU work; keep it off the
    // async workers.
    off_the_workers(move || workspace::build_import(files, base.as_ref().clone()))
        .await
        .map_err(|()| ImportFailure::Api(internal("the files could not be checked")))?
        .map_err(ImportFailure::Invalid)
}

/// A check, and beside it what each cloud inventory among the files holds
/// to choose from, and the part of a workspace each file is read as. Both
/// are there whether or not the files are valid: a selection that is no
/// platform is put right by choosing again, and a file that went to the
/// wrong part is the first thing to see.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCheckResponse {
    #[serde(flatten)]
    check: WorkspaceCheck,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    inventories: Vec<Survey>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sorted: Vec<SortedFile>,
}

/// Says what applying the files would give, or what is wrong with them.
pub async fn workspace_check(
    State(state): State<AppState>,
    body: Result<Json<ImportBody>, JsonRejection>,
) -> ApiResult<WorkspaceCheckResponse> {
    import_allowed(&state)?;
    let Json(body) = body?;
    // Reading an inventory is CPU work like the rest of the check.
    let files = body.files.clone();
    let (inventories, sorted) = off_the_workers(move || (surveys(&files), sorting(&files)))
        .await
        .map_err(|()| internal("the files could not be checked"))?;
    let check = match build_import(&state, body.files).await {
        Ok(loaded) => WorkspaceCheck {
            valid: true,
            workspace: Some(WorkspaceStatus {
                kept: state.storage.store().is_some(),
                ..loaded.status(true)
            }),
            problem: None,
        },
        Err(ImportFailure::Invalid(problem)) => WorkspaceCheck {
            valid: false,
            workspace: None,
            problem: Some(problem),
        },
        Err(ImportFailure::Api(error)) => return Err(error),
    };
    Ok(Json(WorkspaceCheckResponse {
        check,
        inventories,
        sorted,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffResponse {
    /// Whether Cedar decides anything differently: a catalogued request, a
    /// scenario flow or a cell of the access matrix.
    decisions_changed: bool,
    diff: Diff,
}

/// What Cedar would decide differently under the uploaded files, compared
/// with what is in use. Both sides are built the way start-up builds them
/// and every answer on either is Cedar's. Nothing is applied.
pub async fn workspace_diff(
    State(state): State<AppState>,
    body: Result<Json<ImportBody>, JsonRejection>,
) -> ApiResult<WorkspaceDiffResponse> {
    import_allowed(&state)?;
    let Json(body) = body?;
    let candidate = build_import(&state, body.files).await?;
    let base = state.service.assets();
    let diff = off_the_workers(move || compare(&base, &candidate.assets))
        .await
        .map_err(|()| internal("the files could not be compared"))??;
    Ok(Json(WorkspaceDiffResponse {
        decisions_changed: diff.decisions_changed(),
        diff,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlatformsBody {
    files: Vec<SourceFile>,
    scenario_id: String,
    /// Which platform of the files to run on, when they describe several.
    #[serde(default)]
    topology_id: Option<String>,
}

/// Runs one scenario on the platform in use and on the one the uploaded
/// files describe, from the same seed, and reports both with what the two
/// descriptions state differently. The files are built the way an import
/// builds them; nothing is applied and the timeline in use is not touched.
pub async fn experiment_platforms(
    State(state): State<AppState>,
    body: Result<Json<PlatformsBody>, JsonRejection>,
) -> ApiResult<PlatformComparison> {
    import_allowed(&state)?;
    let Json(body) = body?;
    check_id("scenarioId", &body.scenario_id)?;
    if let Some(id) = &body.topology_id {
        check_id("topologyId", id)?;
    }
    let candidate = build_import(&state, body.files).await?;
    let service = state.service.clone();
    let comparison = off_the_workers(move || {
        service.compare_platforms(&candidate, &body.scenario_id, body.topology_id.as_deref())
    })
    .await
    .map_err(|()| internal("the comparison could not be run"))??;
    Ok(Json(comparison))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewBody {
    files: Vec<SourceFile>,
    /// Which platform of the files to run, when they describe several.
    #[serde(default)]
    topology_id: Option<String>,
}

/// One platform the uploaded files describe, at rest: the one named or the
/// one they open on, run with nothing started and nothing placed on a
/// timeline of its own from the server's seed. The answer is its topology
/// and snapshot at the end of the run and the topology as it was read. The
/// files are built the way an import builds them; nothing is applied and the
/// timeline in use is not touched.
pub async fn workspace_preview(
    State(state): State<AppState>,
    body: Result<Json<PreviewBody>, JsonRejection>,
) -> ApiResult<WorkspacePreview> {
    import_allowed(&state)?;
    let Json(body) = body?;
    if let Some(id) = &body.topology_id {
        check_id("topologyId", id)?;
    }
    let candidate = build_import(&state, body.files).await?;
    let service = state.service.clone();
    let preview =
        off_the_workers(move || service.preview_platform(&candidate, body.topology_id.as_deref()))
            .await
            .map_err(|()| internal("the files could not be previewed"))??;
    Ok(Json(preview))
}

fn apply(state: &AppState, loaded: Loaded) -> Json<WorkspaceResponse> {
    // A later sync to a connected agent uploads what the engine now holds.
    state.providers.cedar_agent().set_store(
        loaded.assets.cedar.documents(),
        loaded.assets.cedar.entities_json().clone(),
    );
    // Whatever start-up could not open again has been replaced.
    state.storage.set_restore_problem(None);
    let workspace = status_of(state, &loaded);
    let playback = state.service.replace(loaded);
    Json(WorkspaceResponse {
        workspace,
        playback,
    })
}

/// Keeps the files of an import in the database, or forgets the one kept,
/// before what is in use changes: when the database cannot do it, nothing
/// changes. Without a database there is nothing to do.
async fn keep(state: &AppState, files: Option<Vec<SourceFile>>) -> Result<(), ApiError> {
    if state.storage.store().is_none() {
        return Ok(());
    }
    let storage = Arc::clone(&state.storage);
    off_the_workers(move || {
        let Some(store) = storage.store() else {
            return Ok(());
        };
        match files {
            Some(files) => store.keep_import(&Bundle {
                format_version: FORMAT_VERSION,
                files,
            }),
            None => store.forget_import(),
        }
    })
    .await
    .map_err(|()| internal("the database could not be written"))?
    .map_err(stored)
}

/// Replaces the topologies, scenarios and policies in use with the uploaded
/// files. Without a database they are held in memory only and a restart
/// returns to what the server was started with; with one they are kept and
/// opened again.
pub async fn workspace_import(
    State(state): State<AppState>,
    body: Result<Json<ImportBody>, JsonRejection>,
) -> ApiResult<WorkspaceResponse> {
    import_allowed(&state)?;
    let Json(body) = body?;
    let kept = state.storage.store().is_some().then(|| body.files.clone());
    let loaded = build_import(&state, body.files).await?;
    if let Some(files) = kept {
        keep(&state, Some(files)).await?;
    }
    tracing::info!(
        replaced = ?loaded.replaced,
        topologies = loaded.assets.worlds.len(),
        "workspace imported"
    );
    Ok(apply(&state, loaded))
}

/// Returns to what the server was started with, and forgets a kept import.
pub async fn workspace_reset(State(state): State<AppState>) -> ApiResult<WorkspaceResponse> {
    import_allowed(&state)?;
    keep(&state, None).await?;
    Ok(apply(&state, state.service.initial().clone()))
}

// -- saved sessions ---------------------------------------------------------

/// What the database could not do, as the API says it.
fn stored(error: StoreError) -> ApiError {
    match error {
        StoreError::Full(message) => {
            ApiError::new(axum::http::StatusCode::CONFLICT, "storage_full", message)
        }
        error => {
            tracing::error!(%error, "database");
            ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "storage_failed",
                error.to_string(),
            )
        }
    }
}

fn storage_enabled(state: &AppState) -> Result<(), ApiError> {
    if state.storage.store().is_some() {
        return Ok(());
    }
    Err(ApiError::new(
        axum::http::StatusCode::FORBIDDEN,
        "storage_disabled",
        state.storage.problem().unwrap_or_else(|| {
            "this server has no database to keep sessions in (AEGIS_DATABASE)".to_string()
        }),
    ))
}

fn saved_list(state: &AppState, sessions: Vec<SavedSession>) -> SavedSessions {
    SavedSessions {
        enabled: state.storage.store().is_some(),
        problem: state.storage.problem(),
        limit: MAX_SAVED_SESSIONS,
        sessions,
    }
}

async fn read_saved(state: &AppState) -> Result<SavedSessions, ApiError> {
    if state.storage.store().is_none() {
        return Ok(saved_list(state, Vec::new()));
    }
    let storage = Arc::clone(&state.storage);
    let sessions =
        off_the_workers(move || storage.store().map_or(Ok(Vec::new()), |s| s.sessions()))
            .await
            .map_err(|()| internal("the database could not be read"))?
            .map_err(stored)?;
    Ok(saved_list(state, sessions))
}

/// The sessions saved on this server, newest first. Without a database, an
/// empty list that says so.
pub async fn saved_sessions(State(state): State<AppState>) -> ApiResult<SavedSessions> {
    read_saved(&state).await.map(Json)
}

/// One saved session's file, to open as a file is opened.
pub async fn saved_session(
    State(state): State<AppState>,
    id: Result<Path<u64>, PathRejection>,
) -> ApiResult<SessionFile> {
    storage_enabled(&state)?;
    let Path(id) = id.map_err(|_| ApiError::bad_request("invalid session id"))?;
    let storage = Arc::clone(&state.storage);
    off_the_workers(move || storage.store().map_or(Ok(None), |s| s.session(id)))
        .await
        .map_err(|()| internal("the database could not be read"))?
        .map_err(stored)?
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("no session is saved with id {id}")))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveSessionBody {
    name: String,
    session: SessionFile,
}

/// Saves a session file under a name. It is checked as opening it would
/// check it: the recording as a session, and the files it carries as an
/// import, built and then dropped. Nothing is applied.
pub async fn saved_session_save(
    State(state): State<AppState>,
    body: Result<Json<SaveSessionBody>, JsonRejection>,
) -> ApiResult<SavedSession> {
    storage_enabled(&state)?;
    let Json(body) = body?;
    let name = store::session_name(&body.name).map_err(ApiError::bad_request)?;
    let session = body.session;
    session.validate().map_err(|message| {
        ApiError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_session",
            message,
        )
    })?;
    if let Some(bundle) = &session.workspace {
        // A platform that could not be imported could not be opened.
        import_allowed(&state)?;
        build_import(&state, bundle.files.clone()).await?;
    }
    let storage = Arc::clone(&state.storage);
    let saved = off_the_workers(move || match storage.store() {
        Some(store) => store.save_session(&name, &session),
        None => Err(StoreError::Database("there is no database".to_string())),
    })
    .await
    .map_err(|()| internal("the database could not be written"))?
    .map_err(stored)?;
    tracing::info!(id = saved.id, bytes = saved.bytes, "session saved");
    Ok(Json(saved))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteSessionBody {
    id: u64,
}

/// Deletes a saved session and answers with those left.
pub async fn saved_session_delete(
    State(state): State<AppState>,
    body: Result<Json<DeleteSessionBody>, JsonRejection>,
) -> ApiResult<SavedSessions> {
    storage_enabled(&state)?;
    let Json(DeleteSessionBody { id }) = body?;
    let storage = Arc::clone(&state.storage);
    let deleted =
        off_the_workers(move || storage.store().map_or(Ok(false), |s| s.delete_session(id)))
            .await
            .map_err(|()| internal("the database could not be written"))?
            .map_err(stored)?;
    if !deleted {
        return Err(ApiError::not_found(format!(
            "no session is saved with id {id}"
        )));
    }
    read_saved(&state).await.map(Json)
}

// -- authorization ----------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineAvailability {
    #[serde(flatten)]
    engine: EngineInfo,
    available: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizationCatalogResponse {
    engines: Vec<EngineAvailability>,
    policies: Vec<PolicyInfo>,
    tenants: Vec<CatalogTenant>,
    principals: Vec<CatalogPrincipal>,
    actions: Vec<CatalogAction>,
    resources: Vec<CatalogResource>,
    context_keys: Vec<CatalogContextKey>,
    /// Share of simulated baseline authorization traffic Cedar denies.
    baseline_deny_fraction: f64,
    data_source: DataSource,
}

pub async fn authorization_catalog(
    State(state): State<AppState>,
) -> Json<AuthorizationCatalogResponse> {
    let assets = state.service.assets();
    let catalog = &assets.catalog;
    Json(AuthorizationCatalogResponse {
        engines: vec![
            EngineAvailability {
                engine: assets.cedar.engine(),
                available: true,
            },
            EngineAvailability {
                engine: state.providers.cedar_agent().engine(),
                available: state.providers.cedar_agent().is_connected(),
            },
        ],
        policies: assets.cedar.policies(),
        tenants: catalog.tenants.clone(),
        principals: catalog.principals.clone(),
        actions: catalog.actions.clone(),
        resources: catalog.resources.clone(),
        context_keys: catalog.context_keys.clone(),
        baseline_deny_fraction: assets.decisions.baseline_deny_fraction,
        data_source: DataSource::Synthetic,
    })
}

pub async fn authorization_decisions(
    State(state): State<AppState>,
) -> Json<Vec<AuthorizationDecision>> {
    Json(state.service.decisions())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvaluateBody {
    principal: String,
    action: String,
    resource: String,
    #[serde(default)]
    context: serde_json::Map<String, Value>,
    #[serde(default)]
    disabled_policies: Vec<String>,
    #[serde(default)]
    engine: EvaluateEngine,
}

pub async fn authorization_evaluate(
    State(state): State<AppState>,
    body: Result<Json<EvaluateBody>, JsonRejection>,
) -> ApiResult<AuthorizationDecision> {
    let Json(body) = body?;
    if body.disabled_policies.len() > MAX_DISABLED_POLICIES {
        return Err(ApiError::bad_request("too many disabled policies"));
    }
    let input = EvaluateInput {
        request: AuthorizationRequest {
            principal: body.principal,
            action: body.action,
            resource: body.resource,
            context: body.context,
        },
        disabled_policies: body.disabled_policies,
    };
    match body.engine {
        EvaluateEngine::Embedded => Ok(Json(state.service.evaluate_embedded(input)?)),
        EvaluateEngine::CedarAgent => {
            state.service.validate_evaluation(&input)?;
            if !input.disabled_policies.is_empty() {
                // The agent's own policy store is authoritative; AEGIS cannot
                // switch individual policies off inside it.
                return Err(AuthzError::InvalidRequest {
                    field: "disabledPolicies",
                    message: "not supported when evaluating with cedar-agent".into(),
                }
                .into());
            }
            let agent = state.providers.cedar_agent();
            let (outcome, micros) = agent.is_authorized(&input.request).await?;
            debug_assert_eq!(agent.engine().kind, EngineKind::CedarAgent);
            Ok(Json(state.service.record_decision(
                input,
                outcome,
                agent.engine(),
                micros,
                DataSource::Live,
            )))
        }
    }
}

/// Most policies a caller may switch off for one question.
const MAX_DISABLED_POLICIES: usize = 32;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExplainBody {
    principal: String,
    action: String,
    resource: String,
    #[serde(default)]
    context: serde_json::Map<String, Value>,
    #[serde(default)]
    disabled_policies: Vec<String>,
}

/// One request taken policy by policy. It is the embedded engine that is
/// asked, and nothing is recorded: no event, no decision in the list, no
/// path on the model.
pub async fn authorization_explain(
    State(state): State<AppState>,
    body: Result<Json<ExplainBody>, JsonRejection>,
) -> ApiResult<AuthorizationExplanation> {
    let Json(body) = body?;
    if body.disabled_policies.len() > MAX_DISABLED_POLICIES {
        return Err(ApiError::bad_request("too many disabled policies"));
    }
    let input = EvaluateInput {
        request: AuthorizationRequest {
            principal: body.principal,
            action: body.action,
            resource: body.resource,
            context: body.context,
        },
        disabled_policies: body.disabled_policies,
    };
    state.service.validate_evaluation(&input)?;
    let assets = state.service.assets();
    Ok(Json(access::explain(&assets, &input)?))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MatrixBody {
    #[serde(default)]
    context: serde_json::Map<String, Value>,
    #[serde(default)]
    disabled_policies: Vec<String>,
}

/// Who may do what under one context: every request the catalogue describes,
/// asked of the embedded engine. Nothing is recorded.
pub async fn authorization_matrix(
    State(state): State<AppState>,
    body: Result<Json<MatrixBody>, JsonRejection>,
) -> ApiResult<AccessMatrix> {
    let Json(body) = body?;
    if body.disabled_policies.len() > MAX_DISABLED_POLICIES {
        return Err(ApiError::bad_request("too many disabled policies"));
    }
    let assets = state.service.assets();
    // Up to a few thousand evaluations: CPU work, kept off the async workers.
    let matrix =
        off_the_workers(move || access::matrix(&assets, body.context, body.disabled_policies))
            .await
            .map_err(|()| internal("the access matrix could not be worked out"))??;
    Ok(Json(matrix))
}
