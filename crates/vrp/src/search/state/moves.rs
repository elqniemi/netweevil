//! Move descriptions: the new stop order of one or two routes, written
//! as pieces of the routes as they stand.

#[derive(Debug, Clone, Copy)]
pub(crate) enum Piece {
    /// Positions `0..=pos` of the plan's own route.
    Pre(u32),
    /// Positions `pos..` of a route, ending at the plan's own terminal.
    Suf(u32, u32),
    /// Positions `a..=b` of a route, in order.
    Range(u32, u32, u32),
    /// Positions `a..=b` of a route, reversed.
    Rev(u32, u32, u32),
    Node(u32),
}

/// The new stop order of one route.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Plan {
    pub route: u32,
    pieces: [Piece; 6],
    len: u8,
}

impl Plan {
    #[inline]
    pub(crate) fn new(route: u32) -> Self {
        Self {
            route,
            pieces: [Piece::Node(0); 6],
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn with(mut self, piece: Piece) -> Self {
        self.pieces[self.len as usize] = piece;
        self.len += 1;
        self
    }

    /// Adds positions `a..=b` of `route` unless the range is empty.
    #[inline]
    pub(crate) fn range(self, route: u32, a: u32, b: u32) -> Self {
        if a > b {
            self
        } else {
            self.with(Piece::Range(route, a, b))
        }
    }

    #[inline]
    pub(crate) fn pieces(&self) -> &[Piece] {
        &self.pieces[..self.len as usize]
    }
}

/// A candidate change to one or two routes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Move {
    plans: [Plan; 2],
    len: u8,
}

impl Move {
    #[inline]
    pub(crate) fn one(plan: Plan) -> Self {
        Self {
            plans: [plan, plan],
            len: 1,
        }
    }

    #[inline]
    pub(crate) fn two(first: Plan, second: Plan) -> Self {
        Self {
            plans: [first, second],
            len: 2,
        }
    }

    #[inline]
    pub(crate) fn plans(&self) -> &[Plan] {
        &self.plans[..self.len as usize]
    }
}
