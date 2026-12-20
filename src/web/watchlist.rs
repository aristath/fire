use axum::extract::{Query, State};
use axum::Json;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::broker::{Broker, SearchHit};
use crate::watchlist;

use super::{connect_broker, AppState};

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
}

#[derive(Serialize)]
pub struct SearchResponse {
    hits: Vec<SearchHit>,
    error: Option<String>,
}

pub async fn search_api(
    State(state): State<AppState>,
    Query(q): Query<SearchQuery>,
) -> Json<SearchResponse> {
    let pattern = q.q.trim();
    if pattern.chars().count() < 2 {
        return Json(SearchResponse {
            hits: Vec::new(),
            error: None,
        });
    }
    match connect_broker(&state).await {
        Ok(broker) => match broker.search(pattern).await {
            Ok(hits) => Json(SearchResponse { hits, error: None }),
            Err(e) => Json(SearchResponse {
                hits: Vec::new(),
                error: Some(e.to_string()),
            }),
        },
        Err(e) => Json(SearchResponse {
            hits: Vec::new(),
            error: Some(e),
        }),
    }
}

#[derive(Serialize)]
pub struct WatchlistResponse {
    conids: Vec<i32>,
    error: Option<String>,
}

pub async fn watchlist_api(State(state): State<AppState>) -> Json<WatchlistResponse> {
    let opened = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY);
    match opened {
        Ok(conn) => match watchlist::list(&conn) {
            Ok(conids) => Json(WatchlistResponse {
                conids,
                error: None,
            }),
            Err(e) => Json(WatchlistResponse {
                conids: Vec::new(),
                error: Some(e.to_string()),
            }),
        },
        Err(e) => Json(WatchlistResponse {
            conids: Vec::new(),
            error: Some(e.to_string()),
        }),
    }
}

#[derive(Deserialize)]
pub struct AddRequest {
    conid: i32,
}

#[derive(Serialize)]
pub struct AddResponse {
    added: bool,
    error: Option<String>,
}

pub async fn add_to_watchlist(
    State(state): State<AppState>,
    Json(req): Json<AddRequest>,
) -> Json<AddResponse> {
    let broker = match connect_broker(&state).await {
        Ok(b) => b,
        Err(e) => {
            return Json(AddResponse {
                added: false,
                error: Some(e),
            })
        }
    };
    let details = match broker.lookup_security(req.conid).await {
        Ok(d) => d,
        Err(e) => {
            return Json(AddResponse {
                added: false,
                error: Some(e.to_string()),
            })
        }
    };
    let mut conn = match Connection::open(&state.db_path) {
        Ok(c) => c,
        Err(e) => {
            return Json(AddResponse {
                added: false,
                error: Some(e.to_string()),
            })
        }
    };
    match watchlist::add(&mut conn, &details) {
        Ok(added) => Json(AddResponse { added, error: None }),
        Err(e) => Json(AddResponse {
            added: false,
            error: Some(e.to_string()),
        }),
    }
}
