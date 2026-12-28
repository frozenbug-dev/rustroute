---
title: Profiles, traffic and time
description: What changes between requests when the underlying map stays the same?
---

A **routing graph** is the network rustroute builds from an OpenStreetMap extract. It records where roads connect, who can use them and which turns are restricted. One graph can answer many different questions about the same streets.

## Who is travelling?

The **mode** sets the basic rules for driving, cycling or walking. A pedestrian can follow a footpath that a car cannot enter.

A **profile** adjusts those rules for a particular traveller. For example, a cyclist may prefer a quieter street even when the main road is faster. A preference changes how the router ranks alternatives. A speed limit or a delay changes the estimated time as well. A profile cannot grant access to a closed road.

The **trip context** describes the circumstances of a request. A delivery vehicle may have permission to enter a delivery-only street. The time of day may determine whether a turn restriction applies. Context also works on ordinary routes and matrices.

[Use custom profiles](/customize) or see [profile and context fields](/policies).

## What is happening on the road?

**Live data** describes temporary conditions such as roadworks or slow traffic. Publishing a feed creates a **revision**, a version of the observations that the router can use without rebuilding the graph. A request keeps the same revision even if a new feed arrives halfway through the search.

A **snapshot** uses one set of conditions for the journey. If a bridge is closed at the time of the snapshot, the router treats it as closed throughout the journey.

[Publish a closure](/live) to change the conditions for subsequent requests.

## When will you reach each road?

A **departure time** changes the question to “When can I arrive if I leave at this time?” The router tracks elapsed time along the route. A bridge that's open when you set out may be closed by the time you reach it.

**Typical speeds** describe recurring patterns such as slower weekday mornings. **Live observations** cover specific events within a forecast horizon. A departure-time search prioritises earliest arrival, so a preference for a quiet road carries no extra weight. Conditional OpenStreetMap restrictions are evaluated at departure.

[Plan for a departure time](/prediction) to compare journeys at different times of day.
