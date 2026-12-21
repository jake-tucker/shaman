//! One local administration path for both clients. Each reply belongs to one attempt.
use super::{Administration, Arrival, Arrivals, RuntimeEvent};
use shaman_client_model::identity_step::*;
use shaman_protocol::{IdentityEnsureRequest, IdentityStrategyChoice, LocalIdentityRecordState};
use std::time::Duration;

pub(crate) fn spawn(commands: Administration, ask: IdentityAsk, arrivals: Arrivals) {
    tokio::spawn(async move {
        let send = |result| {
            let _ = arrivals.send(Arrival::Answer(RuntimeEvent::Identity(IdentityAnswer {
                id: ask.id,
                result,
            })));
        };
        if let IdentityOperation::Activate(review) = &ask.operation {
            send(
                match crate::access::prepare_serving(&commands, review).await {
                    Ok(_) => IdentityResult::ServingChanged(Ok(())),
                    Err(error) => match error
                        .downcast_ref::<shaman_protocol::SessionError>()
                        .and_then(|e| e.identity_problem.as_ref())
                    {
                        Some(problem) => IdentityResult::Failed {
                            cause: problem.cause.clone(),
                            remediation: problem.remediation.clone(),
                        },
                        None => IdentityResult::ServingChanged(Err(format!(
                            "{error}. Check saved and running state before trying again."
                        ))),
                    },
                },
            );
            return;
        }
        if ask.operation == IdentityOperation::TurnOffServing {
            let result = commands
                .mutate_setting(shaman_protocol::SettingMutation::ServingEnabled {
                    value: Some(false),
                })
                .await;
            send(match result {
                Ok(snapshot) if !snapshot.settings.serving.enabled => IdentityResult::ServingOff,
                other => IdentityResult::Failed {
                    cause: other.err().map_or_else(
                        || "Serving is still enabled.".to_owned(),
                        |error| error.to_string(),
                    ),
                    remediation: "Check the serving preference and retry.".into(),
                },
            });
            return;
        }
        let result = if let IdentityOperation::Prepare(target) = ask.operation {
            let request = match target {
                FirstUseTarget::DevelopmentDefault => IdentityEnsureRequest {
                    expected_serving: Some(ask.serving),
                    ..Default::default()
                },
                FirstUseTarget::HardwareMlDsa87 | FirstUseTarget::HardwareMlDsa65 => {
                    IdentityEnsureRequest {
                        expected_serving: Some(ask.serving),
                        strategy: Some(IdentityStrategyChoice::Hardware),
                        software_store: None,
                    }
                }
                FirstUseTarget::Hybrid => IdentityEnsureRequest {
                    expected_serving: Some(ask.serving),
                    strategy: Some(IdentityStrategyChoice::Hybrid),
                    software_store: None,
                },
                FirstUseTarget::Software(tier) => IdentityEnsureRequest {
                    expected_serving: Some(ask.serving),
                    strategy: Some(IdentityStrategyChoice::Software),
                    software_store: Some(tier),
                },
            };

            commands
                .ensure_identity(request)
                .await
                .map(|answer| answer.status)
        } else {
            timed_probe(commands.identity_status(true), |elapsed| {
                send(IdentityResult::Progress(elapsed))
            })
            .await
        };
        send(match result {
            Ok(status) => match status.record.as_ref().and_then(saved_notice) {
                Some(notice) => IdentityResult::Ready(notice),
                None if ask.operation == IdentityOperation::Probe
                    && matches!(status.record, Some(LocalIdentityRecordState::Absent)) =>
                {
                    IdentityResult::Probed(probe_result_from_status(&status))
                }
                None => IdentityResult::Failed {
                    cause: "Unable to read this machine's identity.".into(),
                    remediation: "Restore access to the saved identity and retry.".into(),
                },
            },
            Err(error) => {
                let problem = error
                    .downcast_ref::<shaman_protocol::SessionError>()
                    .and_then(|e| e.identity_problem.as_ref());
                IdentityResult::Failed {
                    cause: problem.map_or_else(|| error.to_string(), |p| p.cause.clone()),
                    remediation: problem.map_or_else(
                        || "Check access to the key stores and retry.".into(),
                        |p| p.remediation.clone(),
                    ),
                }
            }
        });
    });
}

/// All deadlines share a start so a late timer never extends the probe budget.
async fn timed_probe<T>(
    probe: impl Future<Output = anyhow::Result<T>>,
    mut progress: impl FnMut(Duration),
) -> anyhow::Result<T> {
    let start = tokio::time::Instant::now();
    tokio::pin!(probe);
    for elapsed in [SLOW_WAIT_AT, LONG_WAIT_AT] {
        tokio::select! {
        result = &mut probe => return result,
        _ = tokio::time::sleep_until(start+elapsed) => progress(elapsed),
        }
    }
    tokio::time::timeout_at(start + Duration::from_secs(10), probe)
        .await
        .map_err(|_| anyhow::anyhow!("Identity storage check timed out."))?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn stalled_probe_reports_wait_and_cancellation_then_stops_at_ten_seconds() {
        let start = tokio::time::Instant::now();
        let mut ticks = Vec::new();
        let failure = timed_probe::<()>(std::future::pending(), |_| {
            ticks.push(start.elapsed().as_secs())
        })
        .await
        .unwrap_err();
        assert_eq!(ticks, [2, 8]);
        assert_eq!(start.elapsed().as_secs(), 10);
        assert!(failure.to_string().contains("timed out"));
    }
}
