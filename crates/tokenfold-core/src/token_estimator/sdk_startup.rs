//! Keep cold provider SDK tokenizer initialization off the deadline caller.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{ModelSpec, ModelTokenizer, TokenEstimator, for_model};

pub(super) fn prepare(
    model: Option<&'static ModelSpec>,
    remaining: Option<Duration>,
) -> Option<bool> {
    if remaining.is_some_and(|time| time.is_zero()) {
        return None;
    }
    let tokenizer = model.map_or(ModelTokenizer::O200kBase, |model| model.tokenizer);
    if initialized(tokenizer) {
        return Some(true);
    }
    static DEFAULT: Startup = Startup::new();
    static CL100K: Startup = Startup::new();
    static SMOLLM2: Startup = Startup::new();
    let startup = match tokenizer {
        ModelTokenizer::Cl100kBase => &CL100K,
        ModelTokenizer::Smollm2 => &SMOLLM2,
        _ => &DEFAULT,
    };
    startup.wait_for(remaining, move || {
        let _ = for_model(model).info();
    })
}

pub(super) fn initialized(tokenizer: ModelTokenizer) -> bool {
    #[cfg(feature = "hf-tokenizer")]
    if tokenizer == ModelTokenizer::Smollm2 {
        return super::huggingface::smollm2_ready();
    }
    #[cfg(feature = "tiktoken")]
    return if tokenizer == ModelTokenizer::Cl100kBase {
        super::CL100K.get().is_some()
    } else {
        super::O200K.get().is_some()
    };
    #[cfg(not(feature = "tiktoken"))]
    true
}

struct Startup {
    started: OnceLock<bool>,
    ready: Mutex<Option<bool>>,
    finished: Condvar,
}

impl Startup {
    const fn new() -> Self {
        Self {
            started: OnceLock::new(),
            ready: Mutex::new(None),
            finished: Condvar::new(),
        }
    }

    fn wait_for(
        &'static self,
        remaining: Option<Duration>,
        initialize: impl FnOnce() + Send + 'static,
    ) -> Option<bool> {
        if remaining.is_some_and(|time| time.is_zero()) {
            return None;
        }
        let start = Instant::now();
        if !self.started.get_or_init(|| {
            std::thread::Builder::new()
                .name("tokenfold-sdk-tokenizer".into())
                .spawn(move || {
                    let ready =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(initialize)).is_ok();
                    *self.ready.lock().unwrap() = Some(ready);
                    self.finished.notify_all();
                })
                .is_ok()
        }) {
            return Some(false);
        }
        let ready = self.ready.lock().unwrap();
        // Reserve time for OS timer granularity and returning the unchanged wire response.
        // In particular, do not park a first call with a budget of 25 ms or less.
        let wait = remaining.map_or(Duration::ZERO, |time| {
            time.saturating_sub(start.elapsed() + Duration::from_millis(25))
        });
        if wait.is_zero() || ready.is_some() {
            return *ready;
        }
        let (ready, _) = self
            .finished
            .wait_timeout_while(ready, wait, |state| state.is_none())
            .unwrap();
        *ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn cold_callers_share_one_initialization() {
        static STARTUP: Startup = Startup::new();
        static INITIALIZATIONS: AtomicUsize = AtomicUsize::new(0);
        let (stop, unblock) = std::sync::mpsc::channel();
        let (started, running) = std::sync::mpsc::channel();
        assert_eq!(
            STARTUP.wait_for(Some(Duration::ZERO), || panic!(
                "expired caller started a worker"
            )),
            None
        );
        let unblock = std::sync::Arc::new(Mutex::new(unblock));
        let callers = Barrier::new(3);
        std::thread::scope(|scope| {
            let lanes: Vec<_> = (0..3)
                .map(|_| {
                    let callers = &callers;
                    let started = started.clone();
                    let unblock = unblock.clone();
                    scope.spawn(move || {
                        callers.wait();
                        STARTUP.wait_for(None, move || {
                            assert_eq!(INITIALIZATIONS.fetch_add(1, Ordering::Relaxed), 0);
                            started.send(()).unwrap();
                            unblock
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(5))
                                .unwrap();
                        })
                    })
                })
                .collect();
            for lane in lanes {
                assert_eq!(lane.join().unwrap(), None);
            }
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        stop.send(()).unwrap();
        assert_eq!(
            STARTUP.wait_for(Some(Duration::from_secs(5)), || panic!("started twice")),
            Some(true)
        );
        assert_eq!(INITIALIZATIONS.load(Ordering::Relaxed), 1);
    }
}
