//! How a Cost an ACP Provider does not report is estimated: from the models.dev rates of the
//! Model's maker, and only for a Provider that has reported no cost of its own.
//!
//! ACP leaves a cost optional, so one Provider reports a running total of its session and another
//! reports nothing. An estimate stands for a Turn's work alone, and a running total restates all
//! the work of its lifetime, so a Provider whose total follows estimated Turns would have their
//! work counted twice (ADR 0054). A Provider is taken to report its costs once any of its
//! sessions, or Errands, has reported one in US dollars, and is estimated no longer from then on.
//! Only the Turns it ran before that first report can have been estimated.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::{
    pricing::{EstimatedCost, PricingRefresh, PricingSource},
    protocol::{ModelId, Usage},
};

/// The rates one ACP Provider's unreported Costs are estimated from, shared by all its sessions
/// and Errands, with whether it has shown it reports its own.
#[derive(Clone, Default)]
pub(super) struct CostEstimator {
    /// None where the runtime was built without rates, whose unreported Costs stay unknown.
    pricing: Option<Arc<PricingSource>>,
    provider_reports: Arc<AtomicBool>,
}

impl CostEstimator {
    pub(super) fn from(pricing: Arc<PricingSource>) -> Self {
        Self {
            pricing: Some(pricing),
            provider_reports: Arc::default(),
        }
    }

    /// The Provider reported a cost in US dollars: none of its work is estimated from now on.
    pub(super) fn heard_a_report(&self) {
        self.provider_reports.store(true, Ordering::Relaxed);
    }

    /// What `usage` costs at `model`'s maker's rates, read only from rates already in hand;
    /// absent where the Provider reports its own costs, or nothing prices the Model.
    pub(super) fn estimate(&self, model: &ModelId, usage: &Usage) -> Option<EstimatedCost> {
        if self.provider_reports.load(Ordering::Relaxed) {
            return None;
        }
        self.pricing
            .as_ref()?
            .estimate_cached_at_maker(model, usage)
    }

    /// Keeps the rates current for as long as what it answers is held.
    pub(super) fn keep_fresh(&self) -> Option<PricingRefresh> {
        self.pricing.as_ref().map(PricingSource::keep_fresh)
    }
}
