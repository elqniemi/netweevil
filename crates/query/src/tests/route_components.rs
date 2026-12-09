use super::fixtures::{cost_component, point, route_request, test_metrics, test_topology};
use crate::execute_route;

/// Static route summaries total each component per name over the traversed
/// part of each edge; components that share a name add into one total.
#[test]
fn static_route_components_total_per_name_over_partial_edges() {
    let topology = test_topology();
    let mut metrics = test_metrics();
    metrics.components = vec![
        cost_component("exposure", &[1.5, 2.25, 100.0]),
        cost_component("noise", &[0.5, 4.0, 100.0]),
        cost_component("exposure", &[3.0, 0.125, 100.0]),
    ];
    // From the middle of edge 0 (a -> b) to a quarter of edge 1 (b -> c).
    let request = route_request(
        "components",
        point("o", 6.0005, 53.0),
        point("d", 6.00125, 53.0),
    );
    let result = execute_route(&topology, &metrics, &request).expect("route");
    let (origin_factor, destination_factor) = (
        1.0 - result
            .origin
            .snapped_edge_fraction
            .expect("origin on an edge"),
        result
            .destination
            .snapped_edge_fraction
            .expect("destination on an edge"),
    );
    let mut exposure = 0.0;
    exposure += 1.5 * origin_factor;
    exposure += 3.0 * origin_factor;
    exposure += 2.25 * destination_factor;
    exposure += 0.125 * destination_factor;
    let noise = 0.5 * origin_factor + 4.0 * destination_factor;
    assert_eq!(result.summary.components.len(), 2);
    assert_eq!(
        result.summary.components["exposure"].to_bits(),
        exposure.to_bits()
    );
    assert_eq!(
        result.summary.components["noise"].to_bits(),
        noise.to_bits()
    );
}
