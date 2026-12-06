//! AEGIS server.
//!
//! Layering, innermost first:
//!
//! * [`domain`] — versioned data contracts and ports. No I/O.
//! * [`simulation`] / [`incidents`] — the deterministic engine, its timeline
//!   and the declarative incident scenarios. No I/O.
//! * [`authorization`] — embedded Cedar policy decision point.
//! * [`integrations`] — adapters for explicitly configured local instances of
//!   public projects.
//! * [`application`] — use cases; owns the single mutable timeline.
//! * [`workspace`] — reads an operator's own topologies, scenarios and
//!   policies from a directory, once, at start-up.
//! * [`store`] — the optional database: the last import and the sessions
//!   saved by name, kept across restarts.
//! * [`api`] — HTTP and WebSocket shell.
//! * [`config`] — environment configuration.

pub mod api;
pub mod application;
pub mod authorization;
pub mod clock;
pub mod config;
pub mod domain;
pub mod incidents;
pub mod integrations;
pub mod simulation;
pub mod store;
pub mod workspace;

use std::sync::Arc;

use api::AppState;
#[cfg(not(target_arch = "wasm32"))]
use api::Limits;
use application::{BootstrapError, Loaded, SimulationService};
use clock::Instant;
use config::Config;
#[cfg(not(target_arch = "wasm32"))]
use domain::WorkspaceOrigin;
use integrations::ProviderRegistry;
use store::Storage;

#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error(transparent)]
    Bootstrap(#[from] BootstrapError),
    #[cfg(not(target_arch = "wasm32"))]
    #[error("building the HTTP client: {0}")]
    HttpClient(#[from] reqwest::Error),
    #[error("workspace: {0}")]
    Workspace(#[from] workspace::WorkspaceError),
    #[error("configuration: {0}")]
    Config(config::ConfigError),
    #[cfg(not(target_arch = "wasm32"))]
    #[error("database {path}: {error}")]
    Store {
        path: String,
        error: store::StoreError,
    },
}

/// What the page gives the engine in the browser to keep things in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineDatabase<'a> {
    /// Nothing: the engine keeps nothing, and says nothing about it.
    None,
    /// The image of the database the page kept ([`store::Store::take_image`]),
    /// empty for a new one.
    Image(&'a [u8]),
    /// The page has no database to give, for the reason it states.
    Refused(&'a str),
}

/// Builds the application state of an engine with no network and no file
/// system: the bundled fixtures, the default configuration, and only the
/// providers that need neither. This is what runs in the browser; time is
/// advanced by whoever holds it, through [`SimulationService::advance`].
///
/// With a database, the files kept from the last import are opened again
/// exactly as [`build_state`] opens them on the server. An image that cannot
/// be opened is never replaced: the engine keeps nothing and says why.
pub fn build_offline_state(
    seed: u64,
    database: OfflineDatabase<'_>,
) -> Result<AppState, StartupError> {
    let mut config = Config::from_lookup(|_| None).map_err(StartupError::Config)?;
    config.seed = seed;
    let storage = match database {
        OfflineDatabase::None => Storage::none(),
        OfflineDatabase::Refused(reason) => Storage::refused(reason.to_string()),
        OfflineDatabase::Image(image) => match store::Store::from_image(image) {
            Ok(store) => Storage::with(store),
            Err(error) => Storage::refused(format!(
                "the database kept in this browser cannot be opened: {error}"
            )),
        },
    };
    let loaded = Loaded::bundled()?;
    let restored = restore_import(&storage, &loaded, config.import_enabled);
    let service = SimulationService::new(loaded, seed);
    if let Some(kept) = restored {
        service.replace(kept);
    }
    Ok(AppState {
        service,
        providers: Arc::new(ProviderRegistry::offline()),
        config: Arc::new(config),
        storage: Arc::new(storage),
        #[cfg(not(target_arch = "wasm32"))]
        limits: Arc::new(Limits::default()),
        started: Instant::now(),
    })
}

/// Builds the shared application state. Does not start the scheduler; call
/// [`SimulationService::spawn`] for that.
#[cfg(not(target_arch = "wasm32"))]
pub fn build_state(config: Config) -> Result<AppState, StartupError> {
    let loaded = match &config.workspace {
        Some(path) => {
            let read = workspace::load(path)?;
            tracing::info!(
                workspace = %path.display(),
                replaced = ?read.replaced,
                ignored = read.ignored.len(),
                "workspace loaded"
            );
            read.build(WorkspaceOrigin::Startup)?
        }
        None => Loaded::bundled()?,
    };
    let storage = match &config.database {
        Some(path) => {
            let opened = store::Store::open(path).map_err(|error| StartupError::Store {
                path: path.display().to_string(),
                error,
            })?;
            tracing::info!(database = %path.display(), "database opened");
            Storage::with(opened)
        }
        None => Storage::none(),
    };
    let restored = restore_import(&storage, &loaded, config.import_enabled);
    let providers = Arc::new(ProviderRegistry::new(
        &config.integrations,
        loaded.assets.cedar.documents(),
        loaded.assets.cedar.entities_json().clone(),
    )?);
    let service = SimulationService::new(loaded, config.seed);
    if let Some(kept) = restored {
        // What the import route does when it applies files.
        providers.cedar_agent().set_store(
            kept.assets.cedar.documents(),
            kept.assets.cedar.entities_json().clone(),
        );
        service.replace(kept);
    }
    Ok(AppState {
        service,
        providers,
        config: Arc::new(config),
        storage: Arc::new(storage),
        limits: Arc::new(Limits::default()),
        started: Instant::now(),
    })
}

/// The files a database kept from the last import, built over what the
/// server started with exactly as the import route builds them. When they
/// cannot be opened again the server starts on its own files and says why,
/// in the log and in the workspace status; the files stay kept until
/// another import or a reset replaces them. The engine in the browser does
/// the same with the database the page kept.
fn restore_import(storage: &Storage, initial: &Loaded, import_enabled: bool) -> Option<Loaded> {
    let store = storage.store()?;
    let refused = |reason: String| {
        tracing::warn!(%reason, "the kept import was not opened again");
        storage.set_restore_problem(Some(reason));
        None
    };
    let bundle = match store.kept_import() {
        Ok(Some(bundle)) => bundle,
        Ok(None) => return None,
        Err(error) => return refused(error.to_string()),
    };
    if !import_enabled {
        return refused(
            "importing is switched off on this server (AEGIS_IMPORT), so the files kept from the last import were not opened"
                .to_string(),
        );
    }
    if bundle.format_version != workspace::FORMAT_VERSION {
        return refused(format!(
            "the files kept from the last import are in workspace format {}; this version of AEGIS reads format {}",
            bundle.format_version,
            workspace::FORMAT_VERSION
        ));
    }
    match workspace::build_import(bundle.files, initial.sources.as_ref().clone()) {
        Ok(kept) => {
            tracing::info!(replaced = ?kept.replaced, "the kept import was opened again");
            Some(kept)
        }
        Err(problem) => refused(match problem.path {
            Some(path) => format!("{path}: {}", problem.message),
            None => problem.message,
        }),
    }
}
