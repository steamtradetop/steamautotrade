//! Embedded local Web service (open source).
//! Binds to 127.0.0.1 only: account data and cookies stay on the user's machine.
//! Exposes account CRUD and a login trigger that calls the shared `steam-login` algorithm.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use steam_login::{PrintLogger, SteamLogin};
use tower_http::services::ServeDir;

use crate::store::{AccountView, LocalAccountStore};

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    pub store: Arc<LocalAccountStore>,
}

#[derive(Debug, Deserialize)]
pub struct AddAccountInput {
    pub suser: String,
    pub pwd: String,
    pub sda: String,
}

/// API message envelope.
#[derive(serde::Serialize)]
pub struct ApiMsg {
    pub ok: bool,
    pub message: String,
}

fn msg(ok: bool, message: impl Into<String>) -> Json<ApiMsg> {
    Json(ApiMsg { ok, message: message.into() })
}

pub fn router(store: Arc<LocalAccountStore>) -> Router {
    let state = AppState { store };
    Router::new()
        .route("/", get(index))
        .route("/api/accounts", get(list_accounts).post(add_account))
        .route("/api/accounts/:id", axum::routing::delete(delete_account))
        .route("/api/accounts/:id/login", post(login_account))
        .nest_service("/static", ServeDir::new("static"))
        .with_state(state)
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

async fn list_accounts(State(st): State<AppState>) -> Result<Json<Vec<AccountView>>, Response> {
    match st.store.list() {
        Ok(list) => Ok(Json(list)),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e).into_response()),
    }
}

async fn add_account(
    State(st): State<AppState>,
    Json(input): Json<AddAccountInput>,
) -> Response {
    match st.store.add(&input.suser, &input.pwd, &input.sda) {
        Ok(_) => msg(true, "account added").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

async fn delete_account(
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> Response {
    match st.store.delete(id) {
        Ok(_) => msg(true, "account deleted").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    }
}

/// Trigger a login for one account. Returns the safe outcome (token lengths only, never values).
async fn login_account(
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> Response {
    let suser = match st.store.suser_by_id(id) {
        Ok(s) => s,
        Err(e) => return (StatusCode::BAD_REQUEST, msg(false, e)).into_response(),
    };

    let logger = Arc::new(PrintLogger);
    let login = SteamLogin::new(st.store.clone(), logger);
    match login.login(&suser).await {
        Ok(outcome) => {
            let body = serde_json::json!({
                "ok": true,
                "message": "login successful, cookie saved locally",
                "steamid": outcome.steamid,
                "access_token_len": outcome.access_token_len,
                "refresh_token_len": outcome.refresh_token_len,
                "cookie_updated": outcome.cookie_updated,
            });
            Json(body).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, msg(false, format!("login failed: {}", e))).into_response(),
    }
}
