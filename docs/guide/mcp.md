# Remote MCP

The server is a remote [MCP](https://modelcontextprotocol.io/) server at
`/mcp`, on the Streamable HTTP transport, so that an assistant such as Claude
reads and edits the QSOs of a Logbook. It is stateless: every request is a
`POST` answered with JSON, there is no MCP session and no server-sent stream,
and `GET` is `405`.

## Connecting

The URL is `public_origin/mcp`, such as `https://log.example.com/mcp`. A
request carries `Authorization: Bearer <token>`; the session cookie of the web
client is not taken. Without a token it is `401`, and its `WWW-Authenticate`
names the OAuth metadata.

A client that signs in for itself, such as a custom connector of Claude, is
given the URL alone and does the rest with OAuth (see below): the user signs
in to the web client, chooses the Logbooks the client may reach, and removes
the client again under Settings, API tokens, OAuth clients.

A client that can send a header may use an API token instead, created in the web client
under Settings, API tokens. It reaches the Logbooks the token was issued for:

```text
claude mcp add --transport http logbook https://log.example.com/mcp \
  --header "Authorization: Bearer HISLpat_..."
```

A client that reads a local configuration only, such as Claude Desktop, goes
through a bridge like `mcp-remote` with the same header.

Either way the connection does what the user may do in those Logbooks as an
`operator` or `owner`. It cannot administer the instance.

## OAuth

The server is its own OAuth 2.1 authorization server, with `public_origin` as
the issuer. An MCP client finds everything from the `401` of `/mcp`:

| Endpoint | |
| --- | --- |
| `GET /.well-known/oauth-protected-resource/mcp` | Protected resource metadata (RFC 9728): the resource `public_origin/mcp` and its authorization server |
| `GET /.well-known/oauth-authorization-server` | Authorization server metadata (RFC 8414) |
| `POST /oauth/register` | Dynamic client registration (RFC 7591), open to anyone |
| `/oauth/authorize` | The authorization endpoint, a screen of the web client |
| `POST /oauth/token` | The token endpoint |

- Every client is public: it is registered with `token_endpoint_auth_method`
  `none` whatever it asks for, and gets no secret. A registration takes
  `client_name` and 1 to 10 `redirect_uris`, each `https`, or `http` on the
  loopback address or `localhost`, without a fragment; other metadata is
  ignored. A redirect URI on the loopback address matches whatever its port.
- The only flow is the authorization code with PKCE, `S256`. `scope` is
  ignored: what a grant reaches is the Logbooks the user chose. `resource`,
  when sent, must be `public_origin/mcp`.
- A code is valid for 10 minutes and is spent by the first exchange, whether
  it succeeds or not.
- The access token starts with `HISLoat_` and does not expire; there is no
  refresh token and no `expires_in`. It opens `/mcp` only: the native API
  answers it with `401`. It ends when the user or an admin removes the grant,
  when the user is disabled, or when the user authorizes the same client
  again, which replaces it.
- A registration nobody has authorized is deleted after a day, and so is one
  whose last grant was removed a day ago. Its `client_id` is then
  `invalid_client`, and the server has to be added to the client again.
  At most 1000 unauthorized registrations exist at once; past that
  `/oauth/register` is `503` with `temporarily_unavailable`.
- Nothing here answers CORS, so a client running in a browser page cannot
  use it.

The web client's consent screen is not built yet, so a client cannot
complete the flow from a browser for now.

## Tools

Every tool but `list_logbooks` takes `logbook_id`. IDs are the UUIDs the tools
return. A result is the JSON the native API answers the same request with
(see [api.md](api.md)), as text.

| Tool | Arguments | Result |
| --- | --- | --- |
| `list_logbooks` | | The Logbooks the connection reaches |
| `list_stations` | | The Stations of the Logbook |
| `list_instruments` | | The Instruments of the Logbook |
| `search_qsos` | `query?`, `sort?`, `limit?`, `cursor?` | `{qsos, next, total}`: live QSOs matching the [query](query.md), a page at a time |
| `get_qso` | `qso_id` | The QSO, deleted or not |
| `lookup` | `call`, `band?`, `mode?`, `qso_date?`, `time_on?` | The entity of the callsign, the earlier QSOs with it and, given the rest, possible duplicates |
| `create_qso` | `station_id`, `instrument_id?`, `fields` | `{qso, warnings}` |
| `update_qso` | `qso_id`, `revision`, `fields?`, `station_id?`, `instrument_id?` | `{qso, warnings}` |
| `delete_qso` | `qso_id`, `revision` | The deleted QSO |

`fields` holds ADIF fields by name with string values, as in the native API.
`create_qso` generates the ID of the QSO, needs `CALL`, `QSO_DATE`, `TIME_ON`,
`BAND` and `MODE`, and fills in the rest as `POST /qsos` does.

`update_qso` changes only the fields it is given: a value replaces the field,
and an empty string removes it. The Station and the Instrument stay unless
given; `instrument_id` `null` removes the Instrument. `update_qso` and
`delete_qso` need the `revision` the QSO had when it was read. When the QSO
has changed since, nothing is written and the result carries the QSO as it is
now in `current`.

Bulk changes, ADIF import and export, editing Stations and Instruments,
members and administration are not tools.

The reading tools are annotated as read-only, and `update_qso` and
`delete_qso` as destructive, so a client can ask before it calls them.

## Errors

A request the native API would refuse is a tool result with `isError`, whose
text is the API's error body: `{status, error, code, ...}` with the codes of
[api.md](api.md). A Logbook or a QSO the token does not reach is `not_found`.
Arguments a tool cannot use (one that is missing, an ID that is not a UUID)
are an `isError` result as well, `{error}` with the reason.

A request without a usable token is `401`, and one carrying an `Origin` other
than `public_origin` is `403`, both before MCP is involved.
