//! Cost models of street requests: zones that name a stored cell layer are
//! resolved to cells here, before the routing engine sees the model.

use netweevil_query::{CostModel, TemporalRequestOptions};

use crate::error::ApiError;
use crate::h3::layers::load_layer;
use crate::state::ApiState;

/// Replaces the stored-layer zones of `model` by the cells of the layers.
pub(crate) fn inline_cost_model(
    state: &ApiState,
    model: Option<&mut CostModel>,
) -> Result<(), ApiError> {
    let Some(model) = model.filter(|model| model.has_layer_references()) else {
        return Ok(());
    };
    let mut failure = None;
    let inlined = model.inline_stored_layers(|layer_id| {
        load_layer(state, layer_id).map_err(|error| {
            failure = Some(error);
            anyhow::anyhow!("cell layer '{layer_id}' is not available")
        })
    });
    match (inlined, failure) {
        (_, Some(error)) => Err(error),
        (Err(error), None) => Err(crate::h3::bad_request(error)),
        (Ok(()), None) => Ok(()),
    }
}

/// [`inline_cost_model`] for the model of a request's options.
pub(crate) fn inline_request_cost_model(
    state: &ApiState,
    options: &mut TemporalRequestOptions,
) -> Result<(), ApiError> {
    inline_cost_model(state, options.cost_model.as_mut())
}
