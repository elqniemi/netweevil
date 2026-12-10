//! The search: solution state, move evaluation, local search,
//! perturbation and the per-thread iterated local search.

pub(crate) mod fleet;
pub(crate) mod insert;
pub(crate) mod island;
pub(crate) mod local;
pub(crate) mod ruin;
pub(crate) mod segment;
pub(crate) mod state;
pub(crate) mod walk;

#[cfg(test)]
mod tests;
