use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use http_body_util::BodyExt;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorCode, Implementation, JsonObject,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use serde_json::{Map, Value, json};
use tower::ServiceExt;
use url::form_urlencoded;
use uuid::Uuid;

use crate::{
    domain::qso::QsoId,
    web::{
        AppState,
        api::auth::{Audience, Caller},
        error::ApiError,
        oauth::RESOURCE_METADATA,
    },
};

const INSTRUCTIONS: &str = "The QSO log of an amateur radio station. A Logbook holds QSOs, Stations (the places \
    and callsigns operated from) and Instruments (rigs and antennas). QSO fields are ADIF fields under their ADIF \
    names, with values as ADIF strings: QSO_DATE is YYYYMMDD and TIME_ON is HHMM or HHMMSS, both UTC; FREQ is in \
    MHz. Start with list_logbooks.";

const QUERY: &str = "A query is terms separated by spaces, all of which must hold; a comma lists alternatives, a \
    value with spaces is quoted with \", and a leading - negates a term. Terms: call:JA1* (wildcards * and ?), \
    base:JA1XYZ (the call without prefixes and suffixes), band:40m,20m, mode:SSB, contest:ID, \
    date:2026-10-18 or date:2026-10-01..2026-10-19 or date:>=2026-10-18 (UTC), freq:14.0..14.35 (MHz), pwr:<=5 \
    (watts), station:name, station-id:ID, instrument:name, instrument-id:ID, park:JP-0012, dxcc:339, sent:R,Q and \
    rcvd:Y,V (QSL_SENT and QSL_RCVD), lotw-sent:, lotw-rcvd:, eqsl-sent:, eqsl-rcvd:, has:FIELD and no:FIELD (an \
    ADIF field is present or absent), adif.FIELD:value (any ADIF field), and bare words, which match the call, \
    NAME, QTH or COMMENT. Example: call:JA1* band:40m,20m -mode:FT8 date:2026-10-01..";

pub(super) type Service = StreamableHttpService<Mcp, NeverSessionManager>;

pub(super) fn service(api: Router) -> Service {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .disable_allowed_hosts();
    StreamableHttpService::new(
        move || Ok(Mcp { api: api.clone() }),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

pub(super) async fn bearer_only(State(state): State<Arc<AppState>>, mut request: Request, next: Next) -> Response {
    match Caller::of_bearer(&state, request.headers(), Audience::Mcp).await {
        Ok(caller) => {
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        Err(e) => {
            let mut response = ApiError::from(e).into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                let challenge = format!("Bearer resource_metadata=\"{}{RESOURCE_METADATA}\"", state.origin);
                if let Ok(challenge) = HeaderValue::from_str(&challenge) {
                    response.headers_mut().insert(header::WWW_AUTHENTICATE, challenge);
                }
            }
            response
        }
    }
}

#[derive(Clone)]
pub(super) struct Mcp {
    api: Router,
}

struct Call {
    method: Method,
    path: String,
    if_match: Option<i64>,
    body: Option<Value>,
}

impl Call {
    fn get(path: String) -> Call {
        Call {
            method: Method::GET,
            path,
            if_match: None,
            body: None,
        }
    }
}

struct Arguments(JsonObject);

impl Arguments {
    fn text(&self, name: &str) -> Result<Option<&str>, ErrorData> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(invalid(format!("{name} must be a string"))),
        }
    }

    fn required(&self, name: &str) -> Result<&str, ErrorData> {
        self.text(name)?.ok_or_else(|| invalid(format!("{name} is required")))
    }

    fn id(&self, name: &str) -> Result<String, ErrorData> {
        let id = self.required(name)?;
        Uuid::parse_str(id)
            .map(|id| id.to_string())
            .map_err(|_| invalid(format!("{name} must be an ID as the list and search tools return it")))
    }

    fn revision(&self) -> Result<i64, ErrorData> {
        self.0
            .get("revision")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid("revision is required: the revision of the QSO as last read"))
    }

    fn fields(&self) -> Result<Map<String, Value>, ErrorData> {
        match self.0.get("fields") {
            None | Some(Value::Null) => Ok(Map::new()),
            Some(Value::Object(fields)) if fields.values().all(Value::is_string) => Ok(fields.clone()),
            Some(_) => Err(invalid(
                "fields must be an object of ADIF field names and string values",
            )),
        }
    }

    fn logbook(&self, suffix: &str) -> Result<String, ErrorData> {
        Ok(format!("/api/logbooks/{}{suffix}", self.id("logbook_id")?))
    }

    fn qso(&self) -> Result<String, ErrorData> {
        self.logbook(&format!("/qsos/{}", self.id("qso_id")?))
    }

    fn query(&self, path: String, names: &[(&str, &str)]) -> Result<String, ErrorData> {
        let mut query = form_urlencoded::Serializer::new(String::new());
        for (argument, parameter) in names {
            match self.0.get(*argument) {
                None | Some(Value::Null) => {}
                Some(Value::String(text)) => {
                    query.append_pair(parameter, text);
                }
                Some(Value::Number(number)) => {
                    query.append_pair(parameter, &number.to_string());
                }
                Some(_) => return Err(invalid(format!("{argument} must be a string or a number"))),
            }
        }
        Ok(format!("{path}?{}", query.finish()))
    }
}

