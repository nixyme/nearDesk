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
        // Motion cancels optional detail boosts. The delivery controller
        // already accounts for real backlog and the slowest viewer.
        if self.active(now) { requested.min(scrap::codec::BR_BEST) } else { requested }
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

pub(super) struct EncoderQuality {
    pub(super) applied: f32,
    retry: Option<(f32, Instant)>,
}

impl EncoderQuality {
    pub(super) fn new(applied: f32) -> Self {
        Self { applied, retry: None }
    }

    pub(super) fn apply(&mut self, encoder: &mut Encoder, target: f32) -> bool {
        if self.applied == target {
            return true;
        }
        if !encoder.support_changing_quality() {
            return false;
        }
        if self.retry.is_some_and(|(failed, at)| {
            // A failed boost may still need an immediate drop back to live quality.
            let restoring = failed > self.applied && target < self.applied;
            !restoring && Instant::now() < at
        }) {
            return false;
        }
        if let Err(err) = encoder.set_quality(target) {
            self.retry = Some((target, Instant::now() + Duration::from_secs(1)));
            log::debug!("Encoder could not apply the requested quality: {err}");
            return false;
        }
        self.applied = target;
        self.retry = None;
        true
    }
}

// Hardware reconfiguration can block. Report the applied pair only after the driver returns.
pub(super) fn apply_live_quality(
    encoder: &mut Encoder,
    quality: &mut f32,
    target: f32,
    setting: &mut EncoderQuality,
) {
    if setting.apply(encoder, target) {
        *quality = target;
        let bitrate = encoder.bitrate();
        log::info!("live quality: {target:?}, encoder target {bitrate} kbps");
        VIDEO_QOS.lock().unwrap().report_encoder_bitrate(bitrate, target);
    }
}

#[cfg(all(windows, feature = "vram"))]
pub(super) enum IdleDetail {
    Disabled,
    Waiting(Instant),
    Retry { after: Instant, remaining: u8 },
    Complete,
}

#[cfg(all(windows, feature = "vram"))]
impl IdleDetail {
    pub(super) fn due(&self, now: Instant) -> bool {
        match self {
            Self::Waiting(since) => now.saturating_duration_since(*since) >= Duration::from_millis(600),
            Self::Retry { after, .. } => now >= *after,
            _ => false,
        }
    }

    pub(super) fn defer_readback(&mut self, now: Instant) {
        *self = match self {
            Self::Waiting(_) => Self::Retry { after: now + Duration::from_millis(80), remaining: 1 },
            Self::Retry { remaining, .. } if *remaining > 0 => Self::Retry {
                after: now + Duration::from_millis(160), remaining: *remaining - 1,
            },
            _ => Self::Disabled,
        };
    }
}

pub(super) enum StaticEncode {
    #[cfg(all(windows, feature = "vram"))]
    Repair(usize),
    Skip,
    Plain,
    Enhance(f32),
}

impl StaticEncode {
    pub(super) fn convergence_bytes(&self, encoder: &Encoder, applied: f32, bytes: usize) -> usize {
        let ceiling = scrap::performance::STATIC_QUALITY;
        if matches!(self, Self::Enhance(target) if *target >= ceiling)
            && (applied >= ceiling || !encoder.support_changing_quality())
        {
            bytes
        } else {
            0
        }
    }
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
    Ok(plan_idle_work(state, action, required, Instant::now(), || {
        // The receipt cap controls continuous motion. A still desktop cannot
        // earn a higher rate, but input and every viewer's feedback still gate it.
        let mut qos = VIDEO_QOS.lock().unwrap();
        let guarded = qos.guarded_desktop();
        if guarded && (!state.live_desktop || state.latest_desktop.is_some()
            || !matches!(action, StaticAction::Refresh)) {
            return None;
        }
        let target = qos.qf_static_quality(&sp.name(), quality)?;
        let snapshot = if guarded { 0 } else { qos.desktop_snapshot_budget() };
        Some((target, snapshot))
    }))
}

fn plan_idle_work(
    state: &StaticRefreshState,
    action: &StaticAction,
    required: bool,
    now: Instant,
    target: impl FnOnce() -> Option<(f32, usize)>,
) -> StaticEncode {
    #[cfg(all(windows, feature = "vram"))]
    if !required && matches!(state.detail, IdleDetail::Complete) {
        // A watchdog video packet would overwrite the pixel-exact still picture.
        return StaticEncode::Skip;
    }
    // Convergence of an independent YUV picture does not restore chroma that
    // was discarded before encoding. Original BGRA is a separate, one-shot pass.
    let converged = state.latest_desktop.is_some() && !required && state.last_refresh_bytes > 0
        && matches!(action, StaticAction::Refresh);
    #[cfg(all(windows, feature = "vram"))]
    let repair = !required && !state.interval.is_zero() && state.detail.due(now);
    #[cfg(not(all(windows, feature = "vram")))]
    let repair = false;
    let target = if !required && (repair || (!converged && matches!(action, StaticAction::Refresh)))
        && !state.window_motion.active(now) {
        target()
    } else {
        None
    };
    #[cfg(all(windows, feature = "vram"))]
    // Keep large lossless snapshots off a recovering path. One predictive
    // repair can still use the cached GPU texture without reading it back.
    if repair {
        if let Some((_, limit)) = target.filter(|(_, limit)| *limit > 0) {
            return StaticEncode::Repair(limit);
        }
    }
    let elapsed = now.saturating_duration_since(state.last_refresh);
    if !required && state.live_desktop && state.latest_desktop.is_none()
        && matches!(action, StaticAction::Refresh) && state.episode_refreshes > 0
        && elapsed < state.interval && target.is_some_and(|(_, budget)| {
            elapsed < VideoQoS::refinement_spacing(state.last_refresh_bytes, budget)
        }) {
        // Keep every quality step eligible. A real capture resets this episode,
        // and the first refinement, repair pass and watchdog never wait here.
        return StaticEncode::Skip;
    }
    if converged {
        return StaticEncode::Skip;
    }
    static_encode_plan(
        action,
        required,
        target.map(|(quality, _)| quality),
        !state.interval.is_zero() && elapsed >= state.interval,
    )
}

pub(super) fn with_resource_quality<R>(
    encoder: &mut Encoder,
    setting: &mut EncoderQuality,
    quality: f32,
    plan: &StaticEncode,
    f: impl FnOnce(&mut Encoder) -> R,
) -> R {
    let StaticEncode::Enhance(target) = plan else {
        setting.apply(encoder, quality);
        return f(encoder);
    };
    if !setting.apply(encoder, quality.max(*target)) {
        setting.apply(encoder, quality);
    }
    encoder.set_static_frame(true);
    let result = f(encoder);
    encoder.set_static_frame(false);
    result
}

#[cfg(test)]
#[path = "resource_tests.rs"]
mod tests;
