use std::sync::Arc;
use tokio::{sync::watch, time::Instant};

/// Admission state shared by callers of one model route. A provider's temporary
/// refusal pauses new requests, including requests that have never been sent.
#[derive(Default)]
pub struct ProviderCapacity {
    state: watch::Sender<State>,
}

#[derive(Clone, Copy, Default)]
struct State {
    retry_at: Option<Instant>,
    probing: bool,
}

impl State {
    fn blocked_until(self) -> Option<Instant> {
        self.retry_at
            .filter(|retry_at| self.probing || *retry_at > Instant::now())
    }
}

impl ProviderCapacity {
    /// While a probe is in flight, this can return an elapsed deadline. The
    /// other requests still wait for the probe to finish.
    pub fn blocked_until(&self) -> Option<Instant> {
        self.state.borrow().blocked_until()
    }

    /// Wait for a change that permits a request to try admission. Dropping the
    /// future cancels the wait without taking a slot.
    pub async fn wait_ready(&self) {
        let mut changes = self.state.subscribe();
        loop {
            let state = *changes.borrow_and_update();
            let Some(until) = state.blocked_until() else {
                return;
            };
            if state.probing {
                changes.changed().await.expect("capacity sender is alive");
            } else {
                tokio::select! {
                    _ = tokio::time::sleep_until(until) => {},
                    change = changes.changed() => change.expect("capacity sender is alive"),
                }
            }
        }
    }

    pub fn try_start(self: &Arc<Self>) -> Option<ProviderAdmission> {
        let mut admission = None;
        self.state.send_if_modified(|state| {
            if state.blocked_until().is_some() {
                return false;
            }
            admission = Some(ProviderAdmission {
                capacity: self.clone(),
                probe_at: state.retry_at,
            });
            state.probing = state.retry_at.is_some();
            state.probing
        });
        admission
    }
}

/// A recovery probe releases other callers only after a completed response.
/// Cancelling or dropping it allows another caller to try.
pub struct ProviderAdmission {
    capacity: Arc<ProviderCapacity>,
    probe_at: Option<Instant>,
}

impl ProviderAdmission {
    pub fn defer_until(&self, retry_at: Instant) {
        self.capacity.state.send_if_modified(|state| {
            if state.retry_at.is_some_and(|current| current >= retry_at) {
                return false;
            }
            state.retry_at = Some(retry_at);
            true
        });
    }

    pub fn confirm(&mut self) {
        if let Some(probe_at) = self.probe_at.take() {
            self.capacity.state.send_modify(|state| {
                if state.retry_at == Some(probe_at) {
                    state.retry_at = None;
                }
                state.probing = false;
            });
        }
    }
}

impl Drop for ProviderAdmission {
    fn drop(&mut self) {
        if self.probe_at.is_some() {
            self.capacity
                .state
                .send_modify(|state| state.probing = false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn recovery_cannot_clear_a_newer_refusal() {
        let capacity = Arc::new(ProviderCapacity::default());
        let in_flight = capacity.try_start().unwrap();
        let later_refusal = Instant::now();
        in_flight.defer_until(later_refusal - Duration::from_secs(1));
        let mut probe = capacity.try_start().unwrap();
        assert!(capacity.try_start().is_none());

        in_flight.defer_until(later_refusal);
        probe.confirm();
        let mut next_probe = capacity.try_start().unwrap();
        assert!(capacity.try_start().is_none());
        next_probe.confirm();

        let _first = capacity.try_start().unwrap();
        let _second = capacity.try_start().unwrap();
    }
}
