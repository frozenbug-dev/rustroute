---
title: Profiles, traffic and time
description: How request parameters and traffic data affect access, cost and the search objective.
---

A routing graph stores road topology, attributes and restrictions from OpenStreetMap. At query time, rustroute combines these with the selected mode, profile, context and traffic data to determine which movements are legal and what they cost.

## Mode, profile and context

The **mode** selects the built-in access rules and speed estimates for `car`, `bike` or `walk`. A **profile** applies additional rules to matching roads and turns. It can restrict access further, adjust speeds, add delays or penalise a movement. It cannot grant access to a prohibited road.

The **context** supplies facts used to evaluate conditional restrictions, including trip purpose, local time and wet conditions. For example, `purpose: "delivery"` can satisfy a delivery-only access rule. Context applies to routes, trips and matrices.

[Use custom profiles](/customize) · [Profile and context fields](/policies)

## Snapshot routing

By default, the search minimises weight using conditions evaluated at a single instant. Speed reductions and delays affect both duration and weight. Preference penalties affect only weight.

Publishing a [live feed](/live) creates a numbered **revision** of traffic observations. Each request uses one revision throughout the search. An update published while a matrix is running cannot change the costs halfway through the table.

## Departure-time routing

Setting `depart_at` on a route or matrix switches the objective to earliest arrival. Each road's travel time depends on when the route reaches it. For a matrix, every source starts at the same departure time.

| Input | Effect on a departure-time search |
| --- | --- |
| Typical speeds | Weekly patterns adjust travel speed as the journey crosses time bands. |
| Live observations | Speeds and delays apply within the forecast horizon. A closure that begins within the horizon stays closed for the rest of the search. |
| Conditional OSM restrictions | Evaluated once at departure. |
| Profile rules | Prohibitions, speed adjustments and real delays apply. Weight-only preferences have no effect. |

[Plan for a departure time](/prediction) to compare arrival estimates.
