//! Writes an overlay into its feed, for a feed of its own.

use netweevil_transit::TransitBundle;

use crate::fares::add_overlay_fares;
use crate::overlay::FeedOverlay;

impl FeedOverlay {
    /// The timetable of the feed with the changes, as a bundle that stands
    /// alone. It has the fares and transfer rules of the feed, and no run
    /// details: such a feed takes no live data.
    pub fn merged_bundle(&self, feed_id: &str) -> TransitBundle {
        let base = &*self.base;
        let mut routes = base.routes.clone();
        for (route, changed) in &self.changed_routes {
            routes[*route as usize] = changed.clone();
        }
        routes.extend(self.routes.iter().cloned());
        let mut stops = base.stops.clone();
        stops.extend(self.stops.iter().cloned());
        let mut trips = base.trips.clone();
        trips.extend(self.trips.iter().cloned());
        let mut shapes = base.shapes.clone();
        shapes.extend(self.shapes.iter().cloned());
        let mut connections = base
            .connections
            .iter()
            .filter(|connection| !self.hidden.contains(connection.run_index))
            .copied()
            .collect::<Vec<_>>();
        connections.extend(&self.connections);
        connections.sort_by_key(|connection| connection.departure_s);
        let mut fares = base
            .fares
            .clone()
            .map(|fares| fares.resized(stops.len(), routes.len()));
        if !self.fares.is_empty() {
            add_overlay_fares(fares.get_or_insert_default(), self, routes.len());
        }
        let mut import_diagnostics = base.import_diagnostics.clone();
        import_diagnostics.push(format!(
            "timetable edits on feed '{}': {} runs removed or replaced, {} runs added or replaced",
            base.feed_id,
            self.hidden.len(),
            self.runs().len()
        ));
        TransitBundle {
            schema_version: base.schema_version,
            feed_id: feed_id.to_owned(),
            source_label: format!("{} with timetable edits", base.feed_id),
            service_dates: base.service_dates.clone(),
            agency_timezone: base.agency_timezone.clone(),
            time_origin_unix_s: base.time_origin_unix_s,
            stops,
            routes,
            trips,
            shapes,
            connections,
            transfer_rules: base.transfer_rules.clone(),
            import_diagnostics,
            fares,
            details: None,
        }
    }
}
