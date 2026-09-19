use super::*;

pub(super) enum StaticEncode {
    Skip,
    Plain,
    Enhance(f32),
}

fn static_encode_plan(
    action: &StaticAction,
    required: bool,
    target: Option<f32>,
    watchdog: bool,
) -> StaticEncode {
    if required || matches!(action, StaticAction::Burst) {
        StaticEncode::Plain
    } else if matches!(action, StaticAction::Nothing) {
        StaticEncode::Skip
    } else if let Some(target) = target {
        StaticEncode::Enhance(target)
    } else if watchdog {
        StaticEncode::Plain
    } else {
        StaticEncode::Skip
    }
}

pub(super) fn plan_static_encode(
    sp: &GenericService,
    action: &StaticAction,
    required: bool,
    quality: f32,
    state: &StaticRefreshState,
) -> ResultType<StaticEncode> {
    // An optional-work gate must not hide a newly joined viewer behind it.
    sp.snapshot(|sps| {
        if sps.has_subscribes() {
            bail!("SWITCH");
        }
        Ok(())
    })?;
    let target = if !required && matches!(action, StaticAction::Refresh) {
        VIDEO_QOS
            .lock()
            .unwrap()
            .qf_static_quality(&sp.name(), quality)
    } else {
        None
    };
    Ok(static_encode_plan(
        action,
        required,
        target,
        !state.interval.is_zero() && state.last_refresh.elapsed() >= state.interval,
    ))
}

pub(super) fn with_resource_quality<R>(
    encoder: &mut Encoder,
    quality: f32,
    target: f32,
    f: impl FnOnce(&mut Encoder) -> R,
) -> R {
    let can_boost = target > quality && encoder.support_changing_quality();
    if can_boost {
        allow_err!(encoder.set_quality(target));
    }
    encoder.set_static_frame(true);
    let result = f(encoder);
    encoder.set_static_frame(false);
    if can_boost {
        allow_err!(encoder.set_quality(quality));
    }
    result
}

#[cfg(test)]
#[path = "resource_tests.rs"]
mod tests;
