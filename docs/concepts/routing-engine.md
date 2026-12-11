# Routing engine

NetWeevil uses an edge-based Customizable Contraction Hierarchy (CCH) to
calculate routes quickly. The work has three phases:

1.  **Dataset build.** The import calculates the hierarchy. The hierarchy
    depends only on the legal transitions of the street network.
2.  **Customization.** `profile compile` calculates the arc weights for
    one profile and stores them in the compiled profile bundle. It does not
    build the hierarchy again.
3.  **Query.** A bidirectional search finds the best path. Then
    reconstruction expands the shortcuts into road edges.

```mermaid
flowchart TB
    subgraph build [Dataset build: dataset import]
        direction LR
        t[Edge-transition graph] --> nd[Nested dissection order]
        nd --> elim[Elimination game:<br/>insert shortcuts]
        elim --> bundle[(Acceleration bundle:<br/>arcs in rank order)]
    end
    subgraph custom [Customization: profile compile]
        direction LR
        met[(Per-edge metrics of<br/>the compiled profile)] --> base[Base arc weights:<br/>head edge cost + turn cost]
        base --> tri[Lower-triangle relaxation<br/>in rank order]
        tri --> w[Customized up and down weights]
    end
    subgraph query [Query: each request]
        direction LR
        snap[Snap endpoints<br/>to edge seeds] --> fwd[Forward search on up arcs]
        snap --> bwd[Backward search on down arcs]
        fwd --> meet[Best meeting cost]
        bwd --> meet
        meet --> unpack[Unpack shortcuts<br/>into road edges]
        unpack --> check[Check multi-edge<br/>restrictions]
    end
    build -- acceleration bundle --> custom
    custom -- customized weights --> query
```

## Terms

| Term | Meaning |
| ---- | ------- |
| State | A vertex of the hierarchy. Each state is one directed road edge. |
| Base arc | A legal transition from one directed edge to the next. Permitted U-turns are base arcs. |
| Shortcut | An arc that the contraction adds. It replaces a path through a lower-ranked state. |
| Rank | The position of a state in the elimination order. |
| Lower triangle | For an arc `x -> y`, a middle state `v` with a lower rank and the arcs `x -> v` and `v -> y`. |
| Weight unit | 1/1024 of the metric unit. |

