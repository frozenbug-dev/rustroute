---
title: Route requests and responses
---

Send a JSON body to `POST /route` or pass the same file to `rustroute route GRAPH --request FILE`.

[How routes work](/concepts#routes)

## Request

| Field | Meaning |
| --- | --- |
| `schema` | Required. Use `1`. |
| `mode` | Required. One of `car`, `bike`, `walk`. |
| `locations` | 2 to 25 ordered pairs of longitude and latitude in WGS84 degrees. Intermediate points preserve turn restrictions. |
| `radius_m` | Maximum distance to a matching road in metres. Defaults to 100. |
| `connected` | Choose points on a shared connected component. [Connectivity alone cannot guarantee a route](/routing). |
| `steps`, `lanes` | Request [directions and lane geometry](/directions) independently. |
| `profile`, `context` | [Routing rules, vehicle and trip conditions](/policies). |
| `explain` | Include the rules and costs behind each traversal. |
| `depart_at` | RFC 3339 timestamp for [earliest arrival](/prediction). |

## Route fields

| Field | Meaning |
|---|---|
| `geometry` | GeoJSON LineString between the snapped points, including intermediate shape points |
| `distance_mm`, `duration_ms`, `weight` | On-network length, travel time and the objective the router minimises (by default the travel time). Snap distances are excluded. |
| `snaps` | Projected coordinates, distance from the input in metres, segment ID and station in millimetres |
| `trace` | The directed pieces of road in order: OSM way, reference indices, stations, and each one's duration, weight and optional explanation |
| `speed_limits` | For a car, the posted limit in km/h along `geometry`; stretches with an unknown limit are left out |
| `legs`, `lanes` | Turn-by-turn steps (`steps`) and lane choices (`lanes`), when asked for |
| `source_sha256`, `diagnostics` | Fingerprint of the input PBF and import diagnostics. Internal IDs are scoped to one graph. |
| `context`, `time_model`, `profile_sha256`, `graph_format` | Effective trip context, time model, profile digest and graph format version |
| `coverage` | Road classes, nodes and turns this mode and context could not resolve, with example source IDs |
| `settled` | Number of search states settled before the goal |

## Route errors

| Code | Meaning |
|---|---|
| `invalid_request` | Invalid input file, schema, coordinates, profile or context |
| `graph_error` | Graph could not be opened or validated |
| `rebuild_required` | A policy needs attributes absent from an RR v1 file |
| `incomplete_coverage` | Strict routing rejected the graph or context |
| `no_origin_snap`, `no_destination_snap` | No eligible segment within the requested radius at that end |
| `no_path` | No legal connection between the selected endpoints |
| `search_error` | Search failed, for example on arithmetic overflow |
| `output_error` | Could not safely publish the requested output |

For `no_origin_snap` or `no_destination_snap`, check coordinate order and graph coverage before increasing the radius. For `no_path`, inspect the matched streets, travel direction and access restrictions.