fn invalid(message: impl Into<String>) -> ErrorData {
    ErrorData::invalid_params(message.into(), None)
}

fn caller(context: &RequestContext<RoleServer>) -> Result<Caller, ErrorData> {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<Caller>())
        .cloned()
        .ok_or_else(|| ErrorData::internal_error("the request carries no caller", None))
}

impl Mcp {
    async fn send(&self, caller: &Caller, call: Call) -> Result<(StatusCode, Value), ErrorData> {
        let internal = |e: String| ErrorData::internal_error(e, None);
        let mut request = Request::builder().method(call.method).uri(call.path);
        if let Some(revision) = call.if_match {
            request = request.header(header::IF_MATCH, format!("\"{revision}\""));
        }
        let body = match call.body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let mut request = request.body(body).map_err(|e| internal(e.to_string()))?;
        request.extensions_mut().insert(caller.clone());
        let Ok(response) = self.api.clone().oneshot(request).await;
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(|e| internal(e.to_string()))?
            .to_bytes();
        let body = serde_json::from_slice(&bytes).map_err(|e| internal(e.to_string()))?;
        Ok((status, body))
    }

    async fn call(&self, caller: &Caller, name: &str, arguments: Arguments) -> Result<(StatusCode, Value), ErrorData> {
        let call = match name {
            "list_logbooks" => Call::get("/api/logbooks".into()),
            "list_stations" => Call::get(arguments.logbook("/stations")?),
            "list_instruments" => Call::get(arguments.logbook("/instruments")?),
            "search_qsos" => Call::get(arguments.query(
                arguments.logbook("/qsos")?,
                &[
                    ("query", "q"),
                    ("sort", "sort"),
                    ("limit", "limit"),
                    ("cursor", "cursor"),
                ],
            )?),
            "get_qso" => Call::get(arguments.qso()?),
            "lookup" => {
                arguments.required("call")?;
                Call::get(arguments.query(
                    arguments.logbook("/lookup")?,
                    &[
                        ("call", "call"),
                        ("band", "band"),
                        ("mode", "mode"),
                        ("qso_date", "qso_date"),
                        ("time_on", "time_on"),
                    ],
                )?)
            }
            "create_qso" => Call {
                method: Method::POST,
                path: arguments.logbook("/qsos")?,
                if_match: None,
                body: Some(json!({
                    "id": QsoId::generate().to_string(),
                    "station_id": arguments.required("station_id")?,
                    "instrument_id": arguments.text("instrument_id")?,
                    "fields": arguments.fields()?,
                })),
            },
            "update_qso" => {
                let path = arguments.qso()?;
                let revision = arguments.revision()?;
                let (status, current) = self.send(caller, Call::get(path.clone())).await?;
                if !status.is_success() {
                    return Ok((status, current));
                }
                let mut fields = current["fields"].as_object().cloned().unwrap_or_default();
                for (name, value) in arguments.fields()? {
                    fields.insert(name.to_ascii_uppercase(), value);
                }
                let station_id = match arguments.text("station_id")? {
                    Some(station_id) => station_id.into(),
                    None => current["station_id"].clone(),
                };
                let instrument_id = match arguments.0.get("instrument_id") {
                    None => current["instrument_id"].clone(),
                    Some(_) => arguments.text("instrument_id")?.into(),
                };
                Call {
                    method: Method::PUT,
                    path,
                    if_match: Some(revision),
                    body: Some(json!({ "station_id": station_id, "instrument_id": instrument_id, "fields": fields })),
                }
            }
            "delete_qso" => Call {
                method: Method::DELETE,
                path: arguments.qso()?,
                if_match: Some(arguments.revision()?),
                body: None,
            },
            _ => return Err(invalid(format!("{name} is not a tool"))),
        };
        self.send(caller, call).await
    }
}

