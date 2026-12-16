//! Opportunistic Select scoring for blocking proxy workers, never the async executor.
use crate::select_runtime::{
    OriginalScoringGroup, OriginalScoringRequest, QueuePolicy, ResidentScorer, ScoreTicket,
    SelectRuntimeConfig,
};
use std::{
    path::Path,
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};
use tokenfold_core::fit::{CancellationToken, GroupScore, ScoreMetadata};

enum State {
    Warming(ScoreTicket),
    Ready,
    Restart,
    Disabled,
}

pub struct HybridRuntime {
    worker: ResidentScorer,
    state: Mutex<State>,
}

impl HybridRuntime {
    pub fn new(path: &Path) -> Result<Self, String> {
        let config =
            SelectRuntimeConfig::from_path(path).map_err(|_| "invalid Select runtime approval")?;
        let worker = ResidentScorer::new(
            config,
            QueuePolicy {
                max_pending_scores: 0,
                ..Default::default()
            },
        )
        .map_err(|_| "cannot start Select dispatcher")?;
        let warmup = worker
            .warmup()
            .map_err(|_| "cannot schedule Select warmup")?;
        Ok(Self {
            worker,
            state: Mutex::new(State::Warming(warmup)),
        })
    }

    /// Skip cold or busy workers rather than queueing behind another request.
    pub fn scores(&self, query: &str, groups: &[String], budget: Duration) -> Option<Vec<f64>> {
        let deadline = Instant::now().checked_add(budget)?;
        let mut state = self.state.try_lock().ok()?;
        match &*state {
            State::Warming(ticket) => {
                if ticket.try_take()?.outcome.is_err() {
                    // Do not repeatedly launch a misconfigured worker on incoming traffic.
                    *state = State::Disabled;
                    return None;
                }
                *state = State::Ready;
            }
            State::Restart => {
                *state = State::Warming(self.worker.warmup().ok()?);
                return None;
            }
            State::Disabled => return None,
            State::Ready => {}
        }
        if !(2..=24).contains(&groups.len())
            || query.len() > 4096
            || budget.is_zero()
            || groups
                .iter()
                .try_fold(0usize, |size, text| size.checked_add(text.len()))?
                > 1024 * 1024
        {
            return None;
        }
        let request = OriginalScoringRequest {
            query: query.to_owned(),
            groups: groups
                .iter()
                .enumerate()
                .map(|(index, text)| OriginalScoringGroup {
                    id: index.to_string(),
                    text: text.clone(),
                })
                .collect(),
        };
        let ticket = self
            .worker
            .submit(request, CancellationToken::default(), deadline)
            .ok()?;
        // Dispatcher deadlines cover admission only. Dropping an unfinished ticket
        // cancels inference and retires the child; the next request schedules warmup.
        *state = State::Restart;
        let (tx, rx) = mpsc::channel();
        ticket.on_complete(Box::new(move || {
            let _ = tx.send(());
        }));
        rx.recv_timeout(deadline.checked_duration_since(Instant::now())?)
            .ok()?;
        let result = ticket.try_take()?;
        let scores = result.outcome.ok()?;
        *state = State::Ready;
        if Instant::now() >= deadline {
            return None;
        }
        qualified(scores, &result.metadata, groups.len())
    }
}

// The dispatcher has already verified ordered IDs, revision and finite scores.
fn qualified(scores: Vec<GroupScore>, metadata: &ScoreMetadata, count: usize) -> Option<Vec<f64>> {
    if scores.len() != count
        || metadata.outside_training_group_counts
        || metadata.cross_window_context_unqualified
    {
        return None;
    }
    Some(scores.into_iter().map(|group| group.score).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_approval_never_starts_a_worker() {
        assert!(HybridRuntime::new(Path::new("")).is_err());
    }

    #[test]
    fn requires_complete_single_window_in_distribution_scores() {
        let scores = || {
            vec![
                GroupScore {
                    id: "0".into(),
                    score: 0.7,
                },
                GroupScore {
                    id: "1".into(),
                    score: 0.1,
                },
            ]
        };
        let mut metadata = ScoreMetadata::default();
        assert_eq!(qualified(scores(), &metadata, 2), Some(vec![0.7, 0.1]));
        assert!(qualified(scores(), &metadata, 3).is_none());
        metadata.outside_training_group_counts = true;
        assert!(qualified(scores(), &metadata, 2).is_none());
        metadata.outside_training_group_counts = false;
        metadata.cross_window_context_unqualified = true;
        assert!(qualified(scores(), &metadata, 2).is_none());
    }
}
