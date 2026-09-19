use super::*;

pub(super) fn run(vs: VideoService) -> ResultType<()> {
    finish_cycle(super::run(vs), || {
        // The generic runner used to do this after every SWITCH as well.
        #[cfg(windows)]
        crate::platform::windows::try_change_desktop();
    })
}

fn finish_cycle(result: ResultType<()>, on_switch: impl FnOnce()) -> ResultType<()> {
    match result {
        // Refresh, codec negotiation and new viewers intentionally rebuild the
        // encoder. They must not train the shared service's failure backoff.
        Err(error) if error.to_string() == "SWITCH" => {
            on_switch();
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_planned_refreshes_preserve_recovery_without_failure_backoff() {
        let mut recoveries = 0;
        for _ in 0..32 {
            assert!(finish_cycle(Err(anyhow!("SWITCH")), || recoveries += 1).is_ok());
        }
        assert_eq!(recoveries, 32);
    }

    #[test]
    fn capture_permission_and_codec_failures_keep_the_original_error() {
        for message in ["Desktop changed", "Access denied", "encoder init failed"] {
            assert_eq!(
                finish_cycle(Err(anyhow!(message)), || panic!(
                    "real errors belong to the generic runner"
                ))
                .unwrap_err()
                .to_string(),
                message
            );
        }
        assert!(finish_cycle(Ok(()), || panic!("no restart needed")).is_ok());
    }

    #[test]
    fn an_error_that_only_mentions_switch_is_not_suppressed() {
        assert!(
            finish_cycle(Err(anyhow!("SWITCH failed: device removed")), || panic!(
                "not a planned restart"
            ))
            .is_err()
        );
    }
}