A directed road edge joins two nodes of the topology. In most datasets it
is the straight segment between two consecutive vertices of a source way.
In a dataset imported with `--compact=junction` it runs from one junction
to the next and has a polyline. The hierarchy and the search do not differ:
the states are the edges of the dataset. Snapping, geometry and guidance
read the polyline. See
[Junction mode](../guides/datasets.md#junction-mode).

## Dataset build

The import builds the hierarchy one time for each dataset.

1.  Nested dissection partitions the undirected edge-transition graph.
    Recursive partitions put separator states last. Minimum-degree
    elimination orders the small leaf parts.
2.  The directed elimination game contracts the states in rank order. To
    contract `v`, it inserts `x -> y` for each path `x -> v -> y` where both
    endpoints have a higher rank than `v`. It does not insert `x -> x`.
3.  The build removes duplicate arcs. It has no limit on the number of
    insertions.

The build keeps every necessary shortcut. Thus the hierarchy keeps all
shortest paths for every nonnegative profile metric that NetWeevil supports.

The acceleration bundle stores the hierarchy in the layout that the
searches walk. States are numbered by rank:

- The edge order (the edge of each rank) and the rank of each edge.
- The upward arcs, grouped by tail rank. Each row lists the head ranks in
  ascending order.
- The downward arcs, grouped by head rank. Each row lists the tail ranks in
  ascending order.
- The downward arcs again, grouped by tail rank. Reconstruction uses these
  rows to find the middle states of lower triangles.

An arc is identified by its position in the upward or the downward rows.
The customized weights use the same positions. All arrays are raw bundle
sections: the engine reads them in place from the memory-mapped file.
Offsets are 32-bit while the number of arcs fits, and 64-bit above that.
State ids are 32-bit.

The bundle does not contain expanded shortcut paths.

## Customization

Customization calculates the arc weights for one compiled profile.

1.  Each base arc gets the cost of its head edge plus the transition
    penalty.
2.  A forbidden transition starts at infinity. A shortcut without a
    reachable decomposition also starts at infinity.
3.  Basic customization processes the states in increasing rank. For each
    lower triangle, it sets
    `w(x -> y) = min(w(x -> y), w(x -> v) + w(v -> y))`.
4.  Both child weights are final before the customization visits their
    triangle.

### Parallel customization

Customization runs in parallel. The result is the same as a sequential
pass.

- An elimination tree (Liu's algorithm over the lower neighbours of each
  state) puts each state that can write an arc that a middle state reads
  inside the subtree of that middle state.
- Subtrees of at most `max(n/256, 1024)` states relax at the same time.
  Each subtree relaxes in rank order.
- The remaining top states then relax in rank order. A large middle state
  divides its incoming arcs across threads.
- Concurrent writes to shared separator arcs use an atomic `fetch_min`.
  The `min` operation does not depend on the order. Thus the weights are
  bit-identical to a sequential pass.

### Weights

Each arc has up to three `u32` weights: generalized cost, travel time and
distance.

- Compiled profile bundles store the per-edge metrics and the
  generalized-cost weights, with the fingerprint of the hierarchy they were
  customized on. The engine maps these weights and reads them in place. It customizes at load only
  when the fingerprint does not match the dataset hierarchy, and for
  metrics derived in memory (traffic buckets, avoid sets, request
  vehicles, request profiles).
- Only PHAST service areas read the travel-time and distance weights. The
  engine customizes them at the first service-area request. The routing
  graphs of the engine share them. An engine that only calculates routes
  does not keep them.
- Base transition costs round to the nearest weight unit.
- Infinity and finite overflow have different sentinel values. Overflow
  cannot make a reachable route unreachable.
- If a metric cannot be represented, the engine uses exact routing.

### Rounding error

For a path with `n` transitions, the rounding error is at most `n/2048`
metric units.

Quantization can change the selected route when two routes have almost the
same cost. If the selected path has `n` transitions and the exact optimal
path has `m` transitions, the excess original cost of the selected path is
at most `(n + m)/2048`. This bound holds with the endpoint costs held fixed.

!!! note
    Route summaries calculate the costs from the reconstructed road edges
    and the original profile metrics. They do not use the quantized
    weights.

Service-area labels have the same error bound. Thus threshold membership can
be different for edges whose cost is within that bound of the limit.

## Query

The engine searches the mapped hierarchy directly, with the weights of the
compiled profile bundle, also mapped. It keeps no other copy of the
hierarchy. The arrays of the exact searches and the snapping tree are in the
compiled profile bundle too, and the street network is in the topology
bundle. Thus a load maps three files and calculates no array that depends on
the size of the network. See
[Bundle format](state-layout.md#bundle-format). Metrics derived in memory (traffic buckets, avoid sets) share
the hierarchy and add only their own weights.

- The forward search reads the upward rows of the states it settles.
- The backward search reads the downward rows of the states it settles.
- Reconstruction finds an arc position from its two end ranks with a
  binary search in one row.

1.  Snapping converts the origin and the destination to seeds. An endpoint
    inside an edge becomes a partial-edge seed.
2.  The forward search follows upward arcs from the origin seeds.
3.  The backward search follows reversed downward arcs from the destination
    seeds.
4.  Each direction stops when its queue minimum plus a lower bound on the
    opposite seed cost reaches the best complete cost.

!!! note
    A destination seed can have a negative cost. The seed subtracts the
    unused part of a snapped edge. The sum of the two queue minima is not a
    valid stop criterion, because the two searches use different arc sets.

### Snap orientations

A point on a two-way street snaps to both directed edges of the street. A
route compares every orientation of the origin with every orientation of
the destination: up to four pairs. It returns the pair with the lowest
cost. The first pair in snap order wins a tie.

One query answers all pairs. Each state has one forward label for each
origin orientation and one backward label for each destination orientation.
Each orientation is searched once. A forward label is joined with the
backward label of every destination orientation. Before, each pair had its
own forward and backward search.

- Each label follows the rules of the search for one pair. Thus a pair has
  the same optimal cost as in a search of its own. When only one path has
  this cost, it is also the same path.
- When two paths of a pair cost the same, a search for one pair picks by
  the order in which its two directions meet. The query finds these ties: a
  label that two parents reach at the same cost, or two meeting states with
  the same total. It then runs the search for that pair alone. Thus the
  results are those of one search for each pair.
- A point with one orientation on each side uses the search for one pair.

`netweevil bench verify static` compares the two on a dataset, field for
field, and times them. See
[Benchmarking](../guides/benchmarking.md#verify-engine-paths-in-the-process).

### Reconstruction

1.  For each arc of the path, reconstruction finds a lower triangle whose
    integer child weights sum to the parent weight.
2.  It expands the two children.
3.  An arc without a matching lower triangle is a base transition.

The middle rank decreases at each step. Thus reconstruction always stops,
also for zero-cost transitions. The bundles do not contain middle-state
arrays or full shortcut expansions. The engine remembers the middle state of
each arc that it unpacks, 4 bytes per arc, in memory that is committed only
for the arcs that routes use.

### Turn restrictions and the exact engine

- The exact engine is the reference for differential tests. It also handles
  metric overflow.
- A hierarchy query optimizes the quantized metric. The engine checks the
  candidate path against multi-edge turn restrictions.
- If the candidate violates a restriction, the engine uses an exact
  automaton search. A legal candidate needs no exact search.
- Without failure modes, the exact automaton search is an A* search. Its
  potentials come from a lower-bound customization of the hierarchy. The engine calculates it at
  the first request that needs it, so an engine that never meets an illegal
  candidate does not keep it.
- Matrix searches share complete CCH search spaces. They validate each
  reconstructed path. When a candidate is illegal, they resume the
  restriction-aware Dijkstra frontier of the current origin.

The `service.route_engine` field of an API response names the engine that
calculated the result, for example
`cch_with_restriction_sequence_validation`.

### Time-dependent search

A route with `departure_time` uses a multi-label search on the
time-dependent graph. There are two forms of it.

- The exhaustive search has no goal direction. It searches each pair of
  snap candidates on its own and keeps the cheapest route.
- The goal-directed search orders its labels by `cost + potential`. The
  potential is the hierarchy distance to the destination under a
  lower-bound customization of the time-dependent graph. Each transition
  starts at `floor(1024 * cost)` units, minus the largest amount that a
  speed above the profile speed can save on the edge. The search takes all
  snap candidates at once. The static hierarchy route, with its costs at
  the request times, is the first upper bound.

Both use the same dominance rule: a label is dropped when another label of
the same state costs no more and arrives no later. The rule is correct when
an earlier arrival is never worse. It is not correct when a closure window
without waiting, a time-conditional turn restriction or a change of traffic
speed lets the later label pass at a lower cost. Then the result depends on
which labels a search makes first, and the two searches can return
different routes. Neither is then proven optimal.

The engine uses the goal-directed search by default and returns its route
only when it must equal that of the exhaustive search:

1.  The search records, for each edge and turn that it evaluates, the first
    time after the departure at which a schedule, a conditional turn
    restriction, an overlay value or a traffic speed changes.
2.  The time window of the route is the departure time plus the travel time
    that the cost of the route permits, with a margin of 1% and one second.
3.  When no recorded change lies in the window, the network is static for
    every label that can matter. Both searches are then exact and return
    the same cost. The engine returns the goal-directed route.
4.  When a change lies in the window, the engine stops the goal-directed
    search and runs the exhaustive search.

The check also needs the lower bound to hold for the request and a cost
that bounds the travel time. If not, the exhaustive search runs.

The request field `approximation` permits a route that costs up to
`(1 + epsilon)` times the optimum. The labels are then in the order of
`cost + (1 + epsilon) * potential`. With `epsilon` 0 the engine acts as
without the field. With a larger `epsilon` the goal-directed route is
returned also when a change lies in the window; the result then has no
`max_cost_ratio` and gives the reason. The `approximation` object of the
route result gives `applied`, `max_cost_ratio` and `reason`.

`netweevil bench verify timed` compares the default engine with the
exhaustive search on a dataset.

See [Approximate time-dependent routes](../guides/multilayer-temporal-routing.md#approximate-time-dependent-routes).

## Bundle validation

- Readers require the current bundle format and schema. An unsupported
  dataset bundle causes an error with a re-import instruction.
- The engine validates each compiled profile against the acceleration
  bundle id of the dataset. A stale compiled profile compiles again.
- The stored weights are used only when their hierarchy fingerprint matches
  the dataset hierarchy. Customization at load runs only when these items of
  the profile agree with the dataset hierarchy: the acceleration header, the
  topology bundle id, the algorithm and the schema. If they do not agree,
  engine preparation reports the difference.
