use std::sync::Arc;

use axum::{
    Form, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::{
    store::{
        StoreError, WriteTx,
        account::oauth::{self, Approval, Client, ClientInput, Exchange, Grant},
    },
    web::{
        AppState,
        api::auth::SignedIn,
        error::ApiError,
        extract::{Json, Query},
    },
};

pub(super) const RESOURCE_METADATA: &str = "/.well-known/oauth-protected-resource/mcp";

pub(super) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/.well-known/oauth-authorization-server", get(server_metadata))
        .route("/.well-known/oauth-protected-resource", get(resource_metadata))
        .route(RESOURCE_METADATA, get(resource_metadata))
        .route("/oauth/register", post(register))
        .route("/oauth/token", post(token))
}

fn resource(state: &AppState) -> String {
    format!("{}/mcp", state.origin)
}

async fn server_metadata(State(state): State<Arc<AppState>>) -> axum::Json<Value> {
    let origin = &state.origin;
    axum::Json(json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
    }))
}

async fn resource_metadata(State(state): State<Arc<AppState>>) -> axum::Json<Value> {
    axum::Json(json!({
        "resource": resource(&state),
        "authorization_servers": [state.origin],
        "bearer_methods_supported": ["header"],
    }))
}

fn refusal(status: StatusCode, error: &str, description: impl Into<String>) -> Response {
    let body = json!({ "error": error, "error_description": description.into() });
    (status, [(header::CACHE_CONTROL, "no-store")], axum::Json(body)).into_response()
}

fn failure(e: StoreError) -> Response {
    tracing::error!("an OAuth request failed: {e}");
    refusal(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "internal server error",
    )
}

#[derive(Debug, Deserialize)]
struct Registration {
    redirect_uris: Vec<String>,
    client_name: Option<String>,
}

async fn register(
    State(state): State<Arc<AppState>>,
    registration: Result<axum::Json<Registration>, JsonRejection>,
) -> Response {
    let registration = match registration {
        Ok(axum::Json(registration)) => registration,
        Err(e) => return refusal(StatusCode::BAD_REQUEST, "invalid_client_metadata", e.body_text()),
    };
    let input = ClientInput {
        name: registration.client_name,
        redirect_uris: registration.redirect_uris,
    };
    let registered = async {
        let mut tx = WriteTx::begin(&state.db).await?;
        let client = oauth::register(&mut tx, &input).await?;
        tx.commit().await?;
        Ok(client)
    };
    match registered.await {
        Ok(client) => {
            let body = json!({
                "client_id": client.id,
                "client_name": client.name,
                "redirect_uris": client.redirect_uris,
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code"],
                "response_types": ["code"],
            });
            (
                StatusCode::CREATED,
                [(header::CACHE_CONTROL, "no-store")],
                axum::Json(body),
            )
                .into_response()
        }
        Err(StoreError::Invalid(fault)) => {
            let error = match fault.code {
                Some("oauth_redirect_uri") => "invalid_redirect_uri",
                _ => "invalid_client_metadata",
            };
            refusal(StatusCode::BAD_REQUEST, error, fault.message)
        }
        Err(StoreError::Conflict(fault)) => refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "temporarily_unavailable",
            fault.message,
        ),
        Err(e) => failure(e),
    }
}

#[derive(Debug, Deserialize)]
struct TokenRequest {
    grant_type: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    code_verifier: Option<String>,
}

