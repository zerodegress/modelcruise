use modelcruise_core::sources_config::SourceEntry;
use modelcruise_sources::sources::{SourceSummary, SourcesError};

use crate::{AppError, Service, is_valid_identifier};

impl Service {
    pub async fn list_sources(&self) -> Result<Vec<SourceSummary>, AppError> {
        modelcruise_sources::sources::list_sources(self.store())
            .await
            .map_err(map_sources_error)
    }

    pub async fn add_source(&self, entry: SourceEntry) -> Result<SourceSummary, AppError> {
        modelcruise_sources::sources::add_source(self.store(), entry)
            .await
            .map_err(map_sources_error)
    }

    pub async fn update_source(&self, id: &str) -> Result<SourceSummary, AppError> {
        if !is_valid_identifier(id) {
            return Err(AppError::NotFound(format!("source `{id}` not found")));
        }
        modelcruise_sources::sources::update_source(self.store(), id)
            .await
            .map_err(map_sources_error)
    }

    pub async fn remove_source(&self, id: &str) -> Result<SourceSummary, AppError> {
        if !is_valid_identifier(id) {
            return Err(AppError::NotFound(format!("source `{id}` not found")));
        }
        modelcruise_sources::sources::remove_source(self.store(), id)
            .await
            .map_err(map_sources_error)
    }
}

fn map_sources_error(error: SourcesError) -> AppError {
    let message = error.to_string();
    match error {
        SourcesError::AlreadyExists { .. } => AppError::Conflict(message),
        SourcesError::NotFound { .. } => AppError::NotFound(message),
        SourcesError::Invalid { .. } => AppError::Invalid(message),
        SourcesError::Git { .. } => AppError::Upstream(message),
        SourcesError::Read { .. } | SourcesError::Cache { .. } => AppError::Internal(message),
    }
}
