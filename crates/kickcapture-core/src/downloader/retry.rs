//! Exponential backoff with jitter.

use std::{future::Future, time::Duration};

use tokio_util::sync::CancellationToken;

use crate::{
    Error, Result,
    config::Settings,
    error::Disposition,
};

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Number of retries after the first attempt.
    pub max_retries: u32,
    pub initial_delay: Duration,
    pub max_delay: Duration,
    /// Randomize delays (+-20%) to avoid synchronized retry bursts.
    pub jitter: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 8,
            initial_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(30),
            jitter: true,
        }
    }
}

impl RetryPolicy {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            max_retries: s.recording.max_retries,
            initial_delay: Duration::from_millis(s.network.initial_retry_delay_ms),
            max_delay: Duration::from_secs(s.network.max_retry_delay_seconds.max(1)),
            jitter: true,
        }
    }

    /// Deterministic delay before retry number `retry` (1-based):
    /// `initial * 2^(retry-1)`, capped at `max_delay`.
    pub fn base_delay(&self, retry: u32) -> Duration {
        let exp = retry.saturating_sub(1).min(20);
        self.initial_delay.saturating_mul(1u32 << exp).min(self.max_delay)
    }

    pub fn delay(&self, retry: u32) -> Duration {
        let base = self.base_delay(retry);
        if self.jitter {
            base.mul_f64(0.8 + fastrand::f64() * 0.4)
        } else {
            base
        }
    }

    /// Runs `op` until it succeeds, a non-retryable error occurs, the retry
    /// budget is exhausted or `cancel` fires. `op` receives the attempt index
    /// (0 = first attempt). `Retry-After` hints are honored.
    pub async fn run<T, F, Fut>(
        &self,
        cancel: &CancellationToken,
        mut op: F,
        retryable: impl Fn(&Error) -> bool,
    ) -> Result<T>
    where
        F: FnMut(u32) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let mut attempt = 0u32;
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let err = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Error::Cancelled),
                r = op(attempt) => match r {
                    Ok(v) => return Ok(v),
                    Err(e) => e,
                },
            };
            if attempt >= self.max_retries || !retryable(&err) {
                return Err(err);
            }
            attempt += 1;
            let mut wait = self.delay(attempt);
            if let Disposition::RetryAfter(hint) = err.disposition() {
                wait = wait.max(hint);
            }
            tracing::debug!(attempt, wait_ms = wait.as_millis() as u64, error = %err, "retrying");
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Error::Cancelled),
                () = tokio::time::sleep(wait) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[test]
    fn backoff_matches_readme_schedule() {
        let p = RetryPolicy { jitter: false, ..Default::default() };
        let secs: Vec<u64> = (1..=7).map(|r| p.base_delay(r).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn jitter_stays_in_bounds() {
        let p = RetryPolicy::default();
        for _ in 0..1000 {
            let d = p.delay(3).as_secs_f64();
            assert!((3.2..=4.8).contains(&d), "{d}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retries_until_success_and_stops_on_fatal() {
        let p = RetryPolicy { max_retries: 5, ..Default::default() };
        let cancel = CancellationToken::new();
        let calls = AtomicU32::new(0);
        let v = p
            .run(
                &cancel,
                |n| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    async move {
                        if n < 2 { Err(Error::InvalidMedia("x".into())) } else { Ok(n) }
                    }
                },
                |e| e.disposition() == Disposition::Retry,
            )
            .await
            .unwrap();
        assert_eq!(v, 2);
        assert_eq!(calls.load(Ordering::Relaxed), 3);

        let r: Result<()> = p
            .run(&cancel, |_| async { Err(Error::Config("fatal".into())) }, |_| false)
            .await;
        assert!(matches!(r, Err(Error::Config(_))));
    }
}
