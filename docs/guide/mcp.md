# Remote MCP

The server is a remote [MCP](https://modelcontextprotocol.io/) server at
`/mcp`, on the Streamable HTTP transport, so that an assistant such as Claude
reads and edits the QSOs of a Logbook. It is stateless: every request is a
`POST` answered with JSON, there is no MCP session and no server-sent stream,
and `GET` is `405`.

## Connecting

The URL is `public_origin/mcp`, such as `https://log.example.com/mcp`. A
request carries `Authorization: Bearer <token>`; the session cookie of the web
client is not taken. Without a token it is `401` with `WWW-Authenticate`.

A client that can send a header uses an API token, created in the web client
under Settings, API tokens. It reaches the Logbooks the token was issued for:

```text
claude mcp add --transport http logbook https://log.example.com/mcp \
  --header "Authorization: Bearer HISLpat_..."
```

A client that reads a local configuration only, such as Claude Desktop, goes
through a bridge like `mcp-remote` with the same header.

The connection does what the token's user may do in those Logbooks as an
`operator` or `owner`. It cannot administer the instance.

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
