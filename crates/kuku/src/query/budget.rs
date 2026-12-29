use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use tokio::sync::{OwnedSemaphorePermit, watch};

use crate::{Error, Result};

use tokio::sync::Semaphore;

pub(super) async fn acquire_model_permit(
    capacity: &Arc<Semaphore>,
    cancel: &mut watch::Receiver<Option<crate::StopSource>>,
) -> Result<Option<OwnedSemaphorePermit>> {
    tokio::select! {
        biased;
        _ = cancel.wait_for(Option::is_some) => Ok(None),
        permit = capacity.clone().acquire_owned() => permit
            .map(Some)
            .map_err(|_| Error::InvalidArgument("session model capacity is closed".into())),
    }
}

/// Shared by every Agent, provider retry and compaction during one open Session.
#[derive(Debug)]
pub(crate) struct ModelBudget(Option<AtomicU64>);

impl ModelBudget {
    pub(crate) fn new(limit: Option<u64>) -> Self {
        Self(limit.map(AtomicU64::new))
    }

    pub(super) fn exhausted(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|remaining| remaining.load(Ordering::Relaxed) == 0)
    }

    fn take(&self, keep: u64) -> bool {
        self.0.as_ref().is_none_or(|remaining| {
            remaining
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                    value.checked_sub(1).filter(|left| *left >= keep)
                })
                .is_ok()
        })
    }

    pub(super) fn try_reserve_compaction(&self, manual: bool) -> bool {
        self.take(u64::from(!manual))
    }

    pub(super) fn reserve(&self) -> Result<()> {
        self.take(0).then_some(()).ok_or_else(|| {
            Error::InvalidArgument(
                "model request limit exhausted for this open session; no request was dispatched"
                    .into(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_takes_priority_over_an_available_model_slot() {
        let capacity = Arc::new(Semaphore::new(1));
        let (_send, mut cancel) = watch::channel(Some(crate::StopSource::Host));
        assert!(
            acquire_model_permit(&capacity, &mut cancel)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(capacity.available_permits(), 1);
    }

    #[test]
    fn automatic_compaction_leaves_budget_for_the_replacement_request() {
        let budget = ModelBudget::new(Some(2));
        assert!(budget.try_reserve_compaction(false));
        assert!(!budget.try_reserve_compaction(false));
        budget.reserve().unwrap();
        assert!(budget.exhausted());
        assert!(budget.reserve().is_err());
    }
}
