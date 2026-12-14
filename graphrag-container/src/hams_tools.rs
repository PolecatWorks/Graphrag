use hams::error::HamsError as InnerHamsError;
use hams::hams::Hams;
use hams::probe::manual::Manual as ProbeManual;
use hams::watcher::{SecretWatcher, SecretWatcherHandle};
use std::sync::Arc;
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tracing::info;

#[derive(Debug, Error)]
pub enum HamsError {
    #[error("Failed to register HaMS shutdown closure: {0}")]
    RegisterShutdownClosure(#[source] InnerHamsError),
    #[error("Failed to register HaMS secret watcher: {0}")]
    RegisterSecretWatcher(#[source] InnerHamsError),
    #[error("Failed to start HaMS: {0}")]
    StartFailed(#[source] InnerHamsError),
}

pub struct HamsHarness {
    pub hams: Hams,
    pub ready_signal: ProbeManual,
    pub secret_watcher_handle: Option<SecretWatcherHandle>,
}

impl HamsHarness {
    pub async fn init(
        mut hams: Hams,
        secret_watcher: Option<SecretWatcher>,
        ct: CancellationToken,
    ) -> Result<Self, HamsError> {
        let ready_signal = ProbeManual::new("db-connected", false);

        hams.ready_insert(Arc::new(ready_signal.clone()));

        let secret_watcher_handle = match secret_watcher {
            Some(watcher) => Some(
                hams.register_secret_watcher(watcher)
                    .map_err(HamsError::RegisterSecretWatcher)?,
            ),
            None => None,
        };

        let ct_clone = ct.clone();
        hams.register_shutdown_closure(move || {
            info!("HaMS shutdown callback triggered, cancelling application token");
            ct_clone.cancel();
        })
        .map_err(HamsError::RegisterShutdownClosure)?;

        hams.start().map_err(HamsError::StartFailed)?;

        Ok(Self {
            hams,
            ready_signal,
            secret_watcher_handle,
        })
    }
}
