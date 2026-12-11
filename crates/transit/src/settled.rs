//! What a forward search need not do again at a stop.
//!
//! The search settles states in order of time. A vehicle that arrives at a
//! stop leads to walks and to boardings of later departures. The next vehicle
//! there, after as many boardings, would lead to the same states at the same
//! time or later, which changes nothing. So it only has to stay aboard, and
//! to offer the run that the first rider was aboard of, because for that one
//! the run was no new boarding. This holds where no rule of `transfers.txt`
//! depends on the arriving vehicle.

use crate::model::TransitModeOptions;
use crate::network::SearchNetwork;
use crate::runtime::{StateKey, StateMap, boarding_slack_s};

/// What was done at a stop after a number of boardings.
struct Done {
    walked: bool,
    /// All departures from this time on were offered, except the next
    /// connection of one run.
    boarded_from_s: u32,
    left_out: u32,
}

/// The work done so far, by stop and boardings.
#[derive(Default)]
pub(crate) struct Settled {
    done: StateMap<(u32, u8), Done>,
}

/// What a state still has to do.
pub(crate) struct Todo {
    /// The connection to name in walks, when a transfer rule can apply.
    pub(crate) walk_context: u32,
    pub(crate) walks: bool,
    /// The next connection of the same vehicle.
    pub(crate) next_connection: u32,
    departures: Departures,
}

enum Departures {
    All,
    /// At most two connections, by departure.
    Only([u32; 2]),
}

impl Settled {
    pub(crate) fn clear(&mut self) {
        self.done.clear();
    }

    /// Plans the work of a state that the search settles at `time_s`.
    #[inline]
    pub(crate) fn plan<N: SearchNetwork>(
        &mut self,
        network: &N,
        state: StateKey,
        time_s: u32,
        modes: &TransitModeOptions,
    ) -> Todo {
        let on_foot = state.connection_index == u32::MAX;
        let next_connection = network.next_connection(state.connection_index);
        if !on_foot && !state.can_alight {
            return Todo {
                walk_context: u32::MAX,
                walks: false,
                next_connection,
                departures: Departures::Only([next_connection, u32::MAX]),
            };
        }
        let walk_context = if on_foot {
            state.transfer_from_connection
        } else {
            network.transfer_walk_context(state.connection_index)
        };
        let mut todo = Todo {
            walk_context,
            walks: state.boardings > 0 && state.can_alight,
            next_connection,
            departures: Departures::All,
        };
        if walk_context != u32::MAX {
            return todo;
        }
        let done = self
            .done
            .entry((state.stop_index, state.boardings))
            .or_insert(Done {
                walked: false,
                boarded_from_s: u32::MAX,
                left_out: u32::MAX,
            });
        if todo.walks {
            todo.walks = !std::mem::replace(&mut done.walked, true);
        }
        let from_s = time_s.saturating_add(boarding_slack_s(state, false, modes));
        if done.boarded_from_s <= from_s {
            todo.departures = Departures::Only([next_connection, done.left_out]);
        } else {
            done.boarded_from_s = from_s;
            done.left_out = next_connection;
        }
        todo
    }
}

impl Todo {
    /// The departures to look at, in time order.
    #[inline]
    pub(crate) fn departures<'n, N: SearchNetwork>(
        &self,
        network: &'n N,
        state: StateKey,
        time_s: u32,
    ) -> impl Iterator<Item = (u32, N::Connection<'n>)> {
        let mut all = None;
        let mut first = None;
        let mut second = None;
        match self.departures {
            Departures::All => all = Some(network.departures_from(state.stop_index, time_s)),
            Departures::Only([a, b]) => {
                let one = |index: u32| {
                    let connection = network.connection(index)?;
                    (connection.departure_s >= time_s).then_some((index, connection))
                };
                first = one(a);
                second = if b == a { None } else { one(b) };
                let later = |a: &(u32, N::Connection<'n>), b: &(u32, N::Connection<'n>)| {
                    (a.1.departure_s, a.0) > (b.1.departure_s, b.0)
                };
                if first
                    .as_ref()
                    .zip(second.as_ref())
                    .is_some_and(|(a, b)| later(a, b))
                {
                    std::mem::swap(&mut first, &mut second);
                }
            }
        }
        std::iter::from_fn(move || match all.as_mut() {
            Some(all) => all.next(),
            None => first.take().or_else(|| second.take()),
        })
    }
}
