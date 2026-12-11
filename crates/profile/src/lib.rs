//! Routing profile schema and compiler. Profiles are YAML documents
//! describing mode, access rules, speeds, turn costs, and generalized-cost
//! weights; compilation turns them into per-edge metrics and customized CCH
//! weights for a specific dataset.

mod check;
mod compile;
mod components;
mod edge_cost;
mod load;
mod progress;
mod schema;
#[cfg(test)]
mod test_support;
mod turns;

pub use check::{IssueSeverity, ProfileIssue, check_profile, dataset_attribute_names};
pub use compile::{
    CompiledProfileEdges, CostBaseArcs, CostCustomizer, ServiceAreaMetric, compile_profile_bundle,
    compile_profile_bundle_with_acceleration,
    compile_profile_bundle_with_acceleration_with_progress, compile_profile_edges,
    compile_profile_metrics_with_progress, customize_acceleration, customize_service_area_metric,
    is_statically_usable,
};
pub use load::load_profile;
pub use progress::{ProfileCompileProgress, ProfileCompileStage};
pub use schema::{
    BreakdownMetric, CostComponentConfig, CostConfig, DirectionConfig, ExcludeRule, FacilityConfig,
    FacilityCost, FactorRule, FerryConfig, MaxGrade, Objective, PostedLimitPolicy,
    PreferencesConfig, ProfileDocument, ProfileHeader, ReturnConfig, ReturnGeometry,
    SlopeModelConfig, SlopePoint, SpeedRule, SpeedsConfig, TagMatch, TemporalProfileConfig,
    TurnConfig,
};
pub use turns::destination_only_entry_cost;
