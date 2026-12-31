---
title: Route requests and responses
---

[`POST /route`](/http/routing/route) and `reroute route GRAPH --request FILE` accept the same [schema 1 document](https://github.com/frozenbug-dev/rustroute/blob/main/schemas/route-request-v1.json).

## Request

| Field | Requirement or default | Meaning |
| --- | --- | --- |
| `schema` | Required | Integer `1` |
| `mode` | Required | `car`, `bike` or `walk` |
| `locations` | Required | 2–25 ordered WGS84 `[longitude, latitude]` pairs in degrees, including [via points](/concepts#routes) |
| `radius_m` | 100 | Maximum snap distance in metres |
| `heading_deg` | Omitted | [Direction of travel at the origin](/routing#rerouting-while-moving), in degrees clockwise from true north, from 0 inclusive to 360 exclusive |
| `connected` | `false` | Snap all points to a [shared component](/routing#which-movements-are-legal) |
| `steps`, `lanes` | Both `false` | Independent [guidance options](/directions) |
| `profile`, `context` | Built-in rules | [Mode-specific rules and trip conditions](/policies) |
| `explain` | `false` | Per-traversal rules and costs |
| `depart_at` | Omitted | RFC 3339 departure for [earliest arrival](/prediction) |
| `horizon_min` | 60 | Live forecast duration with `depart_at`, from 0 to 10,080 minutes |

## Route fields

| Field | Meaning |
| --- | --- |
| `geometry` | GeoJSON LineString between snapped positions |
| `distance_mm`, `duration_ms` | Network distance in millimetres and travel time in milliseconds, excluding snap offsets |
| `weight` | Optimisation cost. [Built-in preferences](/routing#why-a-longer-route-can-win) can change weight without changing duration. With `depart_at`, weight equals `duration_ms`. |
| `snaps` | Projected positions in request order, offsets in metres, segment IDs and stations in millimetres |
| `trace` | Directed traversals with OSM way, reference indices, stations, costs and optional explanation |
| `speed_limits` | Known posted limits in km/h for cars |
| `legs`, `lanes` | Optional steps per leg and [lane geometry](/directions#lane-geometry) |
| `time_model`, `context`, `live` | Time model, effective conditions and optional traffic revision report |
| `arrive_at`, `prediction` | Arrival timestamp and forecast details for departure-time requests |
| `source_sha256`, `graph_format`, `profile_sha256` | Source PBF digest, graph version and profile digest. Internal IDs are graph-specific. |
| `diagnostics`, `coverage` | Import diagnostics and unresolved conditions for this mode and context |
| `settled` | Search states settled before reaching the goal |

## Route errors

| Code | What to check |
| --- | --- |
| `no_origin_snap`, `no_destination_snap` | Coordinate order, graph coverage and eligible roads within the radius |
| `no_path` | Street direction, access, turn restrictions and disconnected components |
| `incomplete_coverage` | [Strict context](/policies#trip-context), unresolved restrictions and missing data |
| `rebuild_required` | Graph version and required attributes |
| `invalid_request` | Input schema, coordinates, profile and context |
| `graph_error`, `output_error` | CLI graph integrity, file permissions and output path |
| `search_error` | Diagnostic message and request costs, including possible arithmetic overflow |

See [HTTP status codes](/http#status-codes) for timeouts, admission limits and retry behaviour.
