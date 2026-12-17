//! The punch cadence this machine's strategy layer prescribes (task 23 ②).
//!
//! The strategy layer can tune `punch_interval_ms`, but until now only the nearlink SDK's own
//! connection path read it: nearDesk dials the engine directly (`Link::connect`), which has the
//! built-in interval compiled in. That made the parameter apply to every client except the one the
//! product ships.
//!
//! Read per attempt, never cached. The layer files are the interface an agent or a person edits,
//! and a cached copy would be a second source of truth for a value whose whole point is to take
//! effect on the next attempt without a restart.

use std::path::Path;
use std::time::Duration;
pub use nearlink_strategy::{NetworkEnvironment, StrategyParams};

pub fn local_environment(verified_ipv6: bool) -> nearlink_strategy::NetworkEnvironment {
    nearlink_strategy::environment(hbb_common::nearlink_engine::outbound_candidates(), verified_ipv6, None)
}

pub fn params(environment: &nearlink_strategy::NetworkEnvironment) -> nearlink_strategy::StrategyParams {
    resolve(&nearlink_strategy::layers_dir(), environment)
}

pub fn product_params(defaults: StrategyParams, verified_ipv6: bool) -> StrategyParams {
    product_params_for(defaults, &local_environment(verified_ipv6))
}

pub fn product_params_for(defaults: StrategyParams, environment: &NetworkEnvironment) -> StrategyParams {
    nearlink_strategy::load_strategy(
        defaults, &nearlink_strategy::layers_dir(), environment,
        &nearlink_strategy::now_iso8601(),
    ).params
}

fn resolve(layers: &Path, environment: &nearlink_strategy::NetworkEnvironment) -> nearlink_strategy::StrategyParams {
    nearlink_strategy::load_strategy(
        nearlink_strategy::StrategyParams::default(), layers, environment,
        &nearlink_strategy::now_iso8601(),
    ).params
}

pub fn punch_interval() -> Duration {
    params(&local_environment(false)).punch_interval()
}

#[cfg(test)]
fn punch_interval_from(layers: &Path) -> Duration {
    resolve(layers, &local_environment(false)).punch_interval()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("nearlink-policy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the scratch layer directory");
        dir
    }

    fn write_layer(dir: &Path, id: &str, interval_ms: u64) {
        let layer = format!(
            r#"{{"version":1,"rules":[{{"id":"{id}","when":{{}},"params":{{"punch_interval_ms":{interval_ms}}},"why":"manual","source":"local_agent"}}]}}"#
        );
        std::fs::write(dir.join("10-test.json"), layer).expect("write the layer");
    }

    #[test]
    fn the_cadence_follows_the_strategy_layer_and_is_read_per_attempt() {
        let dir = scratch("cadence");
        assert_eq!(
            punch_interval_from(&dir),
            nearlink_strategy::StrategyParams::default().punch_interval(),
            "with no layers the built-in cadence must come through untouched"
        );

        write_layer(&dir, "tune-60", 60);
        assert_eq!(punch_interval_from(&dir), Duration::from_millis(60));

        // Rewriting the layer is what makes the change apply without a restart: the next attempt
        // reads the file again instead of remembering the previous resolution.
        write_layer(&dir, "tune-80", 80);
        assert_eq!(punch_interval_from(&dir), Duration::from_millis(80));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