fn schema(properties: Value, required: &[&str]) -> JsonObject {
    let Value::Object(schema) = json!({ "type": "object", "properties": properties, "required": required }) else {
        unreachable!("an object literal is an object")
    };
    schema
}

fn tools() -> Vec<Tool> {
    let logbook_id = json!({ "type": "string", "description": "The ID of the Logbook, from list_logbooks." });
    let qso_id = json!({ "type": "string", "description": "The ID of the QSO." });
    let revision = json!({
        "type": "integer",
        "description": "The revision of the QSO as last read. If the QSO has changed since, nothing is written \
            and the current QSO is returned as `current`.",
    });
    let reading = || ToolAnnotations::new().read_only(true).open_world(false);
    let writing = |destructive| {
        ToolAnnotations::new()
            .read_only(false)
            .destructive(destructive)
            .open_world(false)
    };
    vec![
        Tool::new(
            "list_logbooks",
            "List the Logbooks this connection reaches: {id, name, role, area_field, ...}. `area_field`, when \
             set, names the ADIF field this Logbook uses for area codes and its label.",
            schema(json!({}), &[]),
        )
        .with_annotations(reading()),
        Tool::new(
            "list_stations",
            "List the Stations of a Logbook: {id, name, callsign, fields, archived_at, favorite}. A new QSO needs \
             the ID of one that is not archived; its callsign and MY_* fields are filled into the QSO.",
            schema(json!({ "logbook_id": logbook_id }), &["logbook_id"]),
        )
        .with_annotations(reading()),
        Tool::new(
            "list_instruments",
            "List the Instruments of a Logbook: {id, name, my_rig, my_antenna, tx_pwr, fields, archived_at, \
             favorite}. A QSO may name one, whose values are filled into it.",
            schema(json!({ "logbook_id": logbook_id }), &["logbook_id"]),
        )
        .with_annotations(reading()),
        Tool::new(
            "search_qsos",
            format!(
                "Search the QSOs of a Logbook that are not deleted. Returns {{qsos, next, total}}: pass `next` \
                 as `cursor` with the same query and sort for the following page; `total` counts every match \
                 and comes with the first page only. {QUERY}"
            ),
            schema(
                json!({
                    "logbook_id": logbook_id,
                    "query": { "type": "string", "description": "The search query; every QSO without one." },
                    "sort": {
                        "type": "string",
                        "enum": ["-time", "time", "call", "-call"],
                        "description": "Newest first (-time, the default), oldest first, or by callsign.",
                    },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "100 by default." },
                    "cursor": { "type": "string", "description": "`next` of the previous page." },
                }),
                &["logbook_id"],
            ),
        )
        .with_annotations(reading()),
        Tool::new(
            "get_qso",
            "Read one QSO, deleted or not: {id, station_id, instrument_id, revision, fields, deleted_at, ...}.",
            schema(
                json!({ "logbook_id": logbook_id, "qso_id": qso_id }),
                &["logbook_id", "qso_id"],
            ),
        )
        .with_annotations(reading()),
        Tool::new(
            "lookup",
            "Look a callsign up before logging it: its DXCC entity, continent and zones, what earlier QSOs with \
             it in this Logbook recorded (NAME, GRIDSQUARE, QTH and so on, their count and the latest), and, \
             given band, mode, qso_date and time_on, the QSOs a new one would duplicate.",
            schema(
                json!({
                    "logbook_id": logbook_id,
                    "call": { "type": "string", "description": "The callsign." },
                    "band": { "type": "string", "description": "The ADIF band, such as 40m." },
                    "mode": { "type": "string", "description": "The ADIF mode, such as CW." },
                    "qso_date": { "type": "string", "description": "YYYYMMDD, UTC." },
                    "time_on": { "type": "string", "description": "HHMM or HHMMSS, UTC." },
                }),
                &["logbook_id", "call"],
            ),
        )
        .with_annotations(reading()),
        Tool::new(
            "create_qso",
            "Log a new QSO. CALL, QSO_DATE (YYYYMMDD, UTC), TIME_ON (HHMM or HHMMSS, UTC), BAND and MODE are \
             required in `fields`; the Station's and Instrument's values, OPERATOR and the DXCC entity and zones \
             of CALL are filled in for fields left out. Returns {qso, warnings}; a warning such as \
             possible_duplicate never refuses the QSO, so report it.",
            schema(
                json!({
                    "logbook_id": logbook_id,
                    "station_id": { "type": "string", "description": "A Station from list_stations." },
                    "instrument_id": { "type": "string", "description": "An Instrument from list_instruments." },
                    "fields": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "ADIF fields by name, such as {\"CALL\": \"JA1XYZ\", \"RST_SENT\": \"599\"}.",
                    },
                }),
                &["logbook_id", "station_id", "fields"],
            ),
        )
        .with_annotations(writing(false)),
        Tool::new(
            "update_qso",
            "Change fields of a QSO. Only the fields given change: a value replaces the field and an empty \
             string removes it. Returns {qso, warnings}.",
            schema(
                json!({
                    "logbook_id": logbook_id,
                    "qso_id": qso_id,
                    "revision": revision,
                    "fields": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "The ADIF fields to change; an empty string removes a field.",
                    },
                    "station_id": {
                        "type": "string",
                        "description": "Move the QSO to another Station, which fills in that Station's values.",
                    },
                    "instrument_id": {
                        "type": ["string", "null"],
                        "description": "Set another Instrument, or null for none.",
                    },
                }),
                &["logbook_id", "qso_id", "revision"],
            ),
        )
        .with_annotations(writing(true)),
        Tool::new(
            "delete_qso",
            "Delete a QSO. It disappears from searches; get_qso still returns it with `deleted_at` set.",
            schema(
                json!({ "logbook_id": logbook_id, "qso_id": qso_id, "revision": revision }),
                &["logbook_id", "qso_id", "revision"],
            ),
        )
        .with_annotations(writing(true)),
    ]
}

impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("jl1his-logger", env!("CARGO_PKG_VERSION")).with_title("JL1HIS Logger"),
            )
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            tools: tools(),
            ..ListToolsResult::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let caller = caller(&context)?;
        let arguments = Arguments(request.arguments.unwrap_or_default());
        let (succeeded, body) = match self.call(&caller, &request.name, arguments).await {
            Ok((status, body)) => (status.is_success(), body),
            Err(e) if e.code == ErrorCode::INVALID_PARAMS => (false, json!({ "error": e.message })),
            Err(e) => return Err(e),
        };
        let content = vec![ContentBlock::text(body.to_string())];
        Ok(match succeeded {
            true => CallToolResult::success(content),
            false => CallToolResult::error(content),
        }
        .into())
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderMap;
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;
    use crate::web::{
        Written,
        testing::{Auth, Harness},
    };

    const HEADERS: [(&str, &str); 2] = [
        ("accept", "application/json, text/event-stream"),
        ("host", "log.example.com"),
    ];

    async fn rpc(h: &Harness, auth: Auth<'_>, method: &str, params: Value) -> (StatusCode, HeaderMap, Value) {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        h.send_with("POST", "/mcp", auth, &HEADERS, Some(body)).await
    }

    async fn tool(h: &Harness, token: &str, name: &str, arguments: Value) -> (bool, Value) {
        let params = json!({ "name": name, "arguments": arguments });
        let (status, _, body) = rpc(h, Auth::Bearer(token), "tools/call", params).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let result = &body["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: {body}"));
        (
            !result["isError"].as_bool().unwrap(),
            serde_json::from_str(text).unwrap(),
        )
    }

    async fn ok(h: &Harness, token: &str, name: &str, arguments: Value) -> Value {
        let (succeeded, body) = tool(h, token, name, arguments).await;
        assert!(succeeded, "{name}: {body}");
        body
    }

    async fn refused(h: &Harness, token: &str, name: &str, arguments: Value) -> Value {
        let (succeeded, body) = tool(h, token, name, arguments).await;
        assert!(!succeeded, "{name}: {body}");
        body
    }

    fn fields(call: &str) -> Value {
        json!({ "call": call, "QSO_DATE": "20261022", "TIME_ON": "1200", "BAND": "40m", "MODE": "CW", "NAME": "Taro" })
    }

    #[tokio::test]
    async fn takes_a_bearer_token_and_nothing_else() {
        let h = Harness::new().await;
        let session = h.session(&h.world.operator).await;
        let unknown = format!("{}{}", crate::store::OAUTH_TOKEN_PREFIX, "0".repeat(64));
        for auth in [Auth::Anonymous, Auth::Session(&session), Auth::Bearer(&unknown)] {
            let (status, headers, _) = rpc(&h, auth, "tools/list", json!({})).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                headers[header::WWW_AUTHENTICATE],
                "Bearer resource_metadata=\"https://log.example.com/.well-known/oauth-protected-resource/mcp\""
            );
        }

        let token = h.token(&h.world.operator, &[&h.world.logbook.id]).await;
        let (status, headers, _) = h.send_with("GET", "/mcp", Auth::Bearer(&token), &HEADERS, None).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");

        let foreign = [HEADERS[0], HEADERS[1], ("origin", "https://elsewhere.example")];
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
        let (status, _, _) = h
            .send_with("POST", "/mcp", Auth::Bearer(&token), &foreign, Some(body))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn introduces_itself_and_lists_its_tools() {
        let h = Harness::new().await;
        let token = h.token(&h.world.operator, &[&h.world.logbook.id]).await;
        let client = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        });
        let (status, headers, body) = rpc(&h, Auth::Bearer(&token), "initialize", client).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(headers.get("mcp-session-id").is_none());
        assert_eq!(body["result"]["serverInfo"]["name"], "jl1his-logger");
        assert!(body["result"]["capabilities"]["tools"].is_object());

        let (_, _, body) = rpc(&h, Auth::Bearer(&token), "tools/list", json!({})).await;
        let tools = body["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "list_logbooks",
                "list_stations",
                "list_instruments",
                "search_qsos",
                "get_qso",
                "lookup",
                "create_qso",
                "update_qso",
                "delete_qso"
            ]
        );
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            let writes = ["create_qso", "update_qso", "delete_qso"].contains(&name);
            assert_eq!(tool["annotations"]["readOnlyHint"], !writes, "{name}");
            assert_eq!(
                tool["annotations"]["destructiveHint"].as_bool().unwrap_or(false),
                ["update_qso", "delete_qso"].contains(&name),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn reads_and_edits_qsos() {
        let h = Harness::new().await;
        let logbook_id = h.world.logbook.id.as_str();
        let token = h.token(&h.world.operator, &[logbook_id]).await;
        let mut writes = h.state.writes.subscribe();

        let logbooks = ok(&h, &token, "list_logbooks", json!({})).await;
        assert_eq!(logbooks[0]["id"], logbook_id);
        let stations = ok(&h, &token, "list_stations", json!({ "logbook_id": logbook_id })).await;
        assert_eq!(stations[0]["id"], h.station.id);
        let instruments = ok(&h, &token, "list_instruments", json!({ "logbook_id": logbook_id })).await;
        assert_eq!(instruments, json!([]));
        assert!(writes.try_recv().is_err());

        let new = json!({ "logbook_id": logbook_id, "station_id": h.station.id, "fields": fields("ja1xyz") });
        let created = ok(&h, &token, "create_qso", new.clone()).await;
        assert_eq!(writes.try_recv(), Ok(Written::Logbook(logbook_id.to_owned())));
        assert_eq!(created["warnings"], json!([]));
        assert_eq!(created["qso"]["fields"]["CALL"], "ja1xyz");
        assert_eq!(created["qso"]["fields"]["OPERATOR"], h.world.operator.callsign);
        let qso_id = created["qso"]["id"].as_str().unwrap();
        let again = ok(&h, &token, "create_qso", new).await;
        assert_ne!(again["qso"]["id"], qso_id);
        assert_eq!(again["warnings"][0]["kind"], "possible_duplicate");

        let found = json!({ "logbook_id": logbook_id, "query": "call:JA1* band:40m", "sort": "time", "limit": 1 });
        let page = ok(&h, &token, "search_qsos", found).await;
        assert_eq!(page["total"], 2);
        assert_eq!(page["qsos"].as_array().unwrap().len(), 1);
        let rest = json!({ "logbook_id": logbook_id, "sort": "time", "limit": 1, "cursor": page["next"] });
        let page = ok(&h, &token, "search_qsos", rest).await;
        assert_eq!(page["qsos"][0]["id"], again["qso"]["id"]);

        let looked = json!({ "logbook_id": logbook_id, "call": "JA1XYZ", "band": "40m", "mode": "CW",
            "qso_date": "20261022", "time_on": "1201" });
        let lookup = ok(&h, &token, "lookup", looked).await;
        assert_eq!(lookup["previous"]["count"], 2, "{lookup}");

        let target = json!({ "logbook_id": logbook_id, "qso_id": qso_id });
        let change = json!({ "logbook_id": logbook_id, "qso_id": qso_id, "revision": 1,
            "fields": { "rst_sent": "599", "NAME": "" } });
        let updated = ok(&h, &token, "update_qso", change.clone()).await;
        assert_eq!(updated["qso"]["revision"], 2);
        assert_eq!(updated["qso"]["station_id"], h.station.id);
        assert_eq!(updated["qso"]["fields"]["RST_SENT"], "599");
        assert_eq!(updated["qso"]["fields"]["BAND"], "40m");
        assert!(updated["qso"]["fields"].get("NAME").is_none());
        assert_eq!(ok(&h, &token, "get_qso", target.clone()).await, updated["qso"]);

        let stale = refused(&h, &token, "update_qso", change).await;
        assert_eq!(stale["current"]["revision"], 2);
        let stale = refused(
            &h,
            &token,
            "delete_qso",
            json!({ "logbook_id": logbook_id, "qso_id": qso_id, "revision": 1 }),
        )
        .await;
        assert_eq!(stale["current"]["revision"], 2);

        while writes.try_recv().is_ok() {}
        let deleted = ok(
            &h,
            &token,
            "delete_qso",
            json!({ "logbook_id": logbook_id, "qso_id": qso_id, "revision": 2 }),
        )
        .await;
        assert!(deleted["deleted_at"].is_string());
        assert_eq!(writes.try_recv(), Ok(Written::Logbook(logbook_id.to_owned())));
        let page = ok(&h, &token, "search_qsos", json!({ "logbook_id": logbook_id })).await;
        assert_eq!(page["total"], 1);
        assert!(ok(&h, &token, "get_qso", target).await["deleted_at"].is_string());
    }

    #[tokio::test]
    async fn reports_faults_as_tool_errors() {
        let h = Harness::new().await;
        let logbook_id = h.world.logbook.id.as_str();
        let token = h.token(&h.world.operator, &[logbook_id]).await;

        let missing = json!({ "logbook_id": logbook_id, "station_id": h.station.id, "fields": { "CALL": "JA1XYZ" } });
        let fault = refused(&h, &token, "create_qso", missing).await;
        assert_eq!(fault["code"], "qso_missing");
        assert!(fault["field"].is_string());

        let fault = refused(
            &h,
            &token,
            "search_qsos",
            json!({ "logbook_id": logbook_id, "query": "qrg:7" }),
        )
        .await;
        assert!(fault["error"].is_string(), "{fault}");

        let unknown = json!({ "logbook_id": logbook_id, "qso_id": QsoId::generate().to_string() });
        let fault = refused(&h, &token, "get_qso", unknown).await;
        assert_eq!((&fault["code"], &fault["what"]), (&json!("not_found"), &json!("QSO")));
    }

    #[rstest]
    #[case("get_qso", json!({ "logbook_id": "LOGBOOK" }), "qso_id is required")]
    #[case("get_qso", json!({ "logbook_id": "LOGBOOK/members", "qso_id": "x" }), "must be an ID")]
    #[case("list_stations", json!({ "logbook_id": "../admin/users" }), "must be an ID")]
    #[case("delete_qso", json!({ "logbook_id": "LOGBOOK", "qso_id": "LOGBOOK" }), "revision is required")]
    #[case("create_qso", json!({ "logbook_id": "LOGBOOK", "station_id": "s", "fields": { "CALL": 1 } }), "fields")]
    #[case("lookup", json!({ "logbook_id": "LOGBOOK" }), "call is required")]
    #[case("export_qsos", json!({}), "not a tool")]
    #[tokio::test]
    async fn refuses_arguments_it_cannot_use(#[case] name: &str, #[case] arguments: Value, #[case] message: &str) {
        let h = Harness::new().await;
        let logbook_id = h.world.logbook.id.as_str();
        let token = h.token(&h.world.operator, &[logbook_id]).await;
        let arguments: Value = serde_json::from_str(&arguments.to_string().replace("LOGBOOK", logbook_id)).unwrap();
        let fault = refused(&h, &token, name, arguments).await;
        assert!(fault["error"].as_str().unwrap().contains(message), "{fault}");
    }

    #[tokio::test]
    async fn keeps_a_token_to_its_logbooks() {
        let h = Harness::new().await;
        let logbook_id = h.world.logbook.id.as_str();
        let token = h.token(&h.world.operator, &[logbook_id]).await;
        sqlx::query("DELETE FROM api_token_scopes")
            .execute(&h.world.db)
            .await
            .unwrap();
        assert_eq!(ok(&h, &token, "list_logbooks", json!({})).await, json!([]));
        let fault = refused(&h, &token, "list_stations", json!({ "logbook_id": logbook_id })).await;
        assert_eq!(fault["code"], "not_found");
        let new = json!({ "logbook_id": logbook_id, "station_id": h.station.id, "fields": fields("JA1XYZ") });
        assert_eq!(refused(&h, &token, "create_qso", new).await["code"], "not_found");
    }
}
