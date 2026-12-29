//! Login Flow v2 over HTTP (ADR 0017): the app starts a flow
//! (`POST /index.php/login/v2`), opens the returned browser URL
//! (`/login/v2/flow/{token}`, this server-rendered page) and polls
//! (`POST /index.php/login/v2/poll`) until the user has signed in and
//! confirmed the device. The poll that sees the grant issues a **new app
//! password** (ADR 0014) named after the device; the account password never
//! reaches the app.
//!
//! The page posts back to itself with the flow's nonce (rotated per step,
//! see `login_flow`); it sets no cookie, so a cross-site form cannot ride a
//! session, and the CSRF guard refuses cross-site posts anyway.

use axum::{
    Form, Json,
    extract::{FromRequest, OriginalUri, Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use sea_orm::{DatabaseConnection, EntityTrait};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::json;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::login_flow::{FlowError, FlowView, Poll, Stage, ago, device_name, flows, origin_key};
use crate::auth::{AuthError, app_password, basic, client_ip};
use crate::entity::user;
use crate::web::rate_limit::RateLimiter;
use crate::web::{AppState, internal};

/// The browser step that proves who grants the device access. Today the
/// account password (ADR 0013 verification and failure limits); an external
/// IdP (OIDC) is meant to become another variant — the flow around it does
/// not change.
#[derive(Debug, Clone, Copy)]
pub enum LoginStep {
    AccountPassword,
}

impl LoginStep {
    /// The step this server uses.
    pub fn configured() -> Self {
        Self::AccountPassword
    }

    /// The form fields the page renders for this step.
    fn template_name(self) -> &'static str {
        match self {
            Self::AccountPassword => "account_password",
        }
    }

    /// Identify the user from the submitted form.
    async fn verify(
        self,
        db: &DatabaseConnection,
        form: &FlowForm,
        ip: Option<&str>,
    ) -> Result<user::Model, AuthError> {
        match self {
            Self::AccountPassword => {
                let username = form.user.as_deref().unwrap_or_default();
                let password = form.password.as_ref().map(ExposeSecret::expose_secret);
                basic::authenticate(db, username, password.unwrap_or_default(), ip).await
            }
        }
    }
}

/// A post of the browser page.
#[derive(Debug, Deserialize)]
pub struct FlowForm {
    action: String,
    nonce: String,
    user: Option<String>,
    password: Option<SecretString>,
}

/// The poll body.
#[derive(Debug, Deserialize)]
pub struct PollForm {
    token: SecretString,
}

/// Flow starts per client IP and minute: each holds a slot of the bounded
/// store, so an anonymous client must not fill it.
fn start_limiter() -> &'static RateLimiter {
    static LIMITER: OnceLock<RateLimiter> = OnceLock::new();
    LIMITER.get_or_init(|| RateLimiter::new(10, Duration::from_secs(60)))
}

fn base_url(state: &AppState) -> &str {
    state.config.base_url.trim_end_matches('/')
}

/// `POST /index.php/login/v2` — start a flow.
pub async fn start(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let (mut parts, _) = request.into_parts();
    // No peer address only happens in-process (tests): nothing to key on.
    let ip = client_ip(&mut parts).await;
    if let Some(ip) = &ip
        && !start_limiter().check(&format!("ip:{}", origin_key(ip)))
    {
        return crate::web::rate_limited(start_limiter().window().as_secs()).into_response();
    }
    let agent = parts
        .headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let (login, poll) = match flows().start(device_name(agent), ip) {
        Ok(tokens) => tokens,
        Err(_) => {
            return (StatusCode::SERVICE_UNAVAILABLE, "Too many pending logins").into_response();
        }
    };
    let base = base_url(&state);
    Json(json!({
        "poll": {
            "token": poll.expose_secret(),
            "endpoint": format!("{base}/index.php/login/v2/poll"),
        },
        "login": format!("{base}/login/v2/flow/{login}"),
    }))
    .into_response()
}

/// `POST /index.php/login/v2/poll` — 404 until granted, then the
/// credentials, once.
pub async fn poll(State(state): State<Arc<AppState>>, Form(form): Form<PollForm>) -> Response {
    let not_ready = || (StatusCode::NOT_FOUND, Json(json!([]))).into_response();
    let Poll::Granted { user_id, device } = flows().poll(form.token.expose_secret()) else {
        return not_ready();
    };
    let owner = match user::Entity::find_by_id(user_id).one(&state.db).await {
        Ok(Some(u)) if u.enabled => u,
        Ok(_) => return not_ready(),
        Err(e) => return crate::web::ApiError::Db(e).into_response(),
    };
    let (_, token) = match app_password::create(&state.db, owner.id, device).await {
        Ok(created) => created,
        Err(AuthError::DbError(e)) => return crate::web::ApiError::Db(e).into_response(),
        Err(_) => return internal("Failed to generate app password").into_response(),
    };
    Json(json!({
        "server": base_url(&state),
        "loginName": owner.username,
        "appPassword": token.expose_secret(),
    }))
    .into_response()
}

