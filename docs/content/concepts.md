---
title: Routes, trips and matrices
description: Choose the right request for the journey you want to plan.
---

Imagine you're going to a concert in the city centre. The best request depends on which decisions you've already made.

| Your question | Request | Result |
| --- | --- | --- |
| How do I cycle from home to the venue via the river? | [Route](#routes) | One path through the points in order |
| Where should I park if I want to walk the last part? | [Trip](#trips) | A transfer point and a route for each leg |
| Which of three hotels is closest to the venue on foot? | [Matrix](#matrices) | Travel times and distances for each pair of places |

## Routes

A **route** follows a sequence of locations using one travel mode. You choose the order. The router chooses the roads between them.

For the ride to the concert, put a point on the riverside path between home and the venue. That intermediate location is a **via point**. It divides the route into two **legs**. The first takes you from home to the river and the second from the river to the venue.

The ride stays continuous across the via point. If you approach it from a street where a left turn is forbidden, the next leg still has to respect that restriction. The router can choose a different approach to make the whole ride work.

The result includes a line to draw, distance and estimated travel time. Optional **steps** divide each leg into instructions such as turning onto a street or taking an exit.

[Try a route](/quick-start#4-ask-for-a-walk) or look up [route fields](/reference) and [directions](/directions).

## Trips

A **trip** joins two routes at a **transfer point** where you leave a vehicle and continue in another mode. You supply candidate locations and the router chooses one.

For the concert, consider two car parks. The one beside the venue saves walking time, but reaching its entrance means driving around the block. The other is a longer walk and easy to reach by car. The router compares the drive, time to park and walk together. You can also supply fees, mark a car park as full or set a limit on the walk.

The result identifies the chosen car park, includes both legs and reports how the other candidates compared. Keep the chosen location if you need to walk back to the car later.

[Plan a park-and-walk trip](/trips) or look up [`POST /trip`](/http#endpoints).

## Matrices

A **matrix** compares journeys between places. Each row represents a starting point and each column a destination. Each cell describes one independent journey.

For the hotel search, use the three hotels as sources and the venue as the only destination. Compare the three walking times. Once you've chosen a hotel, request a route for that pair to draw the walk.

Direction matters. To check the walk back, use the venue as the source and the hotels as destinations. With a car, one-way streets can make the return journey much longer.

A delivery planner can use the same table to choose a visit order. Each stop allows a fresh departure, so a sequence of matrix cells can differ from one continuous route through via points.

[Build a matrix](/optimizer) or look up [`POST /matrix`](/http#endpoints).