async fn token(State(state): State<Arc<AppState>>, request: Result<Form<TokenRequest>, impl IntoResponse>) -> Response {
    let invalid = |description: &str| refusal(StatusCode::BAD_REQUEST, "invalid_request", description);
    let Ok(Form(request)) = request else {
        return invalid("the request is not a form");
    };
    match request.grant_type.as_deref() {
        Some("authorization_code") => {}
        Some(_) => {
            return refusal(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "only authorization_code is supported",
            );
        }
        None => return invalid("grant_type is required"),
    }
    let (Some(code), Some(redirect_uri), Some(client_id), Some(code_verifier)) = (
        request.code,
        request.redirect_uri,
        request.client_id,
        request.code_verifier,
    ) else {
        return invalid("code, redirect_uri, client_id and code_verifier are required");
    };
    let exchange = Exchange {
        client_id,
        code,
        redirect_uri,
        code_verifier,
    };
    let exchanged = async {
        let mut tx = WriteTx::begin(&state.db).await?;
        if oauth::client(&mut tx, &exchange.client_id).await?.is_none() {
            return Ok(Err(()));
        }
        let token = oauth::exchange(&mut tx, &exchange).await?;
        tx.commit().await?;
        Ok(Ok(token))
    };
    match exchanged.await {
        Ok(Ok(Some(token))) => {
            let body = json!({ "access_token": token, "token_type": "Bearer" });
            ([(header::CACHE_CONTROL, "no-store")], axum::Json(body)).into_response()
        }
        Ok(Ok(None)) => refusal(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "the code is unknown, expired or used, or does not match the request",
        ),
        Ok(Err(())) => refusal(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "the client is not registered",
        ),
        Err(e) => failure(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct AuthorizeRequest {
    client_id: Option<String>,
    redirect_uri: Option<String>,
    response_type: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    state: Option<String>,
    resource: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Approved {
    #[serde(flatten)]
    request: AuthorizeRequest,
    logbook_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Authorize {
    Ask {
        client_name: String,
        redirect_host: String,
        deny: String,
    },
    Redirect {
        redirect: String,
    },
}

struct Checked {
    client: Client,
    redirect_uri: String,
    fault: Option<(&'static str, &'static str)>,
}

impl Checked {
    fn back(&self, request: &AuthorizeRequest, pairs: &[(&str, &str)]) -> Result<String, ApiError> {
        let mut url = Url::parse(&self.redirect_uri).map_err(|e| ApiError::internal(e.to_string()))?;
        {
            let mut query = url.query_pairs_mut();
            for (name, value) in pairs {
                query.append_pair(name, value);
            }
            if let Some(state) = &request.state {
                query.append_pair("state", state);
            }
        }
        Ok(url.into())
    }
}

async fn check(state: &AppState, request: &AuthorizeRequest) -> Result<Checked, ApiError> {
    let unknown = || {
        ApiError::bad_request("the client is not registered here; add the server again in the client")
            .with("code", "oauth_client_unknown".into())
    };
    let client_id = request.client_id.as_deref().ok_or_else(unknown)?;
    let mut conn = state.db.acquire().await?;
    let client = oauth::client(&mut conn, client_id).await?.ok_or_else(unknown)?;
    let redirect_uri = match (&request.redirect_uri, client.redirect_uris.as_slice()) {
        (Some(uri), _) if client.allows(uri) => uri.clone(),
        (None, [only]) => only.clone(),
        _ => {
            return Err(ApiError::bad_request("the redirect URI is not one of the client's")
                .with("code", "oauth_redirect_uri".into()));
        }
    };
    let fault = if request.response_type.as_deref() != Some("code") {
        Some(("unsupported_response_type", "response_type must be code"))
    } else if request.code_challenge.is_none() || request.code_challenge_method.as_deref() != Some("S256") {
        Some(("invalid_request", "a code_challenge with the method S256 is required"))
    } else if request.resource.as_ref().is_some_and(|asked| *asked != resource(state)) {
        Some(("invalid_target", "resource is not this server's MCP endpoint"))
    } else {
        None
    };
    Ok(Checked {
        client,
        redirect_uri,
        fault,
    })
}

fn redirect_host(uri: &str) -> String {
    Url::parse(uri)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

pub async fn ask(
    State(state): State<Arc<AppState>>,
    _: SignedIn,
    Query(request): Query<AuthorizeRequest>,
) -> Result<Json<Authorize>, ApiError> {
    let checked = check(&state, &request).await?;
    Ok(Json(match checked.fault {
        Some((error, description)) => Authorize::Redirect {
            redirect: checked.back(&request, &[("error", error), ("error_description", description)])?,
        },
        None => Authorize::Ask {
            deny: checked.back(&request, &[("error", "access_denied")])?,
            redirect_host: redirect_host(&checked.redirect_uri),
            client_name: checked.client.name,
        },
    }))
}

pub async fn approve(
    State(state): State<Arc<AppState>>,
    SignedIn(user): SignedIn,
    Json(approved): Json<Approved>,
) -> Result<Json<Authorize>, ApiError> {
    let request = approved.request;
    let checked = check(&state, &request).await?;
    if let Some((error, description)) = checked.fault {
        return Ok(Json(Authorize::Redirect {
            redirect: checked.back(&request, &[("error", error), ("error_description", description)])?,
        }));
    }
    let approval = Approval {
        client_id: checked.client.id.clone(),
        redirect_uri: checked.redirect_uri.clone(),
        code_challenge: request.code_challenge.clone().unwrap_or_default(),
        logbook_ids: approved.logbook_ids,
    };
    let mut tx = WriteTx::begin(&state.db).await?;
    let code = oauth::approve(&mut tx, &user, &approval).await?;
    tx.commit().await?;
    Ok(Json(Authorize::Redirect {
        redirect: checked.back(&request, &[("code", &code)])?,
    }))
}

#[derive(Debug, Serialize)]
pub struct GrantBody {
    id: String,
    user_id: String,
    client_name: String,
    redirect_host: String,
    logbook_ids: Vec<String>,
    created_at: String,
    last_used_at: Option<String>,
}

impl From<Grant> for GrantBody {
    fn from(grant: Grant) -> GrantBody {
        GrantBody {
            redirect_host: redirect_host(&grant.redirect_uri),
            id: grant.id,
            user_id: grant.user_id,
            client_name: grant.client_name,
            logbook_ids: grant.logbook_ids,
            created_at: grant.created_at,
            last_used_at: grant.last_used_at,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct GrantsQuery {
    user_id: Option<String>,
}

pub async fn grants(
    State(state): State<Arc<AppState>>,
    SignedIn(user): SignedIn,
    Query(query): Query<GrantsQuery>,
) -> Result<Json<Vec<GrantBody>>, ApiError> {
    let user_id = query.user_id.as_deref().unwrap_or(user.user_id());
    let mut conn = state.db.acquire().await?;
    let grants = oauth::list(&mut conn, &user, user_id).await?;
    Ok(Json(grants.into_iter().map(GrantBody::from).collect()))
}

pub async fn revoke(
    State(state): State<Arc<AppState>>,
    SignedIn(user): SignedIn,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let mut tx = WriteTx::begin(&state.db).await?;
    oauth::revoke(&mut tx, &user, &id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use rstest::rstest;
    use tower::ServiceExt;

    use super::*;
    use crate::{
        store::account::oauth::tests::{CHALLENGE, REDIRECT, VERIFIER},
        web::testing::{Auth, Harness, ORIGIN},
    };

    async fn form(h: &Harness, pairs: &[(&str, &str)]) -> (StatusCode, Value) {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        let request = Request::post("/oauth/token")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap();
        let response = h.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn registered(h: &Harness) -> String {
        let client =
            json!({ "client_name": "Claude", "redirect_uris": [REDIRECT], "grant_types": ["authorization_code"] });
        let (status, body) = h.send("POST", "/oauth/register", Auth::Anonymous, Some(client)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["token_endpoint_auth_method"], "none");
        body["client_id"].as_str().unwrap().to_owned()
    }

    fn request(client_id: &str) -> Value {
        json!({
            "client_id": client_id,
            "redirect_uri": REDIRECT,
            "response_type": "code",
            "code_challenge": CHALLENGE,
            "code_challenge_method": "S256",
            "state": "a state&more",
            "resource": format!("{ORIGIN}/mcp"),
        })
    }

    fn query(request: &Value) -> String {
        let pairs = request
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k, v.as_str().unwrap()));
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        format!("/api/oauth/authorize?{query}")
    }

    fn parameters(redirect: &Value) -> Vec<(String, String)> {
        let url = Url::parse(redirect.as_str().unwrap()).unwrap();
        assert_eq!(&url[..url::Position::AfterPath], REDIRECT);
        url.query_pairs().into_owned().collect()
    }

    async fn approved(h: &Harness, session: &str, client_id: &str) -> String {
        let mut approval = request(client_id);
        approval["logbook_ids"] = json!([h.world.logbook.id]);
        let (status, body) = h
            .send("POST", "/api/oauth/authorize", Auth::Session(session), Some(approval))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let parameters = parameters(&body["redirect"]);
        assert_eq!(parameters[1], ("state".into(), "a state&more".into()));
        assert_eq!(parameters[0].0, "code");
        parameters[0].1.clone()
    }

    async fn token(h: &Harness, client_id: &str, code: &str) -> (StatusCode, Value) {
        form(
            h,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", REDIRECT),
                ("client_id", client_id),
                ("code_verifier", VERIFIER),
                ("resource", "https://log.example.com/mcp"),
            ],
        )
        .await
    }

    async fn tools(h: &Harness, token: &str) -> StatusCode {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "list_logbooks", "arguments": {} } });
        let headers = [
            ("accept", "application/json, text/event-stream"),
            ("host", "log.example.com"),
        ];
        let (status, _, body) = h
            .send_with("POST", "/mcp", Auth::Bearer(token), &headers, Some(body))
            .await;
        if status == StatusCode::OK {
            let text = body["result"]["content"][0]["text"].as_str().unwrap();
            let logbooks: Value = serde_json::from_str(text).unwrap();
            assert_eq!(logbooks[0]["id"], h.world.logbook.id);
        }
        status
    }

    #[tokio::test]
    async fn describes_itself() {
        let h = Harness::new().await;
        let (status, body) = h
            .send("GET", "/.well-known/oauth-authorization-server", Auth::Anonymous, None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["issuer"], ORIGIN);
        assert_eq!(body["authorization_endpoint"], format!("{ORIGIN}/oauth/authorize"));
        assert_eq!(body["token_endpoint"], format!("{ORIGIN}/oauth/token"));
        assert_eq!(body["registration_endpoint"], format!("{ORIGIN}/oauth/register"));
        assert_eq!(body["code_challenge_methods_supported"], json!(["S256"]));
        for path in ["/.well-known/oauth-protected-resource", RESOURCE_METADATA] {
            let (status, body) = h.send("GET", path, Auth::Anonymous, None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["resource"], format!("{ORIGIN}/mcp"));
            assert_eq!(body["authorization_servers"], json!([ORIGIN]));
        }
    }

    #[tokio::test]
    async fn authorizes_a_client_for_mcp_only() {
        let h = Harness::new().await;
        let session = h.session(&h.world.operator).await;
        let client_id = registered(&h).await;

        let asked = query(&request(&client_id));
        let (status, _) = h.send("GET", &asked, Auth::Anonymous, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, body) = h.send("GET", &asked, Auth::Session(&session), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["client_name"], &body["redirect_host"]),
            (&json!("Claude"), &json!("claude.example"))
        );
        assert_eq!(
            parameters(&body["deny"]),
            [
                ("error".into(), "access_denied".into()),
                ("state".into(), "a state&more".into())
            ]
        );

        let code = approved(&h, &session, &client_id).await;
        let (status, body) = token(&h, &client_id, &code).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["token_type"], "Bearer");
        assert!(body.get("expires_in").is_none() && body.get("refresh_token").is_none());
        let access_token = body["access_token"].as_str().unwrap();
        assert!(access_token.starts_with("HISLoat_"));
        let (status, body) = token(&h, &client_id, &code).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_grant"))
        );

        assert_eq!(tools(&h, access_token).await, StatusCode::OK);
        for path in [h.path(""), "/api/me".into(), "/api/logbooks".into()] {
            let (status, _) = h.send("GET", &path, Auth::Bearer(access_token), None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        }

        let (status, grants) = h.send("GET", "/api/oauth/grants", Auth::Session(&session), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(grants.as_array().unwrap().len(), 1);
        assert_eq!(
            (&grants[0]["client_name"], &grants[0]["redirect_host"]),
            (&json!("Claude"), &json!("claude.example"))
        );
        assert_eq!(grants[0]["logbook_ids"], json!([h.world.logbook.id]));
        assert!(grants[0]["last_used_at"].is_string());

        let outsider = h.session(&h.world.outsider).await;
        let grant = format!("/api/oauth/grants/{}", grants[0]["id"].as_str().unwrap());
        let (status, _) = h.send("DELETE", &grant, Auth::Session(&outsider), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = h.send("DELETE", &grant, Auth::Bearer(access_token), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let admin = h.session(&h.world.admin).await;
        let others = format!("/api/oauth/grants?user_id={}", h.world.operator.id);
        let (status, listed) = h.send("GET", &others, Auth::Session(&admin), None).await;
        assert_eq!((status, listed), (StatusCode::OK, grants));
        let (status, _) = h.send("DELETE", &grant, Auth::Session(&admin), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(tools(&h, access_token).await, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn loses_a_logbook_with_the_membership() {
        let h = Harness::new().await;
        let session = h.session(&h.world.operator).await;
        let client_id = registered(&h).await;
        let code = approved(&h, &session, &client_id).await;
        let (_, body) = token(&h, &client_id, &code).await;
        let access_token = body["access_token"].as_str().unwrap();
        sqlx::query("DELETE FROM memberships WHERE user_id = ?")
            .bind(&h.world.operator.id)
            .execute(&h.world.db)
            .await
            .unwrap();
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "list_stations", "arguments": { "logbook_id": h.world.logbook.id } } });
        let headers = [
            ("accept", "application/json, text/event-stream"),
            ("host", "log.example.com"),
        ];
        let (_, _, body) = h
            .send_with("POST", "/mcp", Auth::Bearer(access_token), &headers, Some(body))
            .await;
        assert_eq!(body["result"]["isError"], true, "{body}");
    }

    #[rstest]
    #[case("response_type", json!("token"), "unsupported_response_type")]
    #[case("code_challenge", Value::Null, "invalid_request")]
    #[case("code_challenge_method", json!("plain"), "invalid_request")]
    #[case("code_challenge_method", Value::Null, "invalid_request")]
    #[case("resource", json!("https://elsewhere.example/mcp"), "invalid_target")]
    #[tokio::test]
    async fn returns_a_fault_of_the_request_to_the_client(
        #[case] name: &str,
        #[case] value: Value,
        #[case] error: &str,
    ) {
        let h = Harness::new().await;
        let session = h.session(&h.world.operator).await;
        let mut request = request(&registered(&h).await);
        match value {
            Value::Null => request.as_object_mut().unwrap().remove(name),
            value => request.as_object_mut().unwrap().insert(name.into(), value),
        };
        let (status, body) = h.send("GET", &query(&request), Auth::Session(&session), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let returned = parameters(&body["redirect"]);
        assert_eq!(returned[0], ("error".into(), error.into()));
        assert_eq!(returned[2], ("state".into(), "a state&more".into()));

        request["logbook_ids"] = json!([h.world.logbook.id]);
        let (status, body) = h
            .send("POST", "/api/oauth/authorize", Auth::Session(&session), Some(request))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(parameters(&body["redirect"])[0], ("error".into(), error.into()));
    }

    #[rstest]
    #[case("client_id", json!("019a0a4e-6f2b-7c3d-8e4f-0123456789ab"), "oauth_client_unknown")]
    #[case("client_id", Value::Null, "oauth_client_unknown")]
    #[case("redirect_uri", json!("https://elsewhere.example/callback"), "oauth_redirect_uri")]
    #[tokio::test]
    async fn never_redirects_to_an_address_it_does_not_know(
        #[case] name: &str,
        #[case] value: Value,
        #[case] code: &str,
    ) {
        let h = Harness::new().await;
        let session = h.session(&h.world.operator).await;
        let mut request = request(&registered(&h).await);
        match value {
            Value::Null => request.as_object_mut().unwrap().remove(name),
            value => request.as_object_mut().unwrap().insert(name.into(), value),
        };
        let (status, body) = h.send("GET", &query(&request), Auth::Session(&session), None).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::BAD_REQUEST, &json!(code)),
            "{body}"
        );
        request["logbook_ids"] = json!([h.world.logbook.id]);
        let (status, body) = h
            .send("POST", "/api/oauth/authorize", Auth::Session(&session), Some(request))
            .await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::BAD_REQUEST, &json!(code)),
            "{body}"
        );
    }

    #[tokio::test]
    async fn refuses_logbooks_outside_the_users_memberships() {
        let h = Harness::new().await;
        let outsider = h.session(&h.world.outsider).await;
        let mut approval = request(&registered(&h).await);
        approval["logbook_ids"] = json!([h.world.logbook.id]);
        let (status, _) = h
            .send(
                "POST",
                "/api/oauth/authorize",
                Auth::Session(&outsider),
                Some(approval.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        approval["logbook_ids"] = json!([]);
        let (status, body) = h
            .send("POST", "/api/oauth/authorize", Auth::Session(&outsider), Some(approval))
            .await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::BAD_REQUEST, &json!("oauth_needs_logbook"))
        );
    }

    #[rstest]
    #[case(json!({ "redirect_uris": ["http://claude.example/callback"] }), "invalid_redirect_uri")]
    #[case(json!({ "redirect_uris": [] }), "invalid_redirect_uri")]
    #[case(json!({ "client_name": "Claude" }), "invalid_client_metadata")]
    #[tokio::test]
    async fn refuses_a_registration_it_cannot_keep(#[case] client: Value, #[case] error: &str) {
        let h = Harness::new().await;
        let (status, body) = h.send("POST", "/oauth/register", Auth::Anonymous, Some(client)).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::BAD_REQUEST, &json!(error)),
            "{body}"
        );
    }

    #[tokio::test]
    async fn refuses_token_requests_it_cannot_serve() {
        let h = Harness::new().await;
        let session = h.session(&h.world.operator).await;
        let client_id = registered(&h).await;
        let code = approved(&h, &session, &client_id).await;
        let complete = [
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", REDIRECT),
            ("client_id", client_id.as_str()),
            ("code_verifier", VERIFIER),
        ];

        let (status, body) = form(&h, &[("grant_type", "refresh_token")]).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::BAD_REQUEST, &json!("unsupported_grant_type"))
        );
        let (status, body) = form(&h, &complete[1..]).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_request"))
        );
        let (status, body) = form(&h, &complete[..4]).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_request"))
        );
        let mut unknown = complete;
        unknown[3].1 = "019a0a4e-6f2b-7c3d-8e4f-0123456789ab";
        let (status, body) = form(&h, &unknown).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::UNAUTHORIZED, &json!("invalid_client"))
        );

        let (status, body) = form(&h, &complete).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn wakes_no_stream_for_anonymous_requests() {
        let h = Harness::new().await;
        let mut writes = h.state.writes.subscribe();
        let client_id = registered(&h).await;
        token(&h, &client_id, "HISLoac_unknown").await;
        assert!(writes.try_recv().is_err());
    }
}
