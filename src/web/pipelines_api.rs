use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;

use crate::pipelines::{self, PipelineDef, PipelineStatus, SaveKind};

use super::AppState;

pub async fn list_pipelines(State(state): State<AppState>) -> Json<Vec<PipelineStatus>> {
    match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => {
            let statuses = pipelines::load_all_statuses(&conn).unwrap_or_default();
            Json(statuses)
        }
        Err(e) => {
            eprintln!("web: could not open database for pipelines: {e}");
            Json(Vec::new())
        }
    }
}

#[derive(Deserialize)]
pub struct UpdatePipelineRequest {
    pub enabled: Option<bool>,
    pub prompt_template: Option<String>,
    pub freshness_column: Option<String>,
    pub freshness_secs: Option<i64>,
    pub timeout_secs: Option<i64>,
    pub interval_secs: Option<i64>,
    pub save_kind: Option<String>,
    pub expose_columns: Option<Vec<String>>,
    pub include_previous: Option<bool>,
    pub workdir_suffix: Option<String>,
}

pub async fn update_pipeline(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdatePipelineRequest>,
) -> Result<Json<PipelineStatus>, (StatusCode, String)> {
    let conn = Connection::open(&state.db_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let existing = pipelines::load_def(&conn, &id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, format!("unknown pipeline: {id}")))?;

    if let Some(col) = &req.freshness_column {
        if !pipelines::is_valid_column(col) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("invalid freshness_column: {col}"),
            ));
        }
    }
    if let Some(cols) = &req.expose_columns {
        for col in cols {
            if !pipelines::is_valid_column(col) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("invalid expose_column: {col}"),
                ));
            }
        }
    }

    let save_kind = match &req.save_kind {
        Some(k) => SaveKind::parse(k)
            .ok_or((StatusCode::BAD_REQUEST, format!("invalid save_kind: {k}")))?,
        None => existing.save_kind,
    };

    let def = PipelineDef {
        id: existing.id,
        enabled: req.enabled.unwrap_or(existing.enabled),
        prompt_template: req.prompt_template.unwrap_or(existing.prompt_template),
        freshness_column: req.freshness_column.unwrap_or(existing.freshness_column),
        freshness_secs: req.freshness_secs.unwrap_or(existing.freshness_secs),
        timeout_secs: req.timeout_secs.unwrap_or(existing.timeout_secs),
        interval_secs: req.interval_secs.unwrap_or(existing.interval_secs),
        save_kind,
        expose_columns: req.expose_columns.unwrap_or(existing.expose_columns),
        include_previous: req.include_previous.unwrap_or(existing.include_previous),
        workdir_suffix: req.workdir_suffix.unwrap_or(existing.workdir_suffix),
    };

    pipelines::save_def(&conn, &def)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let statuses = pipelines::load_all_statuses(&conn)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let status = statuses.into_iter().find(|s| s.def.id == id).ok_or((
        StatusCode::INTERNAL_SERVER_ERROR,
        "lost after save".to_string(),
    ))?;
    Ok(Json(status))
}

pub async fn run_pipeline_now(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PipelineStatus>, (StatusCode, String)> {
    let conn = Connection::open(&state.db_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let exists = pipelines::load_def(&conn, &id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_some();
    if !exists {
        return Err((StatusCode::NOT_FOUND, format!("unknown pipeline: {id}")));
    }

    pipelines::reset_run(&conn, &id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let statuses = pipelines::load_all_statuses(&conn)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let status = statuses.into_iter().find(|s| s.def.id == id).ok_or((
        StatusCode::INTERNAL_SERVER_ERROR,
        "lost after reset".to_string(),
    ))?;
    Ok(Json(status))
}