/// `GET /login/v2/flow/{token}` — the page for the flow's stage. A flow
/// already authenticated is not continued here: its nonce went only to the
/// browser that signed in.
pub async fn page(
    State(state): State<Arc<AppState>>,
    Path(login): Path<String>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let Some(view) = flows().view(&login) else {
        return message(&state, StatusCode::NOT_FOUND, GONE);
    };
    match view.stage {
        Stage::Started => login_form(&state, uri.path(), &view, None),
        Stage::Authenticated { .. } => message(
            &state,
            StatusCode::OK,
            "Continue in the window where you signed in.",
        ),
        Stage::Granted { .. } => message(&state, StatusCode::OK, GRANTED),
    }
}

const GONE: &str = "This login link is invalid or has expired. Start again from the app.";
const GRANTED: &str = "Access granted. You can close this window and return to the app.";

/// `POST /login/v2/flow/{token}` — sign in, grant or cancel.
pub async fn submit(
    State(state): State<Arc<AppState>>,
    Path(login): Path<String>,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let ip = client_ip(&mut parts).await;
    let request = Request::from_parts(parts, body);
    let Ok(Form(form)) = Form::<FlowForm>::from_request(request, &state).await else {
        return message(&state, StatusCode::BAD_REQUEST, "Invalid form.");
    };
    let Some(view) = flows().view(&login) else {
        return message(&state, StatusCode::NOT_FOUND, GONE);
    };
    match form.action.as_str() {
        "login" => {
            if !flows().nonce_ok(&login, &form.nonce) {
                return message(&state, StatusCode::BAD_REQUEST, GONE);
            }
            let step = LoginStep::configured();
            let user = match step.verify(&state.db, &form, ip.as_deref()).await {
                Ok(user) => user,
                Err(e) => {
                    let (status, error) = login_error(&e);
                    let mut res = login_form(&state, uri.path(), &view, Some(error));
                    *res.status_mut() = status;
                    return res;
                }
            };
            match flows().authenticate(&login, &form.nonce, user.id, user.username.clone()) {
                Ok(nonce) => render(
                    &state,
                    StatusCode::OK,
                    minijinja::context! {
                        stage => "confirm",
                        action => uri.path(),
                        device => view.device,
                        origin => view.origin,
                        ago => ago(view.age),
                        username => user.username,
                        nonce,
                    },
                ),
                Err(e) => flow_error(&state, e),
            }
        }
        "grant" => match flows().grant(&login, &form.nonce) {
            Ok(()) => message(&state, StatusCode::OK, GRANTED),
            Err(e) => flow_error(&state, e),
        },
        "cancel" => match flows().cancel(&login, &form.nonce) {
            Ok(()) => message(&state, StatusCode::OK, "Cancelled. No access was granted."),
            Err(e) => flow_error(&state, e),
        },
        _ => message(&state, StatusCode::BAD_REQUEST, "Invalid form."),
    }
}

fn login_error(e: &AuthError) -> (StatusCode, &'static str) {
    match e {
        AuthError::RateLimited { .. } => (
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed attempts. Try again later.",
        ),
        AuthError::UserDisabled => (StatusCode::FORBIDDEN, "This account is disabled."),
        AuthError::DbError(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Server error."),
        _ => (StatusCode::UNAUTHORIZED, "Wrong username or password."),
    }
}

fn flow_error(state: &AppState, e: FlowError) -> Response {
    match e {
        FlowError::Gone => message(state, StatusCode::NOT_FOUND, GONE),
        _ => message(state, StatusCode::BAD_REQUEST, GONE),
    }
}

fn login_form(state: &AppState, action: &str, view: &FlowView, error: Option<&str>) -> Response {
    render(
        state,
        StatusCode::OK,
        minijinja::context! {
            stage => "login",
            step => LoginStep::configured().template_name(),
            action,
            device => &view.device,
            origin => &view.origin,
            ago => ago(view.age),
            nonce => &view.nonce,
            error,
        },
    )
}

fn message(state: &AppState, status: StatusCode, text: &str) -> Response {
    render(
        state,
        status,
        minijinja::context! { stage => "message", message => text },
    )
}

fn render(state: &AppState, status: StatusCode, ctx: minijinja::Value) -> Response {
    let html = state
        .jinja
        .get_template("login_flow.html")
        .and_then(|t| t.render(ctx));
    match html {
        Ok(html) => {
            let mut res = Html(html).into_response();
            *res.status_mut() = status;
            res.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            res
        }
        Err(e) => internal(format!("render login page: {e}")).into_response(),
    }
}
