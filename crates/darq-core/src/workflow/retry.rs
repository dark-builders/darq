use std::time::Duration;

use crate::workflow::WorkflowError;

pub struct RetryConfig {
    pub max_retries: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30000,
        }
    }
}

pub async fn with_retry<F, Fut, T>(
    config: &RetryConfig,
    operation_name: &str,
    mut operation: F,
) -> Result<T, WorkflowError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, WorkflowError>>,
{
    let mut last_error = None;
    for attempt in 0..=config.max_retries {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(e) if e.is_retryable() => {
                tracing::warn!(
                    attempt = attempt + 1,
                    max = config.max_retries + 1,
                    error = %e,
                    "{operation_name}: retryable error"
                );
                last_error = Some(e);
                if attempt < config.max_retries {
                    let delay =
                        exponential_backoff(attempt, config.base_delay_ms, config.max_delay_ms);
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(WorkflowError::Retryable {
        attempt: config.max_retries + 1,
        max: config.max_retries + 1,
        reason: last_error
            .unwrap_or_else(|| WorkflowError::Config("unknown".into()))
            .to_string(),
    })
}

fn exponential_backoff(attempt: u32, base_ms: u64, max_ms: u64) -> u64 {
    2u64.checked_pow(attempt)
        .and_then(|v| v.checked_mul(base_ms))
        .unwrap_or(max_ms)
        .min(max_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[tokio::test]
    async fn test_retry_succeeds_on_first_attempt() {
        let config = RetryConfig {
            max_retries: 3,
            base_delay_ms: 1,
            max_delay_ms: 10,
        };
        let result = with_retry(&config, "test", || async {
            Ok::<_, WorkflowError>("success")
        })
        .await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "success");
    }

    #[tokio::test]
    async fn test_retry_succeeds_after_two_failures() {
        let config = RetryConfig {
            max_retries: 3,
            base_delay_ms: 1,
            max_delay_ms: 10,
        };
        let attempts = AtomicU32::new(0);
        let result = with_retry(&config, "test", || async {
            let n = attempts.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                Err(WorkflowError::AgentTransient("timeout".into()))
            } else {
                Ok("recovered")
            }
        })
        .await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "recovered");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn test_retry_exhausted_after_max_attempts() {
        let config = RetryConfig {
            max_retries: 2,
            base_delay_ms: 1,
            max_delay_ms: 10,
        };
        let result = with_retry(&config, "test", || async {
            Err::<String, _>(WorkflowError::AgentTransient("spawn failed".into()))
        })
        .await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("attempt 3"));
    }

    #[tokio::test]
    async fn test_retry_stops_immediately_on_non_retryable() {
        let config = RetryConfig {
            max_retries: 3,
            base_delay_ms: 1,
            max_delay_ms: 10,
        };
        let attempts = AtomicU32::new(0);
        let result = with_retry(&config, "test", || async {
            attempts.fetch_add(1, Ordering::SeqCst);
            Err::<String, _>(WorkflowError::Config("bad config".into()))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_exponential_backoff_increases() {
        assert_eq!(exponential_backoff(0, 1000, 30000), 1000);
        assert_eq!(exponential_backoff(1, 1000, 30000), 2000);
        assert_eq!(exponential_backoff(2, 1000, 30000), 4000);
        assert_eq!(exponential_backoff(3, 1000, 30000), 8000);
        assert_eq!(exponential_backoff(10, 1000, 30000), 30000);
    }
}
