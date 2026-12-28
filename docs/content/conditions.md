---
title: Profiles, traffic and time
description: How access rules, traffic observations and departure times affect route selection.
---

## Mode, profile and context

A request combines the graph's mapped restrictions with three inputs that can vary between queries.

| Input | Effect |
| --- | --- |
| `mode` | Selects access rules, speed estimates and road preferences for `car`, `bike` or `walk`. |
| `profile` | Restricts access further or adjusts speeds, delays and preferences on matching roads and turns. |
| `context` | Supplies facts for conditional rules, such as a delivery purpose, local time or wet weather. |

[Custom profiles](/customize) can penalise or exclude a movement, but cannot grant access to a prohibited road.

## Snapshot routing

By default, rustroute minimises [weight](/routing#why-a-longer-route-can-win) with conditions fixed at one instant. Each [live feed](/live) publication creates a numbered revision, so every cell in an in-flight matrix uses the same observations even during an update.

## Departure-time routing

Setting `depart_at` on a route or matrix switches the objective to earliest arrival. Each road's travel time depends on when the route reaches it, with all matrix sources departing at the same instant.

| Input | Effect during the journey |
| --- | --- |
| Typical speeds | Weekly patterns adjust speed as the journey crosses time bands. |
| Live observations | Speeds and delays apply within the forecast horizon. A closure starting within it remains in force for the rest of the search. |
| Conditional OSM restrictions | Evaluated once at departure. |
| [Profile actions](/policies#cost-and-access) | Prohibitions, speed adjustments and real delays apply. Weight-only preferences have no effect. |

[Compare departure times](/prediction) using a weekly speed pattern.
