use super::*;

pub(super) fn supports_latest_encoding(codec: CodecFormat) -> bool {
    // Full-screen H.26x keyframes amplify 4K traffic. Once queued, even a latest
    // picture must finish on the reliable stream; prediction plus receipts bounds it.
    matches!(codec, CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1)
}

#[derive(Default)]
pub(super) struct WindowMotion {
    #[cfg(any(windows, test))]
    last_check: Option<Instant>,
    last_move: Option<Instant>,
    last_picture: Option<Instant>,
}

impl WindowMotion {
    pub(super) fn on_picture(&mut self, now: Instant, damage: scrap::DesktopDamage) -> bool {
        let from_idle = self.last_picture.replace(now)
            .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(250));
        if damage == scrap::DesktopDamage::LargeMove
            || (from_idle && damage == scrap::DesktopDamage::LargeRedraw)
        {
            self.last_move = Some(now);
            return true;
        }
        false
    }

    #[cfg(any(windows, test))]
    pub(super) fn observe(&mut self, now: Instant, moving: impl FnOnce() -> bool) -> bool {
        if self.last_check.is_some_and(|t| now.duration_since(t) < Duration::from_millis(25)) {
            return false;
        }
        self.last_check = Some(now);
        if moving() {
            self.last_move = Some(now);
        } else if !self.active(now) {
            return self.last_move.take().is_some();
        }
        false
    }

    fn active(&self, now: Instant) -> bool {
        // Retain the motion bitrate through the final compositor repaint.
        self.last_move.is_some_and(|t| now.duration_since(t) < Duration::from_millis(250))
    }

    pub(super) fn quality(&self, now: Instant, requested: f32) -> f32 {
        if self.active(now) { requested.min(scrap::codec::BR_SPEED) } else { requested }
    }
}

#[cfg(windows)]
pub(super) fn window_moving_on_display(origin: (i32, i32), width: usize, height: usize) -> bool {
    use winapi::um::winuser::{GetGUIThreadInfo, GetWindowRect, GUITHREADINFO, GUI_INMOVESIZE};
    unsafe {
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(0, &mut info) == 0 || info.flags & GUI_INMOVESIZE == 0
            || info.hwndMoveSize.is_null()
        {
            return false;
        }
        let mut rect = std::mem::zeroed();
        if GetWindowRect(info.hwndMoveSize, &mut rect) == 0 {
            return false;
        }
        rect.right > origin.0 && rect.bottom > origin.1
            && i64::from(rect.left) < i64::from(origin.0) + width as i64
            && i64::from(rect.top) < i64::from(origin.1) + height as i64
    }
}

// Hardware reconfiguration can block. Report the applied pair only after the driver returns.
pub(super) fn apply_live_quality(encoder: &mut Encoder, quality: &mut f32, target: f32, retry_at: &mut Option<Instant>) {
    let now = Instant::now();
    if retry_at.is_some_and(|at| now < at) { return; }
    match encoder.set_quality(target) {
        Ok(()) => {
            *quality = target;
            *retry_at = None;
            let bitrate = encoder.bitrate();
            VIDEO_QOS.lock().unwrap().report_encoder_bitrate(bitrate, target);
        }
        Err(error) => {
            *retry_at = Some(now + Duration::from_secs(1));
            log::debug!("Encoder could not apply the requested quality: {error}");
        }
    }
}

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
    // A standalone picture gets no progressive refinement from encoding identical
    // pixels again after the static-quality pass. New subscribers were handled above.
    if state.latest_desktop.is_some() && !required && state.last_refresh_bytes > 0
        && matches!(action, StaticAction::Refresh)
    {
        return Ok(StaticEncode::Skip);
    }
    let target = if !required && !state.window_motion.active(Instant::now())
        && matches!(action, StaticAction::Refresh) {
        let mut qos = VIDEO_QOS.lock().unwrap();
        qos.qf_static_quality(&sp.name(), quality).map(|target| {
            if state.live_desktop && state.latest_desktop.is_none() {
                qos.live_desktop_quality(target)
            } else { target }
        })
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
