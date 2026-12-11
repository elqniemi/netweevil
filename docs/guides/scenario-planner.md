# Scenario planner

This guide shows how to describe changes to the street network, run an
analysis on the changed network, and compare several scenarios. The design and
all members of the documents are in
[Scenarios and plans](../concepts/scenarios.md).

```mermaid
flowchart LR
    P[Parts] --> S[Scenarios]
    S --> L[Plan]
    L --> R[Run one analysis or many]
    R --> C[Baseline, each scenario, differences, indicators]
```

A scenario never changes the dataset. A closed bridge takes some milliseconds
to apply, because only the closed streets change in the prepared engine.

## Prerequisites

- An imported dataset. The examples use Groningen. See [Datasets](datasets.md).
- A profile file. The examples use `examples/profiles/car_research_v1.yml`.

## Close a bridge

The file `examples/scenarios/herebrug_closed.yml` closes a bridge by its name:

```yaml
schema: netweevil.scenario/1
id: herebrug_closed
label: Herebrug closed
changes:
  - id: bridge
    kind: close
    where: {names: [Herebrug], required: true}
    except_modes: [foot]
```

1. Look at what the scenario changes:

    ```bash
    netweevil scenario resolve examples/scenarios/herebrug_closed.yml \
      --dataset groningen --profile examples/profiles/car_research_v1.yml
    ```

2. Run an analysis on the changed network. `--scenario` takes a file or the id
   of a stored scenario:

    ```bash
    netweevil analyze route --dataset groningen \
      --profile examples/profiles/car_research_v1.yml \
      --request examples/requests/route.json \
      --scenario examples/scenarios/herebrug_closed.yml
    ```

3. With the API, put the scenario next to `request`:

    ```json
    {
      "profile_id": "car_research_v1",
      "request": {"route_id": "r1", "origin": {}, "destination": {}},
      "scenario": "herebrug_closed"
    }
    ```

The member `scenario` of the response gives the number of changed edges, the
conflicts and the warnings. A scenario can also be in the request as a whole
document. Then it does not have to be stored.

## Set a speed limit

A part holds changes that belong together, with parameters. The file
`examples/scenarios/city_speed_part.yml` lowers the speed limit of city
streets inside an area:

```yaml
schema: netweevil.part/1
id: city_speed
parameters:
  limit: {default: 30, unit: km/h, min: 10, max: 50}
changes:
  - id: streets
    kind: set_edges
    where:
      area: {type: Polygon, coordinates: [...]}
      highway: [secondary, tertiary, unclassified, residential]
      max_speed_kph: {above: 30}
    set: {max_speed_kph: "${limit}"}
```

`where` chooses streets. Its members are combined with *and*. A scenario uses
the part by its id, and can give another limit:

```json
{"schema": "netweevil.scenario/1", "id": "city_20",
 "parts": [{"part": "city_speed", "parameters": {"limit": 20}}]}
```

## Compare scenarios in a plan

The file `examples/scenarios/groningen_plan.yml` compares the closed bridge,
the speed limit, both together, and two other limits. It names two analyses: a
matrix between six places, and the area within ten minutes of the hospital.

1. Store the three documents:

    ```bash
    netweevil scenario save examples/scenarios/herebrug_closed.yml
    netweevil scenario save examples/scenarios/city_speed_part.yml
    netweevil scenario save examples/scenarios/groningen_plan.yml
    ```

2. Run the plan:

    ```bash
    netweevil plan run groningen_works --dataset groningen \
      --profile examples/profiles/car_research_v1.yml
    ```

    The command prints the indicators and writes one JSON file for each
    analysis. On an extract of 504,584 nodes it gave these mean travel times
    between the six places:

    | Scenario | Mean travel time | Change |
    | --- | --- | --- |
    | Baseline | 385.8 s | |
    | `herebrug_closed` | 387.2 s | +1.4 s |
    | `speed_30` | 445.0 s | +59.2 s |
    | `both` | 446.4 s | +60.6 s |
    | `limit-20` | 501.4 s | +115.6 s |
    | `limit-40` | 409.1 s | +23.3 s |

3. Run another analysis with the same plan. Each analysis command takes
   `--plan`:

    ```bash
    netweevil analyze od --dataset groningen \
      --profile examples/profiles/car_research_v1.yml \
      --pairs examples/requests/od_pairs.csv --plan groningen_works
    ```

With the API, send `plan` in place of `scenario`. `plan_options` makes the
answer smaller: `{"responses": false}` leaves out the full response of each
scenario, and `max_differences` limits the list of changed items.

## Run a long plan as a job

```bash
curl -X POST http://127.0.0.1:8080/v1/plans/run \
  -H 'content-type: application/json' -d '{"plan": "groningen_works"}'
```

The answer has a `job_id`. `GET /v1/workspace/jobs/{job_id}` shows the
progress for each scenario. `DELETE /v1/workspace/jobs/{job_id}` cancels the
job. The result of the job names a `run_id`;
`GET /v1/plans/runs/{run_id}/{analysis_id}` returns the result of an analysis.

## Limit a change in time

`when` limits a change to dates, days and hours:

```json
{"kind": "close", "where": {"names": ["Herebrug"]},
 "when": {"from": "2026-05-04", "until": "2026-05-15",
          "days": ["weekdays"], "hours": ["07:00-09:00"]}}
```

- A request with a `departure_time` follows the limits during the trip.
- `"at": "2026-05-04T08:00:00"` in the scenario fixes one moment for any
  request. This is faster, and works for each kind of change.
- A request without a time leaves the change out and lists it under
  `inactive`.

A plan with `phases` compares the stages of a building project: each phase is
a scenario at a date.

## Share and update documents

| Task | Command |
| --- | --- |
| List the stored documents | `netweevil scenario list` |
| Write a plan and all it uses to one file | `netweevil scenario export groningen_works --kind plan --out works.json` |
| Store the documents of such a file | `netweevil scenario import works.json` |
| Compare a document with an updated dataset | `netweevil scenario check groningen_works --kind plan --dataset … --profile …` |
| Follow edge ids to the updated dataset | add `--migrate` |
| Store only if nobody saved in between | `netweevil scenario save … --expected-version 3` |

Select streets by name, feature id or area when you can. Edge ids change with
each import. A document that uses them needs `--dataset` and `--profile` when
you store it, so that `check --migrate` can find the edges again.

## Open older documents

`netweevil scenario convert` makes a planner document from a street overlay, a
`scenario-batch` request or an `experiment` study. The older commands and
endpoints still work.

```bash
netweevil scenario convert batch.json --profile-id car_research_v1 --out plan.json
netweevil plan run plan.json --dataset groningen \
  --profile examples/profiles/car_research_v1.yml
```

## Limits

- Transit, indoor and door-to-door requests do not take a scenario yet. They
  answer `501` with the code `not_supported_yet`. The same holds for a street
  analysis with a change of another kind, such as new streets or signals.
- Simulation has its own scenario documents and does not read planner
  documents yet.
- With traffic data, a measured speed wins over a speed limit for cars. See
  [Traffic](../concepts/scenarios.md#traffic).
- `analyze route-batch` takes `--scenario`, not `--plan`.
- `analyze location-allocation` uses `--network-scenario`. Its `--scenario`
  names a demand scenario.

## Related pages

- [Scenarios and plans](../concepts/scenarios.md).
- [Batch analysis](batch-analysis.md#run-a-scenario-batch).
- [Time-dependent routing](multilayer-temporal-routing.md).
