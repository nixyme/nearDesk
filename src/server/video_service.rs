// 24FPS (actually 23.976FPS) is what video professionals ages ago determined to be the
// slowest playback rate that still looks smooth enough to feel real.
// Our eyes can see a slight difference and even though 30FPS actually shows
// more information and is more realistic.
// 60FPS is commonly used in game, teamviewer 12 support this for video editing user.

// how to capture with mouse cursor:
// https://docs.microsoft.com/zh-cn/windows/win32/direct3ddxgi/desktop-dup-api?redirectedfrom=MSDN

// RECORD: The following Project has implemented audio capture, hardware codec and mouse cursor drawn.
// https://github.com/PHZ76/DesktopSharing

// dxgi memory leak issue
// https://stackoverflow.com/questions/47801238/memory-leak-in-creating-direct2d-device
// but per my test, it is more related to AcquireNextFrame,
// https://forums.developer.nvidia.com/t/dxgi-outputduplication-memory-leak-when-using-nv-but-not-amd-drivers/108582

// to-do:
// https://slhck.info/video/2017/03/01/rate-control.html

use super::{
    display_service::check_display_changed, service::ServiceTmpl,
    video_qos::{InputActivity, VideoQoS, FLOOR_FPS},
    *,
};
#[cfg(target_os = "linux")]
use crate::common::SimpleCallOnReturn;
#[cfg(target_os = "linux")]
use crate::platform::linux::is_x11;
use crate::privacy_mode::{get_privacy_mode_conn_id, INVALID_PRIVACY_MODE_CONN_ID};
#[cfg(windows)]
use crate::{
    platform::windows::is_process_consent_running,
    privacy_mode::{is_current_privacy_mode_impl, PRIVACY_MODE_IMPL_WIN_MAG},
    ui_interface::is_installed,
};
use hbb_common::{anyhow::anyhow, config};
#[cfg(feature = "hwcodec")]
use scrap::hwcodec::{HwRamEncoder, HwRamEncoderConfig};
#[cfg(feature = "vram")]
use scrap::vram::{VRamEncoder, VRamEncoderConfig};
#[cfg(not(windows))]
use scrap::Capturer;
use scrap::{
    aom::AomEncoderConfig,
    codec::{Encoder, EncoderCfg, Quality},
    record::{AsyncRecorder as Recorder, RecorderContext},
    vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
    CodecFormat, Display, EncodeInput, TraitCapturer, TraitPixelBuffer,
};
#[cfg(windows)]
use std::io::ErrorKind::ConnectionReset;
#[cfg(windows)]
use std::sync::Once;
use std::{
    collections::HashSet,
    io::ErrorKind::WouldBlock,
    ops::{Deref, DerefMut},
    sync::mpsc,
    time::{self, Duration, Instant},
};

mod restart;
#[cfg(windows)]
mod capture_fallback;
#[cfg(all(windows, feature = "vram"))]
mod interaction;

pub(super) fn note_interaction() {
    #[cfg(all(windows, feature = "vram"))]
    interaction::note(interaction::Target::Pointer);
}

pub(super) fn note_key_interaction() {
    #[cfg(all(windows, feature = "vram"))]
    interaction::note(interaction::Target::Caret);
}

pub(super) fn idle_region_credit() -> usize {
    if INPUT_ACTIVITY.active() {
        return 0;
    }
    let qos = VIDEO_QOS.lock().unwrap();
    if qos.guarded_desktop() { 0 } else { qos.desktop_snapshot_budget() }
}

pub const OPTION_REFRESH: &'static str = "refresh";
#[cfg(test)]
#[path = "video_service/latest_desktop_tests.rs"]
mod latest_desktop_tests;

const OPTION_PREDICTIVE_CODEC: &str = "latest-desktop-predictive-codec";

#[cfg(windows)]
const DXGI_RECOVERY_LIMIT: usize = 3;
#[cfg(windows)]
const DXGI_RECOVERY_WINDOW: Duration = Duration::from_secs(10);

#[cfg(windows)]
struct DxgiRecoveryState {
    attempts: usize,
    window_started: Option<Instant>,
    fallback_pending: bool,
}

#[cfg(windows)]
impl DxgiRecoveryState {
    fn new() -> Self {
        Self {
            attempts: 0,
            window_started: None,
            fallback_pending: false,
        }
    }

    fn next_attempt(&mut self) -> Option<usize> {
        if self
            .window_started
            .map(|started| started.elapsed() > DXGI_RECOVERY_WINDOW)
            .unwrap_or(true)
        {
            self.attempts = 0;
            self.window_started = Some(Instant::now());
        }
        if self.attempts >= DXGI_RECOVERY_LIMIT {
            self.fallback_pending = true;
            return None;
        }
        self.attempts += 1;
        Some(self.attempts)
    }

    fn take_fallback_pending(&mut self) -> bool {
        std::mem::take(&mut self.fallback_pending)
    }
}

enum CaptureNotice {
    Fetched((i32, Option<Instant>)),
    CheckRefresh,
}
type FrameFetchedNotifierSender = mpsc::Sender<CaptureNotice>;
type FrameFetchedNotifierReceiver = Arc<Mutex<mpsc::Receiver<CaptureNotice>>>;

lazy_static::lazy_static! {
    static ref FRAME_FETCHED_NOTIFIERS: Mutex<HashMap<usize, (FrameFetchedNotifierSender, FrameFetchedNotifierReceiver)>> = Mutex::new(HashMap::default());

    // display_idx -> set of conn id.
    // Used to record which connections need to be notified when
    // 1. A new frame is received from a web client.
    //   Because web client does not send the display index in message `VideoReceived`.
    // 2. The client is closing.
    static ref DISPLAY_CONN_IDS: Arc<Mutex<HashMap<usize, HashSet<i32>>>> = Default::default();
    pub(super) static ref INPUT_ACTIVITY: InputActivity = InputActivity::default();
    pub static ref VIDEO_QOS: Arc<Mutex<VideoQoS>> =
        Arc::new(Mutex::new(VideoQoS::quality_first().with_input_activity(INPUT_ACTIVITY.clone())));
    pub static ref IS_UAC_RUNNING: Arc<Mutex<bool>> = Default::default();
    pub static ref IS_FOREGROUND_WINDOW_ELEVATED: Arc<Mutex<bool>> = Default::default();
    static ref SCREENSHOTS: Mutex<HashMap<(VideoSource, usize), Screenshot>> = Default::default();
}

struct Screenshot {
    sid: String,
    tx: Sender,
    restore_vram: bool,
}

#[inline]
pub fn notify_video_frame_fetched(display_idx: usize, conn_id: i32, frame_tm: Option<Instant>) {
    if let Some(notifier) = FRAME_FETCHED_NOTIFIERS.lock().unwrap().get(&display_idx) {
        notifier.0.send(CaptureNotice::Fetched((conn_id, frame_tm))).ok();
    }
}

#[inline]
pub fn notify_video_frame_fetched_by_conn_id(conn_id: i32, frame_tm: Option<Instant>) {
    let vec_display_idx: Vec<usize> = {
        let display_conn_ids = DISPLAY_CONN_IDS.lock().unwrap();
        display_conn_ids
            .iter()
            .filter_map(|(display_idx, conn_ids)| {
                if conn_ids.contains(&conn_id) {
                    Some(*display_idx)
                } else {
                    None
                }
            })
            .collect()
    };
    let notifiers = FRAME_FETCHED_NOTIFIERS.lock().unwrap();
    for display_idx in vec_display_idx {
        if let Some(notifier) = notifiers.get(&display_idx) {
            notifier.0.send(CaptureNotice::Fetched((conn_id, frame_tm))).ok();
        }
    }
}

pub(super) fn wake_for_refresh(service: &str) {
    let Some(display) = [VideoSource::Monitor, VideoSource::Camera].into_iter()
        .find_map(|source| service.strip_prefix(source.service_name_prefix()))
        .and_then(|index| index.parse::<usize>().ok()) else { return; };
    if let Some((sender, _)) = FRAME_FETCHED_NOTIFIERS.lock().unwrap().get(&display) {
        let _ = sender.send(CaptureNotice::CheckRefresh);
    }
}

struct VideoFrameController {
    display_idx: usize,
    cur: Instant,
    send_conn_ids: HashSet<i32>,
}

impl VideoFrameController {
    fn new(display_idx: usize) -> Self {
        Self {
            display_idx,
            cur: Instant::now(),
            send_conn_ids: HashSet::new(),
        }
    }

    fn reset(&mut self) {
        self.send_conn_ids.clear();
    }

    fn set_send(&mut self, tm: Instant, conn_ids: HashSet<i32>) {
        if !conn_ids.is_empty() {
            self.cur = tm;
            self.send_conn_ids = conn_ids;
            DISPLAY_CONN_IDS
                .lock()
                .unwrap()
                .insert(self.display_idx, self.send_conn_ids.clone());
        }
    }

    fn can_advance(&self, fetched_conn_ids: &HashSet<i32>) -> bool {
        self.send_conn_ids.is_empty() || !fetched_conn_ids.is_disjoint(&self.send_conn_ids)
    }

    fn wait_for_receipt_or_refresh(
        &mut self, fetched: &mut HashSet<i32>, sp: &GenericService, timeout_ms: u64,
    ) -> bool {
        self.try_wait_next(fetched, timeout_ms);
        // A discarded picture cannot produce a receipt. The capture loop
        // must be able to refresh its encoder without advancing any viewer.
        self.can_advance(fetched) || sp.is_option_true(OPTION_REFRESH)
    }

    fn try_wait_next(&mut self, fetched_conn_ids: &mut HashSet<i32>, timeout_millis: u64) {
        if self.send_conn_ids.is_empty() && timeout_millis != 0 {
            return;
        }
        let receiver = FRAME_FETCHED_NOTIFIERS
            .lock()
            .unwrap()
            .get(&self.display_idx)
            .map(|n| n.1.clone());
        let Some(receiver) = receiver else { return };
        let receiver = receiver.lock().unwrap();
        if let Ok(first) = receiver.recv_timeout(Duration::from_millis(timeout_millis)) {
            for notice in std::iter::once(first).chain(receiver.try_iter()) {
                if let CaptureNotice::Fetched((id, _)) = notice {
                    fetched_conn_ids.insert(id);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum VideoSource {
    Monitor,
    Camera,
}

impl VideoSource {
    pub fn service_name_prefix(&self) -> &'static str {
        match self {
            VideoSource::Monitor => "monitor",
            VideoSource::Camera => "camera",
        }
    }

    pub fn is_monitor(&self) -> bool {
        matches!(self, VideoSource::Monitor)
    }

    pub fn is_camera(&self) -> bool {
        matches!(self, VideoSource::Camera)
    }
}

#[derive(Clone)]
pub struct VideoService {
    sp: GenericService,
    idx: usize,
    source: VideoSource,
    #[cfg(windows)]
    dxgi_recovery_state: Arc<Mutex<DxgiRecoveryState>>,
}

impl Deref for VideoService {
    type Target = ServiceTmpl<ConnInner>;

    fn deref(&self) -> &Self::Target {
        &self.sp
    }
}

impl DerefMut for VideoService {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sp
    }
}

pub fn get_service_name(source: VideoSource, idx: usize) -> String {
    format!("{}{}", source.service_name_prefix(), idx)
}

pub fn new(source: VideoSource, idx: usize) -> GenericService {
    let _ = FRAME_FETCHED_NOTIFIERS
        .lock()
        .unwrap()
        .entry(idx)
        .or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            (tx, Arc::new(Mutex::new(rx)))
        });
    let vs = VideoService {
        sp: GenericService::new(get_service_name(source, idx), true),
        idx,
        source,
        #[cfg(windows)]
        dxgi_recovery_state: Arc::new(Mutex::new(DxgiRecoveryState::new())),
    };
    GenericService::run_worker(&vs, restart::run, source.is_monitor());
    vs.sp
}

// Capturer object is expensive, avoiding to create it frequently.
fn create_capturer(
    privacy_mode_id: i32,
    display: Display,
    _current: usize,
    _portable_service_running: bool,
) -> ResultType<Box<dyn TraitCapturer>> {
    #[cfg(not(windows))]
    let c: Option<Box<dyn TraitCapturer>> = None;
    #[cfg(windows)]
    let mut c: Option<Box<dyn TraitCapturer>> = None;
    if privacy_mode_id > 0 {
        #[cfg(windows)]
        {
            // Windows Mode 1 can cover every local monitor with overlay windows,
            // but the legacy magnifier capture backend is still single-monitor
            // constrained. Keep display-switch gating aligned with that backend
            // limit, not just the overlay coverage.
            if let Some(c1) = crate::privacy_mode::win_mag::create_capturer(
                privacy_mode_id,
                display.origin(),
                display.width(),
                display.height(),
            )? {
                c = Some(Box::new(c1));
            }
        }
    }

    match c {
        Some(c1) => return Ok(c1),
        None => {
            #[cfg(windows)]
            {
                log::debug!("Create capturer dxgi|gdi");
                return crate::portable_service::client::create_capturer(
                    _current,
                    display,
                    _portable_service_running,
                );
            }
            #[cfg(not(windows))]
            {
                log::debug!("Create capturer from scrap");
                return Ok(Box::new(
                    Capturer::new(display).with_context(|| "Failed to create capturer")?,
                ));
            }
        }
    };
}

// This function works on privacy mode. Windows only for now.
pub fn test_create_capturer(
    privacy_mode_id: i32,
    display_idx: usize,
    timeout_millis: u64,
) -> String {
    let test_begin = Instant::now();
    loop {
        let err = match Display::all() {
            Ok(mut displays) => {
                if displays.len() <= display_idx {
                    anyhow!(
                        "Failed to get display {}, the displays' count is {}",
                        display_idx,
                        displays.len()
                    )
                } else {
                    let display = displays.remove(display_idx);
                    match create_capturer(privacy_mode_id, display, display_idx, false) {
                        Ok(_) => return "".to_owned(),
                        Err(e) => e,
                    }
                }
            }
            Err(e) => e.into(),
        };
        if test_begin.elapsed().as_millis() >= timeout_millis as _ {
            return err.to_string();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

// Note: This function is extremely expensive, do not call it frequently.
#[cfg(windows)]
fn check_uac_switch(privacy_mode_id: i32, capturer_privacy_mode_id: i32) -> ResultType<()> {
    if capturer_privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
        && is_current_privacy_mode_impl(PRIVACY_MODE_IMPL_WIN_MAG)
    {
        if !is_installed() {
            if privacy_mode_id != capturer_privacy_mode_id {
                if !is_process_consent_running()? {
                    bail!("consent.exe is not running");
                }
            }
            if is_process_consent_running()? {
                bail!("consent.exe is running");
            }
        }
    }
    Ok(())
}

pub(super) struct CapturerInfo {
    pub origin: (i32, i32),
    pub width: usize,
    pub height: usize,
    pub ndisplay: usize,
    pub current: usize,
    pub privacy_mode_id: i32,
    pub _capturer_privacy_mode_id: i32,
    pub capturer: Box<dyn TraitCapturer>,
}

impl Deref for CapturerInfo {
    type Target = Box<dyn TraitCapturer>;

    fn deref(&self) -> &Self::Target {
        &self.capturer
    }
}

impl DerefMut for CapturerInfo {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.capturer
    }
}

fn get_capturer_monitor(
    current: usize,
    portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    #[cfg(target_os = "linux")]
    {
        if !is_x11() {
            return super::wayland::get_capturer_for_display(current);
        }
    }

    let mut displays = Display::all()?;
    let ndisplay = displays.len();
    if ndisplay <= current {
        bail!(
            "Failed to get display {}, displays len: {}",
            current,
            ndisplay
        );
    }

    let display = displays.remove(current);

    #[cfg(target_os = "linux")]
    if let Display::X11(inner) = &display {
        if let Err(err) = inner.get_shm_status() {
            log::warn!(
                "MIT-SHM extension not working properly on select X11 server: {:?}",
                err
            );
        }
    }

    let (origin, width, height) = (display.origin(), display.width(), display.height());
    let name = display.name();
    log::debug!(
        "#displays={}, current={}, origin: {:?}, width={}, height={}, cpus={}/{}, name:{}",
        ndisplay,
        current,
        &origin,
        width,
        height,
        num_cpus::get_physical(),
        num_cpus::get(),
        &name,
    );

    let privacy_mode_id = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    #[cfg(not(windows))]
    let capturer_privacy_mode_id = privacy_mode_id;
    #[cfg(windows)]
    let mut capturer_privacy_mode_id = privacy_mode_id;
    #[cfg(windows)]
    {
        if capturer_privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
            && is_current_privacy_mode_impl(PRIVACY_MODE_IMPL_WIN_MAG)
        {
            if !is_installed() {
                if is_process_consent_running()? {
                    capturer_privacy_mode_id = INVALID_PRIVACY_MODE_CONN_ID;
                }
            }
        }
    }
    log::debug!(
        "Try create capturer with capturer privacy mode id {}",
        capturer_privacy_mode_id,
    );

    if privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID {
        if privacy_mode_id != capturer_privacy_mode_id {
            log::info!("In privacy mode, but show UAC prompt window for now");
        } else {
            log::info!("In privacy mode, the peer side cannot watch the screen");
        }
    }
    let capturer = create_capturer(
        capturer_privacy_mode_id,
        display,
        current,
        portable_service_running,
    )?;
    Ok(CapturerInfo {
        origin,
        width,
        height,
        ndisplay,
        current,
        privacy_mode_id,
        _capturer_privacy_mode_id: capturer_privacy_mode_id,
        capturer,
    })
}

fn get_capturer_camera(current: usize) -> ResultType<CapturerInfo> {
    let cameras = camera::Cameras::get_sync_cameras();
    let ncamera = cameras.len();
    if ncamera <= current {
        bail!("Failed to get camera {}, cameras len: {}", current, ncamera,);
    }
    let Some(camera) = cameras.get(current) else {
        bail!(
            "Camera of index {} doesn't exist or platform not supported",
            current
        );
    };
    let capturer = camera::Cameras::get_capturer(current)?;
    let (width, height) = (camera.width as usize, camera.height as usize);
    let origin = (camera.x as i32, camera.y as i32);
    let name = &camera.name;
    let privacy_mode_id = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    let _capturer_privacy_mode_id = privacy_mode_id;
    log::debug!(
        "#cameras={}, current={}, origin: {:?}, width={}, height={}, cpus={}/{}, name:{}",
        ncamera,
        current,
        &origin,
        width,
        height,
        num_cpus::get_physical(),
        num_cpus::get(),
        name,
    );
    return Ok(CapturerInfo {
        origin,
        width,
        height,
        ndisplay: ncamera,
        current,
        privacy_mode_id,
        _capturer_privacy_mode_id: privacy_mode_id,
        capturer,
    });
}
fn get_capturer(
    source: VideoSource,
    current: usize,
    portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    match source {
        VideoSource::Monitor => get_capturer_monitor(current, portable_service_running),
        VideoSource::Camera => get_capturer_camera(current),
    }
}

fn run(vs: VideoService) -> ResultType<()> {
    let mut _raii = Raii::new(vs.idx, vs.sp.name());
    // Wayland only support one video capturer for now. It is ok to call ensure_inited() here.
    //
    // ensure_inited() is needed because clear() may be called.
    // to-do: wayland ensure_inited should pass current display index.
    // But for now, we do not support multi-screen capture on wayland.
    #[cfg(target_os = "linux")]
    super::wayland::ensure_inited()?;
    #[cfg(target_os = "linux")]
    let _wayland_call_on_ret = {
        // Increment active display count when starting
        let _display_count = super::wayland::increment_active_display_count();

        SimpleCallOnReturn {
            b: true,
            f: Box::new(|| {
                // Decrement active display count and only clear if this was the last display
                let remaining_count = super::wayland::decrement_active_display_count();
                if remaining_count == 0 {
                    super::wayland::clear();
                }
            }),
        }
    };

    #[cfg(windows)]
    let last_portable_service_running = crate::portable_service::client::running();
    #[cfg(not(windows))]
    let last_portable_service_running = false;

    let display_idx = vs.idx;
    #[cfg(windows)]
    let dxgi_recovery_state = &vs.dxgi_recovery_state;
    let mut c = get_capturer(vs.source, display_idx, last_portable_service_running)?;
    #[cfg(windows)]
    if dxgi_recovery_state.lock().unwrap().take_fallback_pending() {
        c.set_gdi();
        log::info!("dxgi recovery exhausted, fall back to gdi");
    }
    #[cfg(windows)]
    if !scrap::codec::enable_directx_capture() && !c.is_gdi() {
        log::info!("disable dxgi with option, fall back to gdi");
        c.set_gdi();
    }
    // A recovered duplicator has already delivered a real frame. Keep it and
    // the presentation clock on this thread across the one encoder promotion.
    let start = Instant::now();
    #[cfg(windows)]
    let mut fallback = capture_fallback::CaptureFallback::new(start, c.is_gdi());
    loop {
        match run_encoder_cycle(
            &vs, &mut c, last_portable_service_running, &mut _raii, start,
            #[cfg(windows)]
            &mut fallback,
        )? {
            EncoderCycle::Finished => return Ok(()),
            #[cfg(all(windows, feature = "vram"))]
            EncoderCycle::ReuseCapture => continue,
        }
    }
}

enum EncoderCycle {
    Finished,
    #[cfg(all(windows, feature = "vram"))]
    ReuseCapture,
}

fn run_encoder_cycle(
    vs: &VideoService,
    c: &mut CapturerInfo,
    last_portable_service_running: bool,
    _raii: &mut Raii,
    start: Instant,
    #[cfg(windows)] capture_fallback: &mut capture_fallback::CaptureFallback,
) -> ResultType<EncoderCycle> {
    let display_idx = vs.idx;
    let sp = &vs.sp;
    #[cfg(windows)]
    let dxgi_recovery_state = &vs.dxgi_recovery_state;
    #[cfg(windows)]
    let mut timer = hbb_common::windows_timer::SessionTimer::new();
    #[cfg(windows)]
    let mut sleep = |duration| timer.sleep(duration);
    #[cfg(not(windows))]
    let sleep = std::thread::sleep;
    #[cfg(all(windows, feature = "vram"))]
    let mut recover_gdi_encoder = false;
    let mut video_qos = VIDEO_QOS.lock().unwrap();
    let mut spf = video_qos.spf();
    let mut quality = video_qos.ratio();
    let record_incoming = config::option2bool(
        "allow-auto-record-incoming",
        &Config::get_option("allow-auto-record-incoming"),
    );
    let client_record = video_qos.record();
    let live_desktop = vs.source.is_monitor() && !client_record && !record_incoming;
    let fallback_probe_fps = video_qos.fps();
    drop(video_qos);
    let negotiated = Encoder::negotiated_codec();
    let can_use_latest = cfg!(all(windows, feature = "flutter")) && vs.source.is_monitor()
        && display_idx < crate::desktop_blocks::MAX_DISPLAYS && !client_record && !record_incoming
        && resource_policy::supports_latest_encoding(negotiated)
        && !(negotiated == CodecFormat::VP9 && Encoder::vp9_full_chroma_requested())
        && sp.get_option(OPTION_PREDICTIVE_CODEC) != Some(format!("{negotiated:?}"));
    let latest_desktop = can_use_latest && sp.all_support_latest_desktop();
    let ordered_desktop = live_desktop && !latest_desktop;
    let keyframe_interval = if latest_desktop {
        Some(1)
    } else if client_record || record_incoming {
        Some(240)
    } else {
        None
    };
    let (mut encoder, encoder_cfg, codec_format, use_i444, recorder) = match setup_encoder(
        c,
        sp.name(),
        &mut quality,
        ordered_desktop,
        keyframe_interval,
        record_incoming,
        last_portable_service_running,
        vs.source,
        display_idx,
    ) {
        Ok(result) => result,
        Err(err) => {
            log::error!("Failed to create encoder: {err:?}, fallback to VP9");
            Encoder::set_fallback(&EncoderCfg::VPX(VpxEncoderConfig {
                width: c.width as _,
                height: c.height as _,
                quality,
                codec: VpxVideoCodecId::VP9,
                keyframe_interval: None,
            }));
            setup_encoder(
                c,
                sp.name(),
                &mut quality,
                ordered_desktop,
                keyframe_interval,
                record_incoming,
                last_portable_service_running,
                vs.source,
                display_idx,
            )?
        }
    };
    #[cfg(feature = "vram")]
    c.set_output_texture(encoder.input_texture());
    #[cfg(target_os = "android")]
    if vs.source.is_monitor() {
        if let Err(e) = check_change_scale(encoder.is_hardware()) {
            try_broadcast_display_changed(sp, display_idx, c, true).ok();
            bail!(e);
        }
    }
    let initial_kbps = encoder.bitrate();
    let delivery_budget = {
        let mut qos = VIDEO_QOS.lock().unwrap();
        let active = ordered_desktop && qos.start_desktop_budget(c.width as _, c.height as _, codec_format);
        qos.report_encoder_bitrate(initial_kbps, quality);
        qos.set_support_changing_quality(&sp.name(), encoder.support_changing_quality());
        active
    };
    log::info!("initial quality: {quality:?}, encoder target {initial_kbps} kbps, delivery budget {delivery_budget}");

    if sp.is_option_true(OPTION_REFRESH) {
        sp.set_option_bool(OPTION_REFRESH, false);
    }

    let mut frame_controller = VideoFrameController::new(display_idx);
    let lossless_desktop = cfg!(all(windows, feature = "flutter")) && live_desktop
        && display_idx < crate::desktop_blocks::MAX_DISPLAYS
        && c.width.saturating_mul(c.height) <= crate::desktop_blocks::MAX_PIXELS
        && Encoder::all_support_desktop_blocks()
        && Config::get_option("disable-desktop-blocks") != "Y";
    let blocks_eligible = lossless_desktop && !encoder.is_hardware();
    let region_option = Config::get_option("enable-desktop-regions");
    let negotiated_regions = || blocks_eligible && match region_option.as_str() {
        "N" => false,
        "Y" => sp.all_support_desktop_regions(),
        _ => sp.all_support_desktop_cache(),
    };
    let region_stream = negotiated_regions();
    let make_blocks = |width, height| {
        let mut blocks = crate::desktop_blocks::Encoder::new(width, height)?;
        if region_stream && region_option != "Y" {
            let credit = sp.desktop_region_credit();
            // A negotiated receive buffer is not a bandwidth measurement. Keep
            // at most one tile's worth of headroom for highly compressible 4K
            // screens, including all the small tile headers. Idle refinement
            // can use many acknowledged transactions after motion stops.
            let budget = VIDEO_QOS.lock().unwrap().desktop_snapshot_budget();
            let tile = crate::desktop_blocks::EDGE.pow(2) * 4;
            blocks.first_region_credit = Some(credit.min(budget.max(tile)));
        } else {
            blocks.region_stream = region_stream;
        }
        Some(blocks)
    };
    let mut block_encoder = blocks_eligible.then(|| make_blocks(c.width, c.height)).flatten();
    let mut block_retry = None;

    let mut last_check_displays = time::Instant::now();
    #[cfg(windows)]
    log::info!("gdi: {}", c.is_gdi());
    #[cfg(windows)]
    start_uac_elevation_check();

    #[cfg(target_os = "linux")]
    let mut would_block_count = 0u32;
    #[cfg(all(windows, feature = "vram"))]
    let mut texture_cache = Some(scrap::dxgi::cached_texture::CachedTexture::default());
    let mut yuv = Vec::new();
    let mut mid_data = Vec::new();
    let mut repeat_encode_counter = 0;
    let repeat_encode_max = 10;
    let mut encode_fail_counter = 0;
    let mut first_frame = true;
    let capacity = vs.source.is_monitor().then(|| crate::video_capacity::host::Capture::new(display_idx));
    let capture_width = c.width;
    let capture_height = c.height;
    let (mut second_instant, mut send_counter) = (Instant::now(), 0);
    let mut static_state = StaticRefreshState {
        #[cfg(all(windows, feature = "vram"))]
        detail: resource_policy::IdleDetail::Disabled,
        #[cfg(all(windows, feature = "vram"))]
        feedback: (cfg!(feature = "flutter") && live_desktop && !latest_desktop
            && c.ndisplay == 1 && c.privacy_mode_id == INVALID_PRIVACY_MODE_CONN_ID
            && matches!(codec_format, CodecFormat::H264 | CodecFormat::H265)
            && sp.supports_interaction_feedback()
            && Config::get_option("disable-desktop-blocks") != "Y")
            .then(|| interaction::Feedback::new(c.origin, (capture_width, capture_height)))
            .flatten(),
        live_desktop,
        encoder_quality: resource_policy::EncoderQuality::new(quality),
        window_motion: Default::default(),
        episode_refreshes: 0,
        last_refresh_bytes: 0,
        last_refresh: Instant::now(),
        interval: read_static_refresh_interval(),
        pending_frame: false,
        vpx_retry_at: None,
        latest_desktop: latest_desktop.then(crate::latest_desktop::CodecHeaders::default),
    };
    // Keep the deferral permission across the intervening encode; otherwise
    // halving delivery can immediately disengage it and restart the cycle.
    let mut skip_engaged = false;
    let mut cadence = scrap::performance::FrameCadence::default();
    let mut last_rate_hint = 0u32;
    let mut probe_fps = 0;
    let watch_damage = cfg!(windows) && vs.source.is_monitor() && !client_record
        && !record_incoming && encoder.support_changing_quality();
    let mut rate_hint_time = Instant::now();
    let mut cpu_used: i32 = 7; // VP9 realtime speed; adapted from encode load
    let mut encode_load_ema: f32 = 0.0;
    let mut encoded_frames: usize = 0;
    let mut idle_ticks: usize = 0; // capture timeouts in the current second
    let mut last_second_rate: usize = 0; // frames delivered in the last second

    while sp.ok() {
        #[cfg(windows)]
        check_uac_switch(c.privacy_mode_id, c._capturer_privacy_mode_id)?;
        #[cfg(windows)]
        let before_restore = (vs.source.is_monitor() && !client_record && !record_incoming
            && encoder.support_changing_quality()
            && static_state.window_motion.observe(Instant::now(), || {
                resource_policy::window_moving_on_display(c.origin, c.width, c.height)
            })).then_some(quality);
        check_qos(
            &mut encoder,
            &mut static_state,
            &mut quality,
            &mut spf,
            client_record,
            &mut send_counter,
            &mut second_instant,
            &sp.name(),
            &mut idle_ticks,
            &mut last_second_rate,
        )?;
        #[cfg(windows)]
        if block_encoder.is_none() && before_restore.is_some_and(|previous| quality > previous) {
            static_state.pending_frame = true;
        }
        if sp.is_option_true(OPTION_REFRESH) {
            sp.set_option_bool(OPTION_REFRESH, false);
            if vs.source.is_monitor() {
                try_broadcast_display_changed(sp, display_idx, c, true)?;
            }
            #[cfg(all(windows, feature = "vram"))]
            let cached_pixels = !yuv.is_empty()
                || texture_cache.as_ref().and_then(|cache| cache.input()).is_some();
            #[cfg(not(all(windows, feature = "vram")))]
            let cached_pixels = !yuv.is_empty();
            let in_place = live_desktop && block_encoder.is_none() && cached_pixels
                && !SCREENSHOTS.lock().unwrap().contains_key(&(vs.source, display_idx))
                && encoder.request_keyframe();
            if !in_place {
                log::info!("switch to refresh");
                bail!("SWITCH");
            }
            // A static desktop may never yield another capture. Replay the owned pixels.
            static_state.pending_frame = true;
        }
        if can_use_latest && sp.all_support_latest_desktop() != latest_desktop {
            bail!("SWITCH");
        }
        if block_encoder.is_some() && !Encoder::all_support_desktop_blocks() {
            bail!("SWITCH");
        }
        if region_stream != negotiated_regions() { bail!("SWITCH"); }
        if codec_format != Encoder::negotiated_codec() {
            log::info!(
                "switch due to codec changed, {:?} -> {:?}",
                codec_format,
                Encoder::negotiated_codec()
            );
            bail!("SWITCH");
        }
        #[cfg(windows)]
        if last_portable_service_running != crate::portable_service::client::running() {
            log::info!("switch due to portable service running changed");
            bail!("SWITCH");
        }
        if Encoder::use_i444(&encoder_cfg) != use_i444 {
            log::info!("switch due to i444 changed");
            bail!("SWITCH");
        }
        #[cfg(all(windows, feature = "vram"))]
        if c.is_gdi() && encoder.input_texture() {
            log::info!("changed to gdi when using vram");
            VRamEncoder::set_fallback_gdi(sp.name(), true);
            bail!("SWITCH");
        }
        if vs.source.is_monitor() {
            check_privacy_mode_changed(sp, display_idx, c)?;
        }
        #[cfg(windows)]
        {
            if crate::platform::windows::desktop_changed()
                && !crate::portable_service::client::running()
            {
                bail!("Desktop changed");
            }
        }
        let now = time::Instant::now();
        if vs.source.is_monitor() && last_check_displays.elapsed().as_millis() > 1000 {
            last_check_displays = now;
            // This check may be redundant, but it is better to be safe.
            // The previous check in `sp.is_option_true(OPTION_REFRESH)` block may be enough.
            try_broadcast_display_changed(sp, display_idx, c, false)?;
        }

        frame_controller.reset();

        #[cfg(windows)]
        if vs.source.is_monitor()
            && c.is_gdi()
            && capture_fallback.retry_due(now)
            && scrap::codec::enable_directx_capture()
            && {
                #[cfg(feature = "vram")]
                { last_portable_service_running || c.privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
                    || capture_fallback.device_ready(now, c.failed_capture_adapter()) }
                #[cfg(not(feature = "vram"))]
                { true }
            }
        {
            // Resume the retained duplicator without resetting the encoder, timestamps,
            // or rate control. This also runs when the GDI screen is completely static.
            c.cancel_gdi();
            if c.is_gdi() {
                // GDI at birth has no duplicator to resume. Recreate only capture;
                // keep a working GDI capturer if device creation still fails.
                match get_capturer(vs.source, display_idx, last_portable_service_running) {
                    Ok(mut next) if !next.is_gdi() => {
                        if (next.width, next.height) != (c.width, c.height) {
                            bail!("SWITCH");
                        }
                        #[cfg(feature = "vram")]
                        next.set_output_texture(encoder.input_texture());
                        *c = next;
                    }
                    Ok(_) => {}
                    Err(err) => log::warn!("DXGI capture retry failed: {err}"),
                }
            }
            if c.is_gdi() {
                capture_fallback.on_gdi(Instant::now());
            } else {
                capture_fallback.begin_dxgi_attempt(Instant::now());
                log::info!("retry dxgi capture, retaining encoder");
            }
        }

        let time = now - start;
        let ms = (time.as_secs() * 1000 + time.subsec_millis() as u64) as i64;
        // A capture timeout bounds idle waiting; a new DXGI frame wakes it
        // immediately. It must never be reused as an active-frame sleep.
        let capture_timeout = if static_state.pending_frame && block_encoder.is_none() {
            static_state.retry_wait(now)
        } else if spf.is_zero() {
            Duration::from_millis(50)
        } else {
            spf
        };
        let mut capture_idle = false;
        let capacity_start = Instant::now();
        crate::video_instrument::tap(crate::video_instrument::Stage::CaptureStarted, ms, display_idx as i32);
        let retry_blocks = block_retry.is_some_and(|deadline| now >= deadline)
            && Encoder::all_support_desktop_blocks()
            && (!region_stream || !VIDEO_QOS.lock().unwrap().guarded_desktop());
        let captured = if block_encoder.is_some() || retry_blocks {
            c.frame_for_blocks(capture_timeout).map(|(f, r)| (f, scrap::DesktopDamage::Other, r))
        } else if watch_damage {
            c.frame_with_damage(capture_timeout).map(|(f,d)| (f,d,None))
        } else {
            c.frame(capture_timeout).map(|frame| (frame, scrap::DesktopDamage::Other, None))
        };
        let res = match captured {
            Ok((frame, damage, regions)) => {
                if frame.valid() {
                    let at = Instant::now();
                    if watch_damage && static_state.window_motion.on_picture(at, damage) {
                        let limited = static_state.window_motion.quality(at, quality);
                        if limited < quality {
                            resource_policy::apply_live_quality(&mut encoder, &mut quality, limited,
                                &mut static_state.encoder_quality);
                        }
                    }
                    let screenshot_key = (vs.source, display_idx);
                    let screenshot = SCREENSHOTS.lock().unwrap().remove(&screenshot_key);
                    if let Some(mut screenshot) = screenshot {
                        let restore_vram = screenshot.restore_vram;
                        let (msg, w, h, data) = match &frame {
                            scrap::Frame::PixelBuffer(f) => match get_rgba_from_pixelbuf(f) {
                                Ok(rgba) => ("".to_owned(), f.width(), f.height(), rgba),
                                Err(e) => {
                                    let serr = e.to_string();
                                    log::error!(
                                        "Failed to convert the pix format into rgba, {}",
                                        &serr
                                    );
                                    (format!("Convert pixfmt: {}", serr), 0, 0, vec![])
                                }
                            },
                            scrap::Frame::Texture(_) => {
                                if restore_vram {
                                    // Already set one time, just ignore to break infinite loop.
                                    // Though it's unreachable, this branch is kept to avoid infinite loop.
                                    (
                                        "Please change codec and try again.".to_owned(),
                                        0,
                                        0,
                                        vec![],
                                    )
                                } else {
                                    #[cfg(all(windows, feature = "vram"))]
                                    VRamEncoder::set_not_use(sp.name(), true);
                                    screenshot.restore_vram = true;
                                    SCREENSHOTS
                                        .lock()
                                        .unwrap()
                                        .insert(screenshot_key, screenshot);
                                    _raii.try_vram = false;
                                    bail!("SWITCH");
                                }
                            }
                        };
                        std::thread::spawn(move || {
                            handle_screenshot(screenshot, msg, w, h, data);
                        });
                        if restore_vram {
                            bail!("SWITCH");
                        }
                    }
                    // Identical frames never reach here: every pixel-buffer capturer
                    // (GDI/X11/PipeWire/quartz/camera) turns them into WouldBlock via
                    // scrap::would_block_if_equal, so an Ok frame always carries a change.
                    repeat_encode_counter = 0;
                    static_state.on_real_frame();
                    // T0: a changed frame was captured. The identity is `ms`, the capture loop's own
                    // millisecond stamp, which is also the value the encoder writes back as the
                    // frame's `pts` -- so every host-side stage can be joined on it.
                    //
                    // This fires before the skip decision, so a frame measured here and then
                    // deliberately not encoded (VP9 idle skipping) leaves a T0 with no T1. That is
                    // the truthful record and the harness reads it as "skipped", not "lost": the
                    // deferred frame is discarded outright and the next capture carries a fresh
                    // stamp, so two stages never disagree about which frame they describe.
                    if crate::video_instrument::enabled() {
                        crate::video_instrument::tap(
                            crate::video_instrument::Stage::Captured,
                            ms,
                            display_idx as i32,
                        );
                    }
                    if retry_blocks {
                        if let scrap::Frame::PixelBuffer(pixels) = &frame {
                            block_encoder = make_blocks(pixels.width(), pixels.height());
                        }
                        block_retry = None;
                    }
                    let block_handled = if let (Some(blocks), scrap::Frame::PixelBuffer(pixels)) =
                        (block_encoder.as_mut(), &frame) {
                        sp.snapshot(|sps| {
                            if sps.has_subscribes() { bail!("SWITCH"); }
                            Ok(())
                        })?;
                        let update = match pixels.pixfmt() {
                            _ if region_stream && VIDEO_QOS.lock().unwrap().guarded_desktop() => None,
                            fmt @ (scrap::Pixfmt::BGRA | scrap::Pixfmt::RGBA) => {
                                let pitch = pixels.stride().first().copied().ok_or_else(|| anyhow!("Missing desktop stride"))?;
                                blocks.encode_pixels(pixels.data(), pitch, fmt == scrap::Pixfmt::BGRA, regions.as_ref(), ms)?
                            }
                            _ => blocks.encode(get_rgba_from_pixelbuf(pixels)?, ms)?,
                        };
                        match update {
                            Some(update) => {
                                if !update.blocks.is_empty() {
                                    let mut vf = VideoFrame::new();
                                    vf.display = display_idx as _;
                                    vf.latest_desktop = latest_desktop;
                                    vf.set_desktop_blocks(update);
                                    if crate::video_instrument::enabled() {
                                        crate::video_instrument::tap(crate::video_instrument::Stage::Encoded, ms, vf.display);
                                    }
                                    let mut msg = Message::new(); msg.set_video_frame(vf);
                                    frame_controller.set_send(now, sp.send_video_frame(msg));
                                    send_counter += 1;
                                }
                                true
                            }
                            None => {
                                // Only leaving a published block stream invalidates prediction.
                                // A rejected trial did not put pixels on the wire. Forcing an
                                // IDR on every retry would cause a full 4K burst each second.
                                block_retry = Some(now + Duration::from_secs(1));
                                if blocks.has_baseline() {
                                    encoder.request_keyframe();
                                }
                                false
                            }
                        }
                    } else { false };
                    if block_handled {
                        // A successful block update also supersedes any deferred motion frame.
                        static_state.pending_frame = false;
                    } else {
                        // Failed trials continue the existing motion stream.
                        block_encoder = None;
                        // Rate hints use the encoder's current quality to calculate bitrate.
                        let live_quality = static_state.encoder_quality.apply(&mut encoder, quality);
                        let frame_budget = cadence.observe(Instant::now());
                        // An ordered H.26x path earns its bitrate through delivery.
                        // Multiplying it again by capture FPS bypasses that budget.
                        if live_quality && !delivery_budget && rate_hint_time.elapsed() >= Duration::from_secs(1) {
                            if let Some(rate) = cadence.rate() {
                                if last_rate_hint.abs_diff(rate) > (last_rate_hint / 10).max(1) {
                                    match encoder.set_rate_hint(rate) {
                                        Ok(()) => {
                                            last_rate_hint = rate;
                                            VIDEO_QOS.lock().unwrap().report_encoder_bitrate(encoder.bitrate(), quality);
                                        }
                                        Err(err) => log::warn!("encoder rate hint failed: {err}"),
                                    }
                                }
                            }
                            rate_hint_time = Instant::now();
                        }
                        let encode_start = Instant::now();
                        #[cfg(all(windows, feature = "vram"))]
                        if let scrap::Frame::PixelBuffer(pixels) = &frame {
                            if let Some(feedback) = &mut static_state.feedback {
                                feedback.queue_pixels(pixels, ms, at);
                            }
                        } else if let scrap::Frame::Texture((texture, rotation)) = &frame {
                            if let Some(cache) = texture_cache.as_mut() {
                                if let Some(feedback) = &mut static_state.feedback {
                                    // The acquired texture and the previous cached desktop coexist
                                    // only until update(). Submit both crops before the full copy.
                                    unsafe { feedback.queue(cache, *texture, *rotation, ms, at) };
                                }
                                if let Err(err) = unsafe { cache.update(*texture, *rotation) } {
                                    log::warn!("GPU idle refinement unavailable: {err}");
                                    texture_cache = None;
                                    if let Some(feedback) = &mut static_state.feedback {
                                        feedback.cancel();
                                    }
                                }
                            }
                        }
                        #[cfg(all(windows, feature = "vram"))]
                        if lossless_desktop {
                            static_state.detail = resource_policy::IdleDetail::Waiting(at);
                        }
                        let frame = frame.to(encoder.yuvfmt(), &mut yuv, &mut mid_data)?;
                        let input_active = codec_format == CodecFormat::VP9 && INPUT_ACTIVITY.active();
                        // Cache the latest pixels even when its encode is deferred;
                        // the desktop may become idle immediately after this frame.
                        skip_engaged = codec_format == CodecFormat::VP9
                            && should_skip_frame(
                                encode_load_ema,
                                frame_budget,
                                last_second_rate,
                                first_frame,
                                client_record || recorder.lock().unwrap().is_some(),
                                input_active,
                                skip_engaged,
                            );
                        if skip_engaged && !static_state.pending_frame {
                            static_state.pending_frame = true;
                        } else {
                            let encoded = handle_one_frame(
                                display_idx,
                                sp,
                                frame,
                                ms,
                                &mut encoder,
                                recorder.clone(),
                                &mut encode_fail_counter,
                                &mut first_frame,
                                capture_width,
                                capture_height,
                                static_state.latest_desktop.as_mut(),
                                #[cfg(all(windows, feature = "vram"))]
                                static_state.feedback.as_mut(),
                            )?;
                            let sent = static_state.record_capture(encoded, Instant::now());
                            let sent_picture = sent.is_some();
                            if let Some(ids) = sent {
                                frame_controller.set_send(now, ids);
                                send_counter += 1;
                                VIDEO_QOS.lock().unwrap().qf_report_encode(
                                    &sp.name(), encode_start.elapsed(), frame_budget,
                                );
                            }
                            // CPU headroom -> quality: track the per-frame pipeline load
                            // against the frame budget and adapt the software encoder
                            // speed every CPU_ADAPT_FRAMES frames. Hardware encoders
                            // ignore set_speed.
                            if sent_picture && codec_format == CodecFormat::VP9 && !yuv.is_empty() {
                                let frame_ms = encode_start.elapsed().as_secs_f32() * 1000.0;
                                encode_load_ema = if encoded_frames == 0 {
                                    frame_ms
                                } else {
                                    encode_load_ema * 0.9 + frame_ms * 0.1
                                };
                                encoded_frames += 1;
                                if encoded_frames % CPU_ADAPT_FRAMES == 0
                                    || (input_active && cpu_used < 7)
                                    || (cpu_used < 7 && frame_ms > 8.0)
                                {
                                    let budget_ms = frame_budget
                                        .map(|d| d.as_secs_f32() * 1000.0)
                                        .unwrap_or(encode_load_ema);
                                    let load = if budget_ms > 0.0 {
                                        encode_load_ema / budget_ms
                                    } else {
                                        1.0
                                    };
                                    let next = adapt_cpu_used(cpu_used, load, input_active);
                                    let next = VIDEO_QOS.lock().unwrap()
                                        .qf_compression_speed(&sp.name(), cpu_used, next, load, encode_load_ema.max(frame_ms));
                                    if next != cpu_used {
                                        if encoder.set_speed(next) {
                                            log::info!(
                                                "adapt vp9 cpu-used {} -> {} (load {:.2})",
                                                cpu_used,
                                                next,
                                                load
                                            );
                                            cpu_used = next;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    #[cfg(windows)]
                    if !c.is_gdi() {
                        if let Some(_start) = capture_fallback.on_dxgi_frame() {
                            log::info!("dxgi capture delivered its first frame");
                            #[cfg(feature = "vram")]
                            {
                                VRamEncoder::set_fallback_gdi(sp.name(), false);
                                recover_gdi_encoder |= _start == capture_fallback::DxgiStart::RecoverGdiEncoder
                                    && vs.source.is_monitor()
                                    && !last_portable_service_running
                                    && !c.device().device.is_null();
                            }
                        }
                    }
                }
                Ok(())
            }
            Err(err) => Err(err),
        };

        match res {
            Err(ref e) if e.kind() == WouldBlock => {
                capture_idle = true;
                crate::video_instrument::tap(crate::video_instrument::Stage::CaptureIdle, ms, display_idx as i32);
                idle_ticks += 1;
                #[cfg(windows)]
                if !c.is_gdi() && capture_fallback.first_frame_expired(Instant::now()) {
                    if !c.set_gdi() {
                        bail!("DXGI first frame timed out and GDI capture could not be created");
                    }
                    capture_fallback.on_gdi(Instant::now());
                    log::warn!("dxgi first frame grace expired, temporarily using gdi");
                }
                #[cfg(target_os = "linux")]
                {
                    would_block_count += 1;
                    if !is_x11() {
                        if would_block_count >= 100 {
                            // to-do: Unknown reason for WouldBlock 100 times (seconds = 100 * 1 / fps)
                            // https://github.com/rustdesk/rustdesk/blob/63e6b2f8ab51743e77a151e2b7ff18816f5fa2fb/libs/scrap/src/common/wayland.rs#L81
                            //
                            // Do not reset the capturer for now, as it will cause the prompt to show every few minutes.
                            // https://github.com/rustdesk/rustdesk/issues/4276
                            //
                            // super::wayland::clear();
                            // bail!("Wayland capturer none 100 times, try restart capture");
                        }
                    }
                }
                if block_encoder.is_none() {
                    let pending_frame = static_state.pending_frame;
                    let input = (!yuv.is_empty()).then_some(EncodeInput::YUV(&yuv));
                    #[cfg(all(windows, feature = "vram"))]
                    let input = input.or_else(|| texture_cache.as_ref()?.input());
                    if let Some(input) = input {
                        if let Some(conn_ids) = on_static_frame(
                            &mut encoder, quality, input, ms, display_idx, sp, recorder.clone(),
                            &mut encode_fail_counter, &mut first_frame, capture_width, capture_height,
                            &mut repeat_encode_counter, repeat_encode_max, &mut static_state,
                            #[cfg(all(windows, feature = "vram"))]
                            |read| {
                                if yuv.is_empty() {
                                    texture_cache.as_ref().ok_or(std::io::ErrorKind::NotFound)?
                                        .with_bgra((capture_width, capture_height), read)
                                } else {
                                    c.with_last_bgra(read)
                                }
                            },
                        )? {
                            frame_controller.set_send(now, conn_ids);
                            if pending_frame && !static_state.pending_frame {
                                send_counter += 1;
                            }
                        }
                    }
                }
                if block_encoder.is_some() {
                    sp.snapshot(|sps| { if sps.has_subscribes() { bail!("SWITCH"); } Ok(()) })?;
                }
            }
            Err(err) => {
                #[cfg(windows)]
                // The display-change check can restart capture before error handling below.
                let recovery_attempt = if !c.is_gdi() && err.kind() == ConnectionReset {
                    dxgi_recovery_state.lock().unwrap().next_attempt()
                } else {
                    None
                };
                // This check may be redundant, but it is better to be safe.
                // The previous check in `sp.is_option_true(OPTION_REFRESH)` block may be enough.
                if vs.source.is_monitor() {
                    try_broadcast_display_changed(sp, display_idx, c, true)?;
                }

                #[cfg(windows)]
                if !c.is_gdi() {
                    if err.kind() == ConnectionReset {
                        if let Some(attempt) = recovery_attempt {
                            log::debug!(
                                "dxgi access lost, restart capture: attempt {attempt}, error: {err:?}"
                            );
                            bail!("SWITCH");
                        }
                        log::warn!(
                            "dxgi access lost after {DXGI_RECOVERY_LIMIT} restarts in {} seconds, fall back to gdi: {err:?}",
                            DXGI_RECOVERY_WINDOW.as_secs()
                        );
                        dxgi_recovery_state.lock().unwrap().take_fallback_pending();
                    }
                    c.set_gdi();
                    capture_fallback.on_gdi(Instant::now());
                    log::info!("dxgi error, fall back to gdi: {:?}", err);
                    continue;
                }
                return Err(err.into());
            }
            _ => {
                #[cfg(target_os = "linux")]
                {
                    would_block_count = 0;
                }
            }
        }

        crate::video_instrument::tap(crate::video_instrument::Stage::PacingStarted, ms, display_idx as i32);
        let mut fetched_conn_ids = HashSet::new();
        let wait_for_viewer = !latest_desktop && block_encoder.is_none();
        if !wait_for_viewer {
            frame_controller.try_wait_next(&mut fetched_conn_ids, 0);
        }
        let timeout_millis = 3_000u64;
        let wait_begin = Instant::now();
        while wait_for_viewer && wait_begin.elapsed().as_millis() < timeout_millis as _ {
            if vs.source.is_monitor() {
                check_privacy_mode_changed(sp, display_idx, c)?;
            }
            // Credit from any current viewer is enough to advance the shared capture.
            // Each slow viewer retains its own bounded queue and receipt window.
            if frame_controller.wait_for_receipt_or_refresh(&mut fetched_conn_ids, sp, 300) {
                break;
            }
        }
        crate::video_instrument::tap(crate::video_instrument::Stage::PacingFinished, ms, display_idx as i32);
        #[cfg(windows)]
        if let Some(capacity) = &capacity {
            capacity.poll(capture_idle, (quality.to_bits(), c.is_gdi(), spf));
        }
        if live_desktop && !capture_idle {
            let refresh = c.capacity_capture_timing().map(|(_, hz)| hz);
            let target = if spf.is_zero() {
                refresh.unwrap_or(fallback_probe_fps)
            } else {
                let cap = (1.0 / spf.as_secs_f64()).round() as u32;
                refresh.unwrap_or(cap).min(cap)
            };
            if probe_fps != target {
                if !latest_desktop {
                    if let Some(hz) = refresh {
                        VIDEO_QOS.lock().unwrap().report_capture_rate(&sp.name(), hz);
                    }
                }
                scrap::codec::set_office_probe_target(c.width, c.height, target);
                probe_fps = target;
            }
        }
        if !capture_idle && !frame_controller.send_conn_ids.is_empty() {
            if let (Some(capacity), Some((idle, refresh_hz))) = (&capacity, c.capacity_capture_timing()) {
                let ceiling = if spf.is_zero() { refresh_hz } else { refresh_hz.min((1.0 / spf.as_secs_f64()) as u32) };
                capacity.observe(capacity_start.elapsed().saturating_sub(idle), ceiling);
            }
        }
        DISPLAY_CONN_IDS.lock().unwrap().remove(&display_idx);

        #[cfg(all(windows, feature = "vram"))]
        if recover_gdi_encoder && !static_state.pending_frame && !c.is_gdi() {
            // Finish the last cached software update and its receipt first. A
            // static desktop may not have another frame for the new encoder.
            recover_gdi_encoder = false;
            VRamEncoder::set_not_use(sp.name(), false);
            Encoder::update(scrap::codec::EncodingUpdate::Check);
            let next = Encoder::negotiated_codec();
            if live_desktop && codec_format != next
                && matches!(next, CodecFormat::H264 | CodecFormat::H265)
                && !sp.is_option_true(OPTION_REFRESH) && sp.ok()
            {
                log::info!("DXGI recovered, reusing capture for {codec_format:?} -> {next:?}");
                return Ok(EncoderCycle::ReuseCapture);
            }
        }

        let elapsed = now.elapsed();
        // may need to enable frame(timeout)
        log::trace!("{:?} {:?}", time::Instant::now(), elapsed);
        if !spf.is_zero() && elapsed < spf {
            sleep(spf - elapsed);
        } else if capture_idle && elapsed < Duration::from_millis(1) {
            // Polling backends (GDI/shared memory) have no capture event to wait
            // for. Back off only when they produced no new frame.
            sleep(Duration::from_millis(1) - elapsed);
        }
    }

    Ok(EncoderCycle::Finished)
}

struct Raii {
    display_idx: usize,
    name: String,
    try_vram: bool,
}

impl Raii {
    fn new(display_idx: usize, name: String) -> Self {
        log::info!("new video service: {}", name);
        VIDEO_QOS.lock().unwrap().new_display(name.clone());
        Raii {
            display_idx,
            name,
            try_vram: true,
        }
    }
}

impl Drop for Raii {
    fn drop(&mut self) {
        log::info!("stop video service: {}", self.name);
        #[cfg(feature = "vram")]
        if self.try_vram {
            VRamEncoder::set_not_use(self.name.clone(), false);
        }
        #[cfg(feature = "vram")]
        Encoder::update(scrap::codec::EncodingUpdate::Check);
        VIDEO_QOS.lock().unwrap().remove_display(&self.name);
        DISPLAY_CONN_IDS.lock().unwrap().remove(&self.display_idx);
    }
}

fn setup_encoder(
    c: &CapturerInfo,
    name: String,
    quality: &mut f32,
    ordered_desktop: bool,
    keyframe_interval: Option<usize>,
    record_incoming: bool,
    last_portable_service_running: bool,
    source: VideoSource,
    display_idx: usize,
) -> ResultType<(
    Encoder,
    EncoderCfg,
    CodecFormat,
    bool,
    Arc<Mutex<Option<Recorder>>>,
)> {
    let mut encoder_cfg = get_encoder_config(
        &c,
        name.to_string(),
        *quality,
        keyframe_interval,
        last_portable_service_running,
        source,
    );
    Encoder::set_fallback(&encoder_cfg);
    let codec_format = Encoder::negotiated_codec();
    // The provider may have declined hardware, or this may be a retry after
    // driver initialization failed. Only the selected encoder defines the rate.
    let selected = if ordered_desktop {
        let limit = VIDEO_QOS.lock().unwrap().desktop_start_quality(
            c.width as _, c.height as _, codec_format, *quality,
        );
        match &mut encoder_cfg {
            EncoderCfg::VPX(cfg) => cfg.quality = limit,
            EncoderCfg::AOM(cfg) => cfg.quality = limit,
            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(cfg) => cfg.quality = limit,
            #[cfg(feature = "vram")]
            EncoderCfg::VRAM(cfg) => cfg.quality = limit,
        }
        limit
    } else {
        *quality
    };
    let recorder = get_recorder(record_incoming, display_idx, source == VideoSource::Camera);
    let use_i444 = Encoder::use_i444(&encoder_cfg);
    let encoder = Encoder::new(encoder_cfg.clone(), use_i444)?;
    *quality = selected;
    Ok((encoder, encoder_cfg, codec_format, use_i444, recorder))
}

fn get_encoder_config(
    c: &CapturerInfo,
    name: String,
    quality: f32,
    keyframe_interval: Option<usize>,
    portable_service: bool,
    source: VideoSource,
) -> EncoderCfg {
    #[cfg(all(windows, feature = "vram"))]
    if portable_service || c.is_gdi() || source == VideoSource::Camera {
        log::info!("gdi:{}, portable:{}", c.is_gdi(), portable_service);
        VRamEncoder::set_not_use(name.clone(), true);
    }
    #[cfg(feature = "vram")]
    Encoder::update(scrap::codec::EncodingUpdate::Check);

    // The choice is a composed chain now, not a hand-written one: the same providers in the same
    // order (so this changes no session's behaviour), each able to decline, and any of them —
    // except the software floor — removable by this machine's `encoder-composition.json`. See
    // `crate::encoder_composition` for why removal is the only thing a file may say.
    // Two of the request's fields come from methods that only exist in some builds: the adapter
    // (GPU feature) and the GDI flag (Windows). Read them behind their own gates so the request
    // shape stays honest about what this build can actually observe.
    #[cfg(feature = "vram")]
    let device = Some(c.device());
    #[cfg(not(feature = "vram"))]
    let device = None;
    #[cfg(windows)]
    let is_gdi = c.is_gdi();
    #[cfg(not(windows))]
    let is_gdi = false;

    crate::encoder_composition::select(&crate::encoder_composition::EncoderRequest {
        device,
        width: c.width,
        height: c.height,
        quality,
        keyframe_interval,
        negotiated: Encoder::negotiated_codec(),
        is_gdi,
        portable_service,
        display_name: &name,
    })
}

fn get_recorder(
    record_incoming: bool,
    display_idx: usize,
    camera: bool,
) -> Arc<Mutex<Option<Recorder>>> {
    #[cfg(windows)]
    let root = crate::platform::is_root();
    #[cfg(not(windows))]
    let root = false;
    let recorder = if record_incoming {
        use crate::hbbs_http::record_upload;

        let tx = if record_upload::is_enable() {
            let (tx, rx) = std::sync::mpsc::channel();
            record_upload::run(rx);
            Some(tx)
        } else {
            None
        };
        Recorder::new(RecorderContext {
            server: true,
            id: Config::get_id(),
            dir: crate::ui_interface::video_save_directory(root),
            display_idx,
            camera,
            tx,
        })
        .map_or(Default::default(), |r| Arc::new(Mutex::new(Some(r))))
    } else {
        Default::default()
    };

    recorder
}

#[cfg(target_os = "android")]
fn check_change_scale(hardware: bool) -> ResultType<()> {
    use base::config::keys::OPTION_ENABLE_ANDROID_SOFTWARE_ENCODING_HALF_SCALE as SCALE_SOFT;

    // isStart flag is set at the end of startCapture() in Android, wait it to be set.
    let n = 60; // 3s
    for i in 0..n {
        if scrap::is_start() == Some(true) {
            log::info!("start flag is set");
            break;
        }
        log::info!("wait for start, {i}");
        std::thread::sleep(Duration::from_millis(50));
        if i == n - 1 {
            log::error!("wait for start timeout");
        }
    }
    let screen_size = scrap::screen_size();
    let scale_soft = hbb_common::config::option2bool(SCALE_SOFT, &Config::get_option(SCALE_SOFT));
    let half_scale = !hardware && scale_soft;
    log::info!("hardware: {hardware}, scale_soft: {scale_soft}, screen_size: {screen_size:?}",);
    scrap::android::call_main_service_set_by_name(
        "half_scale",
        Some(half_scale.to_string().as_str()),
        None,
    )
    .ok();
    let old_scale = screen_size.2;
    let new_scale = scrap::screen_size().2;
    log::info!("old_scale: {old_scale}, new_scale: {new_scale}");
    if old_scale != new_scale {
        log::info!("switch due to scale changed, {old_scale} -> {new_scale}");
        // switch is not a must, but it is better to do so.
        bail!("SWITCH");
    }
    Ok(())
}

fn check_privacy_mode_changed(
    sp: &GenericService,
    display_idx: usize,
    ci: &CapturerInfo,
) -> ResultType<()> {
    let privacy_mode_id_2 = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    if ci.privacy_mode_id != privacy_mode_id_2 {
        if privacy_mode_id_2 != INVALID_PRIVACY_MODE_CONN_ID {
            let msg_out = crate::common::make_privacy_mode_msg(
                back_notification::PrivacyModeState::PrvOnByOther,
                "".to_owned(),
            );
            sp.send_to_others(msg_out, privacy_mode_id_2);
        }
        log::info!("switch due to privacy mode changed");
        try_broadcast_display_changed(&sp, display_idx, ci, true).ok();
        bail!("SWITCH");
    }
    Ok(())
}

#[inline]
// Sum of encoded payload bytes across every codec variant of a video frame.
fn encoded_frame_bytes(vf: &VideoFrame) -> usize {
    use video_frame::Union as U;
    match vf.union.as_ref() {
        Some(U::Vp8s(f)) | Some(U::Vp9s(f)) | Some(U::Av1s(f)) | Some(U::H264s(f)) | Some(U::H265s(f)) => {
            f.frames.iter().map(|e| e.data.len()).sum()
        }
        _ => 0,
    }
}

// Rate control is allowed to skip a picture. It produced neither a frame
// receipt to wait for nor a sample of the cost of a complete encode.
enum EncodeOutcome {
    Sent(HashSet<i32>, usize),
    RateLimited,
    Failed,
}

fn handle_one_frame(
    display: usize,
    sp: &GenericService,
    frame: EncodeInput,
    ms: i64,
    encoder: &mut Encoder,
    recorder: Arc<Mutex<Option<Recorder>>>,
    encode_fail_counter: &mut usize,
    first_frame: &mut bool,
    width: usize,
    height: usize,
    headers: Option<&mut crate::latest_desktop::CodecHeaders>,
    #[cfg(all(windows, feature = "vram"))] feedback: Option<&mut interaction::Feedback>,
) -> ResultType<EncodeOutcome> {
    sp.snapshot(|sps| {
        // so that new sub and old sub share the same encoder after switch
        if sps.has_subscribes() {
            log::info!("switch due to new subscriber");
            bail!("SWITCH");
        }
        Ok(())
    })?;

    let first = *first_frame;
    *first_frame = false;
    match encoder.encode_to_message(frame, ms) {
        Ok(mut vf) => {
            *encode_fail_counter = 0;
            vf.display = display as _;
            vf.latest_desktop = headers.is_some();
            if headers.is_some_and(|headers| !headers.prepare(&mut vf)) {
                // A driver may ignore GOP=1. Restart with a fresh ordered stream before
                // a prediction whose reference may have been replaced reaches the viewer.
                sp.set_option(OPTION_PREDICTIVE_CODEC, &format!("{:?}", CodecFormat::from(&vf)));
                log::warn!("desktop encoder could not produce a standalone picture, switching to ordered video");
                bail!("SWITCH");
            }
            let encoded_bytes = encoded_frame_bytes(&vf);
            // T1: encoding finished. This is where the frame's identity becomes observable -- the
            // encoder writes `pts` into each encoded frame here, and it is the only stage on the
            // host side whose value is comparable with the client's.
            if crate::video_instrument::enabled() {
                for pts in crate::video_instrument::frame_pts(&vf) {
                    crate::video_instrument::tap(
                        crate::video_instrument::Stage::Encoded,
                        pts,
                        vf.display,
                    );
                }
            }
            #[cfg(all(windows, feature = "vram"))]
            if let Some(feedback) = feedback {
                feedback.attach(&mut vf, ms);
            }
            let mut msg = Message::new();
            msg.set_video_frame(vf);
            recorder
                .lock()
                .unwrap()
                .as_mut()
                .map(|r| r.write_message(&msg, width, height));
            Ok(EncodeOutcome::Sent(sp.send_video_frame(msg), encoded_bytes))
        }
        Err(e) if e.is::<scrap::VpxFrameDropped>() => {
            *encode_fail_counter = 0;
            Ok(EncodeOutcome::RateLimited)
        }
        Err(e) => {
            if e.to_string() == scrap::codec::ENCODE_REFRESH_FAILED {
                log::warn!("{e}; recreating the encoder");
                bail!("SWITCH");
            }
            *encode_fail_counter += 1;
            // Encoding errors are not frequent except on Android
            if !cfg!(target_os = "android") {
                log::error!("encode fail: {e:?}, times: {}", *encode_fail_counter,);
            }
            let max_fail_times = if cfg!(target_os = "android") && encoder.is_hardware() {
                9
            } else {
                3
            };
            let repeat = !encoder.latency_free();
            // repeat encoders can reach max_fail_times on the first frame
            if (first && !repeat) || *encode_fail_counter >= max_fail_times {
                *encode_fail_counter = 0;
                if encoder.is_hardware() {
                    encoder.disable();
                    log::error!("switch due to encoding fails, first frame: {first}, error: {e:?}");
                    bail!("SWITCH");
                }
            }
            match e.to_string().as_str() {
                scrap::codec::ENCODE_NEED_SWITCH => {
                    encoder.disable();
                    log::error!("switch due to encoder need switch");
                    bail!("SWITCH");
                }
                _ => {}
            }
            Ok(EncodeOutcome::Failed)
        }
    }
}

#[inline]
pub fn refresh() {
    #[cfg(target_os = "android")]
    Display::refresh_size();
}

#[cfg(windows)]
fn start_uac_elevation_check() {
    static START: Once = Once::new();
    START.call_once(|| {
        if !crate::platform::is_installed() && !crate::platform::is_root() {
            std::thread::spawn(|| loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if let Ok(uac) = is_process_consent_running() {
                    *IS_UAC_RUNNING.lock().unwrap() = uac;
                }
                if !crate::platform::is_elevated(None).unwrap_or(false) {
                    if let Ok(elevated) = crate::platform::is_foreground_window_elevated() {
                        *IS_FOREGROUND_WINDOW_ELEVATED.lock().unwrap() = elevated;
                    }
                }
            });
        }
    });
}

#[inline]
fn try_broadcast_display_changed(
    sp: &GenericService,
    display_idx: usize,
    cap: &CapturerInfo,
    refresh: bool,
) -> ResultType<()> {
    if refresh {
        // Get display information immediately.
        crate::display_service::check_displays_changed().ok();
    }
    if let Some(display) = check_display_changed(
        cap.ndisplay,
        cap.current,
        (cap.origin.0, cap.origin.1, cap.width, cap.height),
    ) {
        log::info!("Display {} changed", display);
        if let Some(msg_out) =
            make_display_changed_msg(display_idx, Some(display), VideoSource::Monitor)
        {
            let msg_out = Arc::new(msg_out);
            sp.send_shared(msg_out.clone());
            // switch display may occur before the first video frame, add snapshot to send to new subscribers
            sp.snapshot(move |sps| {
                sps.send_shared(msg_out.clone());
                Ok(())
            })?;
            bail!("SWITCH");
        }
    }
    Ok(())
}

pub fn make_display_changed_msg(
    display_idx: usize,
    opt_display: Option<DisplayInfo>,
    source: VideoSource,
) -> Option<Message> {
    let display = match opt_display {
        Some(d) => d,
        None => match source {
            VideoSource::Monitor => display_service::get_display_info(display_idx)?,
            VideoSource::Camera => camera::Cameras::get_sync_cameras()
                .get(display_idx)?
                .clone(),
        },
    };
    let mut misc = Misc::new();
    misc.set_switch_display(SwitchDisplay {
        display: display_idx as _,
        x: display.x,
        y: display.y,
        width: display.width,
        height: display.height,
        cursor_embedded: match source {
            VideoSource::Monitor => display_service::capture_cursor_embedded(),
            VideoSource::Camera => false,
        },
        #[cfg(not(target_os = "android"))]
        resolutions: Some(SupportedResolutions {
            resolutions: match source {
                VideoSource::Monitor => {
                    if display.name.is_empty() {
                        vec![]
                    } else {
                        crate::platform::resolutions(&display.name)
                    }
                }
                VideoSource::Camera => camera::Cameras::get_camera_resolution(display_idx)
                    .ok()
                    .into_iter()
                    .collect(),
            },
            ..SupportedResolutions::default()
        })
        .into(),
        original_resolution: display.original_resolution,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_misc(misc);
    Some(msg_out)
}

mod resource_policy;
use resource_policy::{plan_static_encode, with_resource_quality, StaticEncode};

// Interval in milliseconds of the static-refresh watchdog once the picture has
// converged; 0 disables the whole mechanism. Any value that fails to parse also
// falls back to the default.
// A higher repair target keeps finding residual for longer. The convergence check
// still ends the burst as soon as the output collapses; this cap is only the CPU
// backstop, and 240 idle ticks is about twelve seconds at the capture loop's cadence.
const MAX_EPISODE_REFRESHES: u32 = 240;

// 收敛判定：修补帧的输出小到（相对画面规模）不值得再修。输出体积是最直接的
// 反馈——还有可修的残差时编码器必然吐出有分量的帧，画面修到位后残差归零，
// 输出塌缩到几字节级别的跳过帧。
fn refresh_converged(last_refresh_bytes: usize, pixels: usize) -> bool {
    last_refresh_bytes > 0 && last_refresh_bytes.saturating_mul(300) <= pixels
}

// 静止修补的调度状态。原则：排好优先级后不等待固定时间——空闲 tick 上只要
// 未收敛就立即修补（最高非实时优先级，逐帧连续执行），收敛即让位归零；
// interval 只是收敛后的看门狗节奏（给迟到的订阅者兜底），看门狗一旦发现
// 仍有大残差（输出帧仍有分量）会自动重新武装连续修补阶段。
struct StaticRefreshState {
    live_desktop: bool,
    #[cfg(all(windows, feature = "vram"))]
    detail: resource_policy::IdleDetail,
    #[cfg(all(windows, feature = "vram"))]
    feedback: Option<interaction::Feedback>,
    encoder_quality: resource_policy::EncoderQuality,
    window_motion: resource_policy::WindowMotion,
    episode_refreshes: u32,
    last_refresh_bytes: usize,
    last_refresh: Instant,
    interval: Duration,
    pending_frame: bool,
    vpx_retry_at: Option<Instant>,
    latest_desktop: Option<crate::latest_desktop::CodecHeaders>,
}

impl StaticRefreshState {
    fn retry_wait(&self, now: Instant) -> Duration {
        self.vpx_retry_at.map_or(Duration::ZERO, |at| at.saturating_duration_since(now))
    }

    fn defer_vpx_retry(&mut self, now: Instant) {
        // A new capture can wake DXGI early. Only retrying the same cached
        // picture needs a delay, especially on polling capture backends.
        self.vpx_retry_at = Some(now + Duration::from_millis(16));
    }

    fn record_capture(&mut self, outcome: EncodeOutcome, now: Instant) -> Option<HashSet<i32>> {
        match outcome {
            EncodeOutcome::Sent(ids, _) => {
                self.pending_frame = false;
                Some(ids)
            }
            EncodeOutcome::RateLimited => {
                self.pending_frame = true;
                self.defer_vpx_retry(now);
                None
            }
            EncodeOutcome::Failed => None,
        }
    }

    fn on_real_frame(&mut self) {
        self.vpx_retry_at = None;
        #[cfg(all(windows, feature = "vram"))]
        { self.detail = resource_policy::IdleDetail::Disabled; }
        self.episode_refreshes = 0;
        self.last_refresh_bytes = 0;
        self.last_refresh = Instant::now();
    }
}
// 用空闲资源换画质/延迟（用户原则：有余力就把画质做好，多占一点 CPU/带宽无感，
// 画质差/延迟高才有感）：软编 CPU 有余量（编码耗时远低于帧预算）时降低 VP9 的
// cpu-used（每比特画质更高、更费 CPU）；接近预算说明 CPU 紧张，立即升高
// cpu-used 保帧率/延迟——先保主（流畅、低延迟），再优化（画质）。
const CPU_USED_MIN: i32 = 6; // better quality per bit, more CPU
const CPU_USED_MAX: i32 = 8; // fastest, protects frame rate under load
const ENCODE_LOAD_LOW: f32 = 0.45;
const ENCODE_LOAD_HIGH: f32 = 0.75;
const CPU_ADAPT_FRAMES: usize = 30;

// load = 编码耗时 / 帧预算。保守地一次只动一档，滞回区间（0.45~0.75）不动，
// 防止在边界来回抖动。
fn adapt_cpu_used(current: i32, load: f32, input_active: bool) -> i32 {
    // P0（输入实时性 > 一切）：交互窗口内编码让路——负载偏高即升速，且绝不
    // 降速（降速 = 更费 CPU 换画质，会挤压输入注入的调度）。
    if input_active {
        if load > 0.55 {
            return (current + 1).min(CPU_USED_MAX);
        }
        return current;
    }
    if load < ENCODE_LOAD_LOW {
        (current - 1).max(CPU_USED_MIN)
    } else if load > ENCODE_LOAD_HIGH {
        (current + 1).min(CPU_USED_MAX)
    } else {
        current
    }
}

// Defer at most one VP9 encode when the measured frame budget is tight and
// delivery has headroom. Input, recording and the first frame bypass deferral.
fn should_skip_frame(
    encode_ms: f32,
    frame_budget: Option<Duration>,
    delivered_rate: usize,
    first_frame: bool,
    recording: bool,
    input_active: bool,
    engaged: bool,
) -> bool {
    let minimum_rate = FLOOR_FPS.saturating_mul(if engaged { 2 } else { 4 });
    if first_frame || recording || input_active || delivered_rate < minimum_rate {
        return false;
    }
    frame_budget
        .is_some_and(|budget| !budget.is_zero() && encode_ms > budget.as_secs_f32() * 1000.0 * 0.70)
}

fn read_static_refresh_interval() -> Duration {
    parse_static_refresh_interval(&Config::get_option("static-refresh-interval"))
}

fn parse_static_refresh_interval(value: &str) -> Duration {
    Duration::from_millis(value.trim().parse::<u64>().unwrap_or(3000))
}

// What the static handler should do with one "screen did not change" tick.
enum StaticAction {
    // Feed one more identical frame to an encoder that buffers internally.
    Burst,
    // Slow-cadence refresh encode of the cached frame.
    Refresh,
    Nothing,
}

fn static_action(
    latency_free: bool,
    repeat_encode_counter: usize,
    repeat_encode_max: usize,
    interval: Duration,
    since_last_refresh: Duration,
    episode_refreshes: u32,
    last_refresh_bytes: usize,
    pixels: usize,
) -> StaticAction {
    if !latency_free && repeat_encode_counter < repeat_encode_max {
        return StaticAction::Burst;
    }
    if interval.is_zero() {
        return StaticAction::Nothing;
    }
    // 未收敛（或本静止期还没修过）-> 每个空闲 tick 立即修补，不等待；
    // 已收敛 -> 只剩看门狗节奏，且看门狗修出的大帧会重新武装连续阶段。
    let not_converged =
        episode_refreshes == 0 || !refresh_converged(last_refresh_bytes, pixels);
    if (not_converged && episode_refreshes < MAX_EPISODE_REFRESHES)
        || since_last_refresh >= interval
    {
        StaticAction::Refresh
    } else {
        StaticAction::Nothing
    }
}

// Temporarily raise the encoder's quality, run one encode inside `f`, then
// restore. Static refreshes run while bandwidth is idle, so they request
// zero quantization for software encoders — the refresh frame re-codes the quantization error left in
// the encoder's own reconstruction, and idle bandwidth pays for the repair.
fn with_quality_boost<R>(
    encoder: &mut Encoder,
    quality: f32,
    f: impl FnOnce(&mut Encoder) -> R,
) -> R {
    let boost = scrap::performance::STATIC_QUALITY.max(quality);
    let can_boost = boost > quality && encoder.support_changing_quality();
    if can_boost {
        allow_err!(encoder.set_quality(boost));
    }
    encoder.set_static_frame(true);
    let r = f(encoder);
    encoder.set_static_frame(false);
    if can_boost {
        allow_err!(encoder.set_quality(quality));
    }
    r
}

// A quiet, supported desktop can replace YUV with a bounded lossless snapshot.
// Otherwise re-encode the cached frame on a capture timeout (DXGI) or when
// GDI delivers identical pixels. Two phases:
// 1. Encoders that buffer frames internally are fed `repeat_encode_max`
//    identical frames right after the last real one, as before.
// 2. Afterwards a slow refresh cadence takes over: the cached frame is
//    re-encoded with boosted quality, so the quantization error left behind by
//    the motion period is progressively re-coded and a static document
//    sharpens over time instead of staying at whatever quality the last
//    movement had. The refresh also bounds how long a subscriber that joined
//    while the screen was already static waits for its first frame, because
//    handle_one_frame's new-subscriber check runs on every encode.
// Returns the conn ids the refresh was sent to, or None when nothing was due.
#[allow(clippy::too_many_arguments)]
fn on_static_frame(
    encoder: &mut Encoder,
    quality: f32,
    input: EncodeInput<'_>,
    ms: i64,
    display: usize,
    sp: &GenericService,
    recorder: Arc<Mutex<Option<Recorder>>>,
    encode_fail_counter: &mut usize,
    first_frame: &mut bool,
    width: usize,
    height: usize,
    repeat_encode_counter: &mut usize,
    repeat_encode_max: usize,
    state: &mut StaticRefreshState,
    #[cfg(all(windows, feature = "vram"))]
    read_bgra: impl FnOnce(&mut dyn FnMut(&[u8], usize)) -> std::io::Result<()>,
) -> ResultType<Option<HashSet<i32>>> {
    if !state.retry_wait(Instant::now()).is_zero() {
        return Ok(None);
    }
    let pending = state.pending_frame;
    let required = pending || *first_frame;
    #[cfg(all(windows, feature = "vram"))]
    if required && !matches!(state.detail, resource_policy::IdleDetail::Disabled) {
        state.detail = resource_policy::IdleDetail::Waiting(Instant::now());
    }
    let action = if required {
        StaticAction::Refresh
    } else {
        static_action(
            encoder.latency_free(),
            *repeat_encode_counter,
            repeat_encode_max,
            state.interval,
            state.last_refresh.elapsed(),
            state.episode_refreshes,
            state.last_refresh_bytes,
            width * height,
        )
    };
    let plan = plan_static_encode(sp, &action, required, quality, state)?;
    #[cfg(all(windows, feature = "vram"))]
    if let StaticEncode::Repair(byte_limit) = plan {
        // A new captured picture cancels any pending readback retry. Keep the
        // last video image if the readback or the bounded encoding fails.
        if Encoder::all_support_desktop_blocks() && Config::get_option("disable-desktop-blocks") != "Y" {
            let regions = sp.all_support_desktop_cache() && Config::get_option("enable-desktop-regions") != "N";
            let credit = if regions { byte_limit.min(sp.desktop_region_credit()) } else { byte_limit };
            match idle_snapshot(width, height, ms, display, state.latest_desktop.is_some(), credit, regions, read_bgra) {
                _ if INPUT_ACTIVITY.active() => {
                    state.detail = resource_policy::IdleDetail::Waiting(Instant::now());
                    return Ok(None);
                }
                Ok(Some(msg)) => {
                    if regions {
                        let Some(message::Union::VideoFrame(frame)) = msg.union else { bail!("missing idle frame"); };
                        let Some(update) = crate::desktop_blocks::blocks(&frame) else { bail!("missing idle pixels"); };
                        // Region transactions use their own application receipts. The
                        // capture thread is immediately available for the next input.
                        sp.send_idle_regions(frame.display, update, credit);
                        state.detail = resource_policy::IdleDetail::Complete;
                        return Ok(None);
                    }
                    state.detail = resource_policy::IdleDetail::Complete;
                    return Ok(Some(sp.send_video_frame(msg)));
                }
                Ok(None) => (), // Surface or compressed batch exceeds the desktop limit.
                Err(error) if error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == WouldBlock) => {
                    state.detail.defer_readback(Instant::now());
                    return Ok(None);
                }
                Err(error) => log::debug!("Idle desktop repair unavailable: {error}"),
            }
        }
        state.detail = resource_policy::IdleDetail::Disabled;
        return Ok(None);
    }
    if matches!(plan, StaticEncode::Skip) {
        return Ok(None);
    }
    match action {
        StaticAction::Burst => *repeat_encode_counter += 1,
        StaticAction::Refresh if !pending => {
            state.last_refresh = Instant::now();
            state.interval = read_static_refresh_interval();
        }
        _ => {}
    }
    let encode_start = Instant::now();
    let encode = |encoder: &mut Encoder| {
        handle_one_frame(
            display,
            sp,
            input,
            ms,
            encoder,
            recorder,
            encode_fail_counter,
            first_frame,
            width,
            height,
            state.latest_desktop.as_mut(),
            #[cfg(all(windows, feature = "vram"))]
            state.feedback.as_mut(),
        )
    };
    let (conn_ids, bytes) = match with_resource_quality(
        encoder, &mut state.encoder_quality, quality, &plan, encode,
    )? {
        EncodeOutcome::Sent(ids, bytes) => (ids, bytes),
        EncodeOutcome::RateLimited => {
            state.defer_vpx_retry(Instant::now());
            return Ok(None);
        }
        EncodeOutcome::Failed => return Ok(None),
    };
    VIDEO_QOS.lock().unwrap().qf_report_encode(&sp.name(), encode_start.elapsed(), None);
    if pending {
        state.pending_frame = bytes == 0;
        state.last_refresh = Instant::now();
    } else {
        state.episode_refreshes += 1;
        // A small packet at an intermediate quality is not final convergence.
        state.last_refresh_bytes = plan.convergence_bytes(encoder, state.encoder_quality.applied, bytes);
    }
    Ok(Some(conn_ids))
}

#[cfg(all(windows, feature = "vram"))]
fn idle_snapshot(
    width: usize, height: usize, ms: i64, display: usize, latest: bool, byte_limit: usize, regions: bool,
    read_bgra: impl FnOnce(&mut dyn FnMut(&[u8], usize)) -> std::io::Result<()>,
) -> ResultType<Option<Message>> {
    let Some(blocks) = crate::desktop_blocks::Encoder::new(width, height) else {
        return Ok(None);
    };
    let mut encoder = Some(blocks);
    let mut snapshot = Ok(None);
    read_bgra(&mut |pixels, pitch| {
        if let Some(blocks) = encoder.take() {
            // A single legacy message gets one 50 ms budget. Per-batch receipts
            // let idle refinement span up to twenty such budgets, with at most
            // one in flight. The surface also has a hard 8 MiB cap.
            snapshot = if regions {
                blocks.idle_regions_bgra(pixels, pitch, ms, byte_limit.saturating_mul(20), &|| INPUT_ACTIVITY.active())
            } else {
                blocks.snapshot_bgra(pixels, pitch, ms, byte_limit)
            };
        }
    })?;
    let Some(update) = snapshot? else { return Ok(None); };
    if regions && update.blocks.iter().any(|tile| tile.data.len() + 48 + 64 > byte_limit) {
        return Ok(None);
    }
    let mut vf = VideoFrame::new();
    vf.display = display as _;
    vf.latest_desktop = latest && !regions;
    vf.set_desktop_blocks(update);
    let mut msg = Message::new();
    msg.set_video_frame(vf);
    Ok(Some(msg))
}

fn check_qos(
    encoder: &mut Encoder,
    state: &mut StaticRefreshState,
    ratio: &mut f32,
    spf: &mut Duration,
    client_record: bool,
    send_counter: &mut usize,
    second_instant: &mut Instant,
    name: &str,
    idle_ticks: &mut usize,
    last_second_rate: &mut usize,
) -> ResultType<()> {
    let mut video_qos = VIDEO_QOS.lock().unwrap();
    *spf = video_qos.spf();
    let mut requested_quality = video_qos.qf_quality_for_display(name);
    if state.live_desktop && state.latest_desktop.is_none() {
        requested_quality = video_qos.live_desktop_quality(requested_quality);
    }
    let requested_quality = state.window_motion.quality(Instant::now(), requested_quality);
    let apply_quality = *ratio != requested_quality;
    let switch_for_quality = apply_quality && !encoder.support_changing_quality()
        && !video_qos.in_vbr_state() && !video_qos.latest_quality().is_custom();
    if client_record != video_qos.record() {
        log::info!("switch due to record changed");
        bail!("SWITCH");
    }
    if second_instant.elapsed() > Duration::from_secs(1) {
        *second_instant = Instant::now();
        video_qos.update_display_data(&name, *send_counter);
        // P1（保底帧率 > 画质）：交付节奏汇报给 quality_first 的节奏阀门。
        video_qos.qf_report_cadence(*send_counter, *idle_ticks);
        *last_second_rate = *send_counter;
        *send_counter = 0;
        *idle_ticks = 0;
    }
    drop(video_qos);
    if apply_quality {
        if encoder.support_changing_quality() {
            resource_policy::apply_live_quality(encoder, ratio, requested_quality, &mut state.encoder_quality);
        } else if switch_for_quality {
            log::info!("switch to change quality");
            bail!("SWITCH");
        } else {
            *ratio = requested_quality;
        }
    }
    Ok(())
}

pub fn set_take_screenshot(source: VideoSource, display_idx: usize, sid: String, tx: Sender) {
    SCREENSHOTS.lock().unwrap().insert(
        (source, display_idx),
        Screenshot {
            sid,
            tx,
            restore_vram: false,
        },
    );
}

// We need to this function, because the `stride` may be larger than `width * 4`.
fn get_rgba_from_pixelbuf<'a>(pixbuf: &scrap::PixelBuffer<'a>) -> ResultType<Vec<u8>> {
    let w = pixbuf.width();
    let h = pixbuf.height();
    let stride = pixbuf.stride();
    let Some(s) = stride.get(0) else {
        bail!("Invalid pixel buf stride.")
    };

    if *s == w * 4 {
        let mut rgba = vec![];
        scrap::convert(pixbuf, scrap::Pixfmt::RGBA, &mut rgba)?;
        Ok(rgba)
    } else {
        let bgra = pixbuf.data();
        let mut bit_flipped = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let i = s * y + 4 * x;
                bit_flipped.extend_from_slice(&[bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]]);
            }
        }
        Ok(bit_flipped)
    }
}

fn handle_screenshot(screenshot: Screenshot, msg: String, w: usize, h: usize, data: Vec<u8>) {
    let mut response = ScreenshotResponse::new();
    response.sid = screenshot.sid;
    if msg.is_empty() {
        if data.is_empty() {
            response.msg = "Failed to take screenshot, please try again later.".to_owned();
        } else {
            fn encode_png(width: usize, height: usize, rgba: Vec<u8>) -> ResultType<Vec<u8>> {
                let mut png = Vec::new();
                let mut encoder =
                    repng::Options::smallest(width as _, height as _).build(&mut png)?;
                encoder.write(&rgba)?;
                encoder.finish()?;
                Ok(png)
            }
            match encode_png(w as _, h as _, data) {
                Ok(png) => {
                    response.data = png.into();
                }
                Err(e) => {
                    response.msg = format!("Error encoding png: {}", e);
                }
            }
        }
    } else {
        response.msg = msg;
    }
    let mut msg_out = Message::new();
    msg_out.set_screenshot_response(response);
    if let Err(e) = screenshot
        .tx
        .send((hbb_common::tokio::time::Instant::now(), Arc::new(msg_out)))
    {
        log::error!("Failed to send screenshot, {}", e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scrap::codec::Decoder;
    use scrap::{ImageFormat, ImageRgb, ImageTexture};

    #[test]
    fn a_slow_viewer_does_not_hold_back_another_viewers_capture() {
        let mut controller = VideoFrameController::new(0);
        controller.send_conn_ids.extend([1, 2]);
        assert!(!controller.can_advance(&HashSet::from([3])), "old subscribers do not grant credit");
        assert!(controller.can_advance(&HashSet::from([1])), "viewer 2 need not catch up");
        assert!(controller.can_advance(&HashSet::from([2])));
    }

    #[test]
    fn a_requested_refresh_wakes_capture_without_a_viewer_receipt() {
        let display = usize::MAX - 29;
        let sp = GenericService::new(get_service_name(VideoSource::Monitor, display), true);
        let other = GenericService::new(get_service_name(VideoSource::Monitor, display + 1), true);
        let server = crate::server::new_for_test();
        let _ = server.write().unwrap().add_service(Box::new(sp.clone()));
        let _ = server.write().unwrap().add_service(Box::new(other.clone()));
        let (tx, rx) = mpsc::channel();
        let rx = Arc::new(Mutex::new(rx));
        FRAME_FETCHED_NOTIFIERS.lock().unwrap().insert(display, (tx, rx.clone()));
        let (other_tx, other_rx) = mpsc::channel();
        let other_rx = Arc::new(Mutex::new(other_rx));
        FRAME_FETCHED_NOTIFIERS.lock().unwrap().insert(display + 1, (other_tx, other_rx.clone()));
        let mut controller = VideoFrameController::new(display);
        controller.send_conn_ids.insert(123);

        let (ready, ready_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let service = sp.clone();
            scope.spawn(move || {
                let mut fetched = HashSet::new();
                ready.send(()).unwrap();
                let resume = controller.wait_for_receipt_or_refresh(&mut fetched, &service, 3000);
                done.send((resume, fetched)).unwrap();
            });
            ready_rx.recv().unwrap();
            let server = server.read().unwrap();
            for _ in 0..2 {
                server.set_video_service_opt(Some((VideoSource::Monitor, display)), OPTION_REFRESH,
                    crate::server::service::SERVICE_OPTION_VALUE_TRUE);
            }
            let (resume, fetched) = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(resume);
            assert!(fetched.is_empty());
            assert!(!other.is_option_true(OPTION_REFRESH));
            assert!(other_rx.lock().unwrap().try_recv().is_err());
            server.set_video_service_opt(None, OPTION_REFRESH, crate::server::service::SERVICE_OPTION_VALUE_TRUE);
            assert!(matches!(other_rx.lock().unwrap().try_recv(), Ok(CaptureNotice::CheckRefresh)));
            assert!(rx.lock().unwrap().try_recv().is_err());
        });
        let mut notifiers = FRAME_FETCHED_NOTIFIERS.lock().unwrap();
        notifiers.remove(&display);
        notifiers.remove(&(display + 1));
    }

    #[test]
    fn test_parse_static_refresh_interval() {
        assert_eq!(
            parse_static_refresh_interval("5000"),
            Duration::from_millis(5000)
        );
        // 0 disables the refresh cadence.
        assert_eq!(parse_static_refresh_interval("0"), Duration::ZERO);
        // unset / garbage falls back to the 3s default
        assert_eq!(
            parse_static_refresh_interval(""),
            Duration::from_millis(3000)
        );
        assert_eq!(
            parse_static_refresh_interval("abc"),
            Duration::from_millis(3000)
        );
        assert_eq!(
            parse_static_refresh_interval(" 3000 "),
            Duration::from_millis(3000)
        );
    }

    #[test]
    fn test_adapt_cpu_used() {
        // spare CPU -> slower speed (better quality), one step at a time
        assert_eq!(adapt_cpu_used(7, 0.30, false), 6);
        assert_eq!(adapt_cpu_used(6, 0.10, false), 6, "floor");
        // tight CPU -> faster speed (protect latency/frame rate)
        assert_eq!(adapt_cpu_used(6, 0.80, false), 7);
        assert_eq!(adapt_cpu_used(7, 0.95, false), 8);
        assert_eq!(adapt_cpu_used(8, 0.99, false), 8, "ceiling");
        // hysteresis band: hold steady
        assert_eq!(adapt_cpu_used(7, 0.60, false), 7);
        assert_eq!(adapt_cpu_used(6, 0.50, false), 6);
        // P0: while the user is interacting, encoding yields: never slows down
        // (slowing = more CPU for quality, squeezing input injection), and a
        // moderate load already raises the speed.
        assert_eq!(adapt_cpu_used(7, 0.30, true), 7, "no slow-down while typing");
        assert_eq!(adapt_cpu_used(6, 0.30, true), 6);
        assert_eq!(adapt_cpu_used(7, 0.60, true), 8, "raises earlier");
        assert_eq!(adapt_cpu_used(8, 0.99, true), 8);
    }

    #[test]
    fn test_should_skip_frame() {
        let budget = Some(Duration::from_micros(16_667));
        // A 5 ms encode has ample headroom at 60 Hz, despite being >0.70 ms.
        assert!(!should_skip_frame(5.0, budget, 60, false, false, false, false));
        // engage needs 4x the floor (48): a 30 Hz panel never oscillates
        assert!(
            !should_skip_frame(15.0, budget, 30, false, false, false, false),
            "30 Hz has no headroom to trade: engaging would halve it to 15"
        );
        assert!(should_skip_frame(15.0, budget, 60, false, false, false, false));
        // once engaged, sustain holds down to 2x the floor (24)
        assert!(should_skip_frame(15.0, budget, 30, false, false, false, true));
        assert!(!should_skip_frame(15.0, budget, 23, false, false, false, true));
        assert!(!should_skip_frame(
            15.0,
            budget,
            FLOOR_FPS,
            false,
            false,
            false,
            false
        ));
        assert!(!should_skip_frame(15.0, budget, 47, false, false, false, false));
        assert!(!should_skip_frame(15.0, None, 60, false, false, false, false));
        assert!(!should_skip_frame(
            15.0,
            Some(Duration::ZERO),
            60,
            false,
            false,
            false,
            false
        ));
        assert!(!should_skip_frame(15.0, budget, 60, true, false, false, false));
        assert!(!should_skip_frame(15.0, budget, 60, false, true, false, false));
        assert!(!should_skip_frame(15.0, budget, 60, false, false, true, false));
    }

    #[test]
    fn deferred_last_update_is_delivered_with_static_refresh_disabled() {
        use scrap::{GoogleImage, VpxDecoder, VpxDecoderConfig};
        let (width, height) = (320usize, 180usize);
        let quality = scrap::performance::STATIC_QUALITY;
        let mut encoder = Encoder::new(
            EncoderCfg::VPX(VpxEncoderConfig {
                width: width as _,
                height: height as _,
                quality,
                codec: VpxVideoCodecId::VP9,
                keyframe_interval: None,
            }),
            true,
        )
        .unwrap();
        let fmt = encoder.yuvfmt();
        let mut latest = vec![128u8; height * fmt.stride[2] + fmt.v];
        for y in 0..height {
            for x in 0..width {
                latest[y * fmt.stride[0] + x] = ((x * 17 + y * 31) % 220 + 16) as u8;
            }
        }
        let sp = GenericService::new("deferred-update-test".into(), false);
        let (tx, mut rx) = hbb_common::tokio::sync::mpsc::unbounded_channel();
        sp.on_subscribe(ConnInner::new(1, None, Some(tx)));
        let mut state = StaticRefreshState {
            live_desktop: false,
            #[cfg(all(windows, feature = "vram"))]
            detail: resource_policy::IdleDetail::Disabled,
            #[cfg(all(windows, feature = "vram"))]
            feedback: None,
            encoder_quality: resource_policy::EncoderQuality::new(quality),
            window_motion: Default::default(),
            episode_refreshes: 0,
            last_refresh_bytes: 0,
            last_refresh: Instant::now(),
            interval: Duration::ZERO,
            pending_frame: false,
            vpx_retry_at: None,
            latest_desktop: None,
        };
        let start = Instant::now();
        assert!(state.record_capture(EncodeOutcome::Failed, start).is_none());
        assert!(!state.pending_frame);
        assert!(state.record_capture(EncodeOutcome::RateLimited, start).is_none());
        assert!(state.pending_frame);
        assert_eq!(state.retry_wait(start), Duration::from_millis(16));
        assert_eq!(state.retry_wait(start + Duration::from_millis(16)), Duration::ZERO);
        // New pixels supersede the cached retry and can be encoded immediately.
        state.on_real_frame();
        assert!(state.retry_wait(start).is_zero());
        let sent = state.record_capture(EncodeOutcome::Sent(HashSet::from([1]), 123), start);
        assert_eq!(sent, Some(HashSet::from([1])));
        assert!(!state.pending_frame);
        // Let the real idle path deliver the last rate-limited picture below.
        state.record_capture(EncodeOutcome::RateLimited, start - Duration::from_millis(20));
        let mut failures = 0;
        let mut first = true;
        let mut repeats = 10;
        let prior = vec![128u8; latest.len()];
        handle_one_frame(
            0,
            &sp,
            EncodeInput::YUV(&prior),
            0,
            &mut encoder,
            Arc::new(Mutex::new(None)),
            &mut failures,
            &mut first,
            width,
            height,
            None,
            #[cfg(all(windows, feature = "vram"))]
            None,
        )
        .unwrap();
        let (_, prior_message) = rx.try_recv().unwrap().take();
        let Some(message::Union::VideoFrame(prior_vf)) = &prior_message.union else {
            panic!("initial video expected");
        };
        let Some(video_frame::Union::Vp9s(prior_packets)) = &prior_vf.union else {
            panic!("initial VP9 expected");
        };
        let mut decoder = VpxDecoder::new(VpxDecoderConfig {
            codec: VpxVideoCodecId::VP9,
        })
        .unwrap();
        for packet in &prior_packets.frames {
            for _ in decoder.decode(&packet.data).unwrap() {}
        }
        let result = on_static_frame(
            &mut encoder,
            quality,
            EncodeInput::YUV(&latest),
            1,
            0,
            &sp,
            Arc::new(Mutex::new(None)),
            &mut failures,
            &mut first,
            width,
            height,
            &mut repeats,
            10,
            &mut state,
            #[cfg(all(windows, feature = "vram"))]
            |_| panic!("disabled refresh must not read pixels"),
        )
        .unwrap();
        assert_eq!(result, Some(HashSet::from([1])));
        assert!(!state.pending_frame);
        assert_eq!(state.episode_refreshes, 0, "real update is not enhancement");
        let (_, message) = rx.try_recv().unwrap().take();
        let Some(message::Union::VideoFrame(vf)) = &message.union else {
            panic!("video expected")
        };
        let Some(video_frame::Union::Vp9s(packets)) = &vf.union else {
            panic!("VP9 expected")
        };
        let mut decoded = 0;
        for packet in &packets.frames {
            for image in decoder.decode(&packet.data).unwrap() {
                for y in 0..height {
                    let row = unsafe {
                        std::slice::from_raw_parts(
                            image.planes()[0].add(y * image.stride()[0] as usize),
                            width,
                        )
                    };
                    assert_eq!(row, &latest[y * fmt.stride[0]..y * fmt.stride[0] + width]);
                }
                decoded += 1;
            }
        }
        assert_eq!(decoded, 1);
        assert!(on_static_frame(
            &mut encoder,
            quality,
            EncodeInput::YUV(&latest),
            2,
            0,
            &sp,
            Arc::new(Mutex::new(None)),
            &mut failures,
            &mut first,
            width,
            height,
            &mut repeats,
            10,
            &mut state,
            #[cfg(all(windows, feature = "vram"))]
            |_| panic!("disabled refresh must not read pixels"),
        )
        .unwrap()
        .is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn test_refresh_converged() {
        // 640x360 test frame: converged outputs are ~100-600B, meaningful ~1KB+.
        let px = 640 * 360;
        assert!(!refresh_converged(1000, px), "1KB still carries repair");
        assert!(refresh_converged(500, px), "500B is skip-level");
        // scales with picture size: at 4K a skip-level frame itself is tens of
        // KB, so the threshold scales with the frame, not an absolute size.
        assert!(!refresh_converged(40_000, 3840 * 2160), "40KB at 4K carries repair");
        assert!(refresh_converged(20_000, 3840 * 2160), "20KB at 4K is skip-level");
    }

    #[test]
    fn test_static_action_cadence() {
        let i3s = Duration::from_secs(3);
        let px = 640 * 360;
        // Fresh episode: repair on the very first idle tick, no waiting.
        assert!(matches!(
            static_action(true, 0, 10, i3s, Duration::ZERO, 0, 0, px),
            StaticAction::Refresh
        ));
        // Still not converged (last refresh was fat): keep repairing every
        // idle tick immediately.
        assert!(matches!(
            static_action(true, 0, 10, i3s, Duration::ZERO, 3, 5000, px),
            StaticAction::Refresh
        ));
        // Converged: yield, only the watchdog cadence remains.
        assert!(matches!(
            static_action(true, 0, 10, i3s, Duration::from_secs(1), 5, 300, px),
            StaticAction::Nothing
        ));
        assert!(matches!(
            static_action(true, 0, 10, i3s, i3s, 5, 300, px),
            StaticAction::Refresh
        ));
        // A fat watchdog frame re-arms the continuous phase (state feedback,
        // not a timer: the watchdog discovered more damage).
        assert!(matches!(
            static_action(true, 0, 10, i3s, Duration::ZERO, 30, 4000, px),
            StaticAction::Refresh
        ));
        // Safety cap: after MAX_EPISODE_REFRESHES only the watchdog remains.
        assert!(matches!(
            static_action(true, 0, 10, i3s, Duration::ZERO, MAX_EPISODE_REFRESHES, 999999, px),
            StaticAction::Nothing
        ));
        assert!(matches!(
            static_action(true, 0, 10, i3s, i3s, MAX_EPISODE_REFRESHES, 999999, px),
            StaticAction::Refresh
        ));
        // buffering encoders burst first, then the same schedule.
        assert!(matches!(
            static_action(false, 0, 10, i3s, i3s, 0, 0, px),
            StaticAction::Burst
        ));
        assert!(matches!(
            static_action(false, 10, 10, i3s, Duration::ZERO, 0, 0, px),
            StaticAction::Refresh
        ));
        // interval 0 disables the whole mechanism.
        assert!(matches!(
            static_action(true, 0, 10, Duration::ZERO, Duration::from_secs(9999), 0, 0, px),
            StaticAction::Nothing
        ));
    }

    // ---- encode/decode loopback harness for the quality proof ----

    const TW: usize = 640;
    const TH: usize = 360;

    // I420 "document": light background with solid dark text-like strokes,
    // laid out as lines of period-8 "words" (3x5 px letters, 8px line pitch)
    // with a random start/length per line. The periodicity keeps the pattern
    // compressible enough for VP9's CBR drop-frame policy at test bitrates,
    // while the 3px strokes still carry the high-frequency detail that
    // quantization blurs. `variant` shifts lines horizontally (scrolling).
    fn document_frame(variant: usize) -> Vec<u8> {
        let (w, h) = (TW, TH);
        let mut yuv = vec![235u8; w * h * 3 / 2];
        let mut rng = 0x9e3779b97f4a7c15u64 ^ (variant as u64).wrapping_mul(2654435761);
        let col_blocks = w / 4;
        for row_block in 0..h / 8 {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let words = rng >> 33;
            let start = (words % (col_blocks as u64 / 4)) as usize;
            let len = ((words >> 20) % (col_blocks as u64 / 2)) as usize;
            let base_y = row_block * 8;
            for i in 0..len {
                let col_block = (start + i + variant) % col_blocks;
                if col_block % 8 == 7 {
                    continue; // word gap
                }
                for dy in 2..7 {
                    for dx in 1..4 {
                        let yy = base_y + dy;
                        let xx = col_block * 4 + dx;
                        yuv[yy * w + xx] = 16;
                    }
                }
            }
        }
        for c in yuv[w * h..].iter_mut() {
            *c = 128;
        }
        yuv
    }

    // Luma PSNR between a decoded ARGB frame and the source Y plane.
    // libyuv's I420ToARGB expands BT.601 limited range (Y in [16,235]) to full
    // range, so the source Y plane is mapped through the same expansion before
    // comparing; with neutral chroma (U=V=128) R=G=B=1.164383*(Y-16).
    fn psnr_luma(rgb: &ImageRgb, src_y: &[u8]) -> f64 {
        let stride = (TW * 4 + 63) & !63; // ImageRgb built with align 64
        let mut mse = 0f64;
        for yy in 0..TH {
            for xx in 0..TW {
                let i = yy * stride + xx * 4;
                let (b, g, r) = (
                    rgb.raw[i] as f64,
                    rgb.raw[i + 1] as f64,
                    rgb.raw[i + 2] as f64,
                );
                let y = 0.299 * r + 0.587 * g + 0.114 * b;
                let src = 1.164383 * (src_y[yy * TW + xx] as f64 - 16.0);
                let d = y - src;
                mse += d * d;
            }
        }
        mse /= (TW * TH) as f64;
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }

    struct Loop {
        encoder: Encoder,
        decoder: Decoder,
        rgb: ImageRgb,
        quality: f32,
        ms: i64,
    }

    impl Loop {
        fn new(quality: f32) -> Self {
            let encoder = Encoder::new(
                EncoderCfg::VPX(VpxEncoderConfig {
                    width: TW as _,
                    height: TH as _,
                    quality,
                    codec: VpxVideoCodecId::VP9,
                    keyframe_interval: None,
                }),
                false,
            )
            .unwrap();
            let decoder = Decoder::new(CodecFormat::VP9, None);
            assert!(decoder.valid(), "vp9 software decoder must be available");
            Loop {
                encoder,
                decoder,
                rgb: ImageRgb::new(ImageFormat::ARGB, 64),
                quality,
                ms: 0,
            }
        }

        // Encode `yuv`, decode it back, and measure quality against its Y plane.
        // Returns (encoded bytes, any keyframe, luma PSNR vs the pushed frame),
        // or None when the CBR rate control dropped the frame (no packet out).
        fn push(&mut self, yuv: &[u8], boosted: bool) -> Option<(usize, bool, f64)> {
            // 100ms pts steps: the CBR window budgets bits per frame from the
            // pts spacing, and 10fps-sized budgets keep the text pattern coded.
            self.ms += 100;
            let res = if boosted {
                with_quality_boost(&mut self.encoder, self.quality, |enc| {
                    enc.encode_to_message(EncodeInput::YUV(yuv), self.ms)
                })
            } else {
                self.encoder
                    .encode_to_message(EncodeInput::YUV(yuv), self.ms)
            };
            let vf = match res {
                Ok(vf) => vf,
                Err(_) => return None, // dropped by rate control
            };
            let mut bytes = 0;
            let mut key = false;
            if let Some(video_frame::Union::Vp9s(vp9s)) = vf.union.as_ref() {
                for f in vp9s.frames.iter() {
                    bytes += f.data.len();
                    key |= f.key;
                }
            } else {
                panic!("expected vp9s frames");
            }
            let mut texture = ImageTexture::default();
            let mut pixelbuffer = false;
            let mut chroma = None;
            let got = self
                .decoder
                .handle_video_frame(
                    vf.union.as_ref().unwrap(),
                    &mut self.rgb,
                    &mut texture,
                    &mut pixelbuffer,
                    &mut chroma,
                )
                .unwrap();
            assert!(got, "decoder produced no frame");
            let psnr = psnr_luma(&self.rgb, &yuv[..TW * TH]);
            Some((bytes, key, psnr))
        }
    }

    #[cfg(all(windows, feature = "vram"))]
    #[test]
    fn large_idle_snapshot_commits_only_after_the_last_bounded_transaction() {
        use crate::desktop_blocks::{self, regions};
        use hbb_common::protobuf::Message as _;
        let (width, height) = (1152, 512);
        let mut rng = 123u32;
        let bgra = (0..width * height * 4).map(|_| {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng as u8
        }).collect::<Vec<_>>();
        let read = |callback: &mut dyn FnMut(&[u8], usize)| {
            callback(&bgra, width * 4);
            Ok(())
        };
        assert!(idle_snapshot(width, height, 1, 0, false, usize::MAX, false, read).unwrap().is_none());
        assert!(idle_snapshot(width, height, 1, 0, false, 48 * 1024, true, read).unwrap().is_none());
        let result = idle_snapshot(width, height, 1, 0, true, regions::MAX_CREDIT, true, read).unwrap().unwrap();
        let Some(message::Union::VideoFrame(frame)) = result.union else { panic!("missing frame"); };
        assert!(!frame.latest_desktop);
        let update = desktop_blocks::blocks(&frame).unwrap();
        assert!(update.region_stream);
        let mut sender = regions::Sender::default();
        sender.allow_cache = true;
        let mut decoder = desktop_blocks::Decoder::default();
        assert!(sender.push(0, update, regions::MAX_CREDIT).unwrap());
        sender.limit_idle(0, regions::MAX_CREDIT);
        let mut count = 0;
        let mut shown = 0;
        while let Some(batch) = sender.take(0, update.generation, Instant::now()) {
            count += 1;
            assert!(batch.compute_size() <= regions::MAX_CREDIT as u64);
            let publish = decoder.apply(&batch).unwrap();
            let more = sender.acknowledge(&DesktopRegionReceipt {
                generation: update.generation, transaction: batch.transaction, ..Default::default()
            });
            assert_eq!(publish, !more);
            shown += usize::from(publish);
        }
        assert!(count > 1);
        assert_eq!(shown, 1);
        let mut rgba = bgra;
        for px in rgba.chunks_exact_mut(4) { px.swap(0, 2); }
        assert!(decoder.image().raw == rgba);
        println!("large still={} bytes, batches={count}, publications={shown}, differing pixels=0", desktop_blocks::bytes(update));
    }

    #[cfg(all(windows, feature = "vram"))]
    #[test]
    fn idle_snapshot_restores_single_pixel_colour_after_static_vp9() {
        let pitch = TW * 4 + 64;
        let mut bgra = vec![0x55; pitch * TH];
        let mut rgba = Vec::with_capacity(TW * TH * 4);
        for y in 0..TH {
            for x in 0..TW {
                let [r, g, b] = match (x + y / 12) % 16 {
                    0 => [245, 23, 61],
                    1 => [19, 47, 230],
                    _ => [248, 248, 248],
                };
                let i = y * pitch + 4 * x;
                bgra[i..i+4].copy_from_slice(&[b, g, r, 255]);
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let mut video = Loop::new(scrap::performance::STATIC_QUALITY);
        let mut yuv = Vec::new();
        let pixels = scrap::PixelBuffer::with_BGRA(&bgra, TW, TH);
        scrap::convert_to_yuv(&pixels, video.encoder.yuvfmt(), &mut yuv, &mut Vec::new()).unwrap();
        let (bytes, _, _) = video.push(&yuv, true).unwrap();
        let blurred = video.rgb.raw.chunks_exact(4).zip(rgba.chunks_exact(4))
            .filter(|(p, q)| p[2].abs_diff(q[0]) > 16 || p[0].abs_diff(q[2]) > 16).count();
        assert!(blurred >= TW * TH / 16);
        let message = idle_snapshot(TW, TH, 123, 2, true, usize::MAX, false, |read| {
            read(&bgra, pitch);
            Ok(())
        }).unwrap().unwrap();
        let Some(message::Union::VideoFrame(frame)) = message.union else { panic!("missing frame"); };
        assert!(frame.latest_desktop);
        assert_eq!(frame.display, 2);
        let update = crate::desktop_blocks::blocks(&frame).unwrap();
        assert_eq!(update.pts, 123);
        let mut viewer = crate::desktop_blocks::Decoder::default();
        assert!(viewer.apply(update).unwrap());
        assert!(viewer.image().raw == rgba);
        println!("VP9 static bytes={bytes}, red/blue error >16 pixels={blurred}, exact repair bytes={}, differing pixels=0",
            crate::desktop_blocks::bytes(update));
        assert!(idle_snapshot(8192, 8192, 1, 0, false, usize::MAX, false, |_| panic!("oversized read")).unwrap().is_none());
        assert!(idle_snapshot(TW, TH, 1, 0, false, usize::MAX, false, |_| Err(WouldBlock.into())).is_err());
    }

    #[test]
    fn quality_first_444_preserves_pixels_dimensions_and_every_frame() {
        use scrap::{GoogleImage, VpxDecoder, VpxDecoderConfig};
        for (width, height) in [(320usize, 180usize), (641, 359)] {
            let mut encoder = Encoder::new(
                EncoderCfg::VPX(VpxEncoderConfig {
                    width: width as _,
                    height: height as _,
                    quality: scrap::performance::STATIC_QUALITY,
                    codec: VpxVideoCodecId::VP9,
                    keyframe_interval: None,
                }),
                true,
            )
            .unwrap();
            let mut decoder = VpxDecoder::new(VpxDecoderConfig {
                codec: VpxVideoCodecId::VP9,
            })
            .unwrap();
            let fmt = encoder.yuvfmt();
            let offsets = [0, fmt.u, fmt.v];
            let mut source = vec![0u8; fmt.v + fmt.stride[2] * height];
            let mut decoded = 0;
            for frame in 0..12 {
                for plane in 0..3 {
                    for y in 0..height {
                        for x in 0..width {
                            // Single-pixel chroma detail is destroyed by 4:2:0.
                            source[offsets[plane] + y * fmt.stride[plane] + x] =
                                ((x * 41 + y * 17 + frame * 23 + plane * 67) % 220 + 16) as u8;
                        }
                    }
                }
                let vf = encoder
                    .encode_to_message(EncodeInput::YUV(&source), (frame * 1000 / 360) as i64)
                    .unwrap();
                let Some(video_frame::Union::Vp9s(packets)) = vf.union else {
                    panic!("expected VP9 packets");
                };
                for packet in packets.frames {
                    for image in decoder.decode(&packet.data).unwrap() {
                        assert_eq!((image.width(), image.height()), (width, height));
                        assert_eq!(image.chroma(), Chroma::I444);
                        let strides = image.stride();
                        let planes = image.planes();
                        for plane in 0..3 {
                            for y in 0..height {
                                let row = unsafe {
                                    std::slice::from_raw_parts(
                                        planes[plane].add(y * strides[plane] as usize),
                                        width,
                                    )
                                };
                                let begin = offsets[plane] + y * fmt.stride[plane];
                                assert_eq!(
                                    row,
                                    &source[begin..begin + width],
                                    "frame={frame}, plane={plane}, row={y}"
                                );
                            }
                        }
                        decoded += 1;
                    }
                }
            }
            assert_eq!(decoded, 12, "high-rate timestamps must not drop frames");
        }
    }

    #[test]
    fn av1_quality_first_444_preserves_pixels_after_quality_updates() {
        use scrap::{aom::AomDecoder, GoogleImage};
        for (width, height) in [(320usize, 180usize), (641, 359)] {
            let mut encoder = Encoder::new(
                EncoderCfg::AOM(AomEncoderConfig {
                    width: width as _,
                    height: height as _,
                    quality: Quality::Best.ratio(),
                    keyframe_interval: None,
                }),
                true,
            )
            .unwrap();
            let mut decoder = AomDecoder::new().unwrap();
            let fmt = encoder.yuvfmt();
            let offsets = [0, fmt.u, fmt.v];
            let mut source = vec![0u8; fmt.v + fmt.stride[2] * height];
            let mut decoded = 0;
            for frame in 0..12 {
                for plane in 0..3 {
                    for y in 0..height {
                        for x in 0..width {
                            // Single-pixel chroma detail is destroyed by 4:2:0.
                            source[offsets[plane] + y * fmt.stride[plane] + x] =
                                ((x * 41 + y * 17 + frame * 23 + plane * 67) % 220 + 16) as u8;
                        }
                    }
                }
                encoder
                    .set_quality(scrap::performance::STATIC_QUALITY)
                    .unwrap();
                let vf = encoder
                    .encode_to_message(EncodeInput::YUV(&source), (frame * 1000 / 360) as i64)
                    .unwrap();
                let Some(video_frame::Union::Av1s(packets)) = vf.union else {
                    panic!("expected AV1 packets");
                };
                for packet in packets.frames {
                    for image in decoder.decode(&packet.data).unwrap() {
                        assert_eq!((image.width(), image.height()), (width, height));
                        assert_eq!(image.chroma(), Chroma::I444);
                        let strides = image.stride();
                        let planes = image.planes();
                        for plane in 0..3 {
                            for y in 0..height {
                                let row = unsafe {
                                    std::slice::from_raw_parts(
                                        planes[plane].add(y * strides[plane] as usize),
                                        width,
                                    )
                                };
                                let begin = offsets[plane] + y * fmt.stride[plane];
                                assert_eq!(
                                    row,
                                    &source[begin..begin + width],
                                    "frame={frame}, plane={plane}, row={y}"
                                );
                            }
                        }
                        decoded += 1;
                    }
                }
                encoder.set_quality(Quality::Best.ratio()).unwrap();
            }
            assert_eq!(decoded, 12, "high-rate timestamps must not drop frames");
        }
    }

    // 需求1核心证明：静止后带质量提升的重编码让画面渐进变清晰。
    // 运动期以低画质编码（模拟带宽受限的动态阶段），随后画面静止：
    // - 旧行为：不再编码，画质停留在运动期水平（~34dB 量级）；
    // - 普通重发（无提升，同样 3s 节奏）：慢节奏让每帧 CBR 预算变大，部分修复；
    // - 静止刷新（本次实现：质量提升 + 3s 节奏）：额外 ~2dB，总量 +10dB 以上，
    //   且超过同等码率下全新关键帧的画质（P 帧残差修补比整帧 intra 更省）。
    #[test]
    fn test_static_refresh_progressively_restores_quality() {
        let quality = Quality::Low.ratio();
        let mut refreshed = Loop::new(quality);
        let mut control = Loop::new(quality);

        // Motion period: 12 different frames at low quality (100ms steps).
        let mut psnr_motion = 0f64;
        let mut motion_pushes = 0usize;
        for i in 0..12usize {
            let frame = document_frame(i);
            if let Some((.., p)) = refreshed.push(&frame, false) {
                psnr_motion = p;
                motion_pushes += 1;
            }
            let _ = control.push(&frame, false);
        }
        assert!(motion_pushes >= 8, "motion frames must mostly get coded");
        // Screen goes static on the last frame.
        let still = document_frame(11);
        let src = still.clone();

        // Control: plain re-encodes at the same slow cadence, no quality boost.
        let mut psnr_plain = psnr_motion;
        let mut plain_bytes = 0usize;
        let mut plain_pushes = 0usize;
        for _ in 0..12 {
            control.ms += 2900; // push() adds another 100 -> 3s cadence
            if let Some((b, .., p)) = control.push(&src, false) {
                psnr_plain = p;
                plain_bytes = b;
                plain_pushes += 1;
            }
        }
        assert!(plain_pushes >= 8, "plain repeats must mostly get coded");

        // New behavior: static refresh through the production boost helper,
        // at the production cadence (one frame per ~3s).
        let mut psnr_boosted = psnr_motion;
        let mut refresh_bytes = 0usize;
        let mut refresh_key = false;
        let mut refresh_pushes = 0usize;
        for _ in 0..12 {
            refreshed.ms += 2900;
            if let Some((b, k, p)) = refreshed.push(&src, true) {
                psnr_boosted = p;
                refresh_bytes = b;
                refresh_key |= k;
                refresh_pushes += 1;
            }
        }
        assert!(refresh_pushes >= 8, "refresh frames must mostly get coded");

        println!("quality ratio (motion period): {quality}");
        println!("PSNR after motion (old behavior stays here): {psnr_motion:.2} dB");
        println!("PSNR after 12 plain repeats @3s (no boost):   {psnr_plain:.2} dB");
        println!("PSNR after 12 static refreshes @3s (new):     {psnr_boosted:.2} dB");
        println!(
            "frame bytes: plain repeat = {plain_bytes}, static refresh = {refresh_bytes}"
        );

        // The refresh must massively sharpen the static frame...
        assert!(
            psnr_boosted > psnr_motion + 5.0,
            "static refresh must improve quality by >5 dB, got {psnr_motion:.2} -> {psnr_boosted:.2}"
        );
        // ...and the boost must beat plain re-sending at the same cadence.
        assert!(
            psnr_boosted > psnr_plain + 1.0,
            "boosted refresh must beat plain repeats by >1 dB, got plain {psnr_plain:.2} vs boosted {psnr_boosted:.2}"
        );
        // Infinite GOP must hold: refresh frames are inter-frames.
        assert!(!refresh_key, "static refresh must not emit keyframes");
    }

    // 基准对比：同一编码器管线上，原版（静止后静默）vs 本版（静止刷新），
    // 输出画质/带宽/CPU 三组可核验数字。
    #[test]
    fn comparison_static_quality_bandwidth_cpu_vs_upstream() {
        let quality = Quality::Low.ratio();
        let mut l = Loop::new(quality);
        // 运动期：12 帧低画质编码，模拟带宽受限的动态阶段（两版完全相同）。
        let mut psnr_motion = 0f64;
        for i in 0..12usize {
            if let Some((.., p)) = l.push(&document_frame(i), false) {
                psnr_motion = p;
            }
        }
        let still = document_frame(11);

        // 原版行为：静止后不再编码、不再发送（vpx 为 latency-free，走 WasBlock 静默路径）。
        // 画质定格在 psnr_motion，带宽 0，CPU 0。

        // 本版行为：每 3 秒一次带质量提升的静止刷新，持续 60 秒。
        let mut total_bytes = 0usize;
        let mut refresh_count = 0usize;
        let mut encode_cpu = Duration::ZERO;
        let mut psnr_trace: Vec<(u32, f64)> = vec![(0, psnr_motion)];
        for s in 1..=20u32 {
            l.ms += 2900; // push() adds 100 more -> 3s cadence
            let t = std::time::Instant::now();
            let vf = with_quality_boost(&mut l.encoder, l.quality, |enc| {
                enc.encode_to_message(EncodeInput::YUV(&still), l.ms)
            })
            .expect("refresh frame");
            encode_cpu += t.elapsed();
            let mut bytes = 0usize;
            if let Some(video_frame::Union::Vp9s(vp9s)) = vf.union.as_ref() {
                for f in vp9s.frames.iter() {
                    bytes += f.data.len();
                }
            }
            total_bytes += bytes;
            refresh_count += 1;
            let mut texture = ImageTexture::default();
            let mut pb = false;
            let mut chroma = None;
            assert!(l
                .decoder
                .handle_video_frame(
                    vf.union.as_ref().unwrap(),
                    &mut l.rgb,
                    &mut texture,
                    &mut pb,
                    &mut chroma,
                )
                .unwrap());
            psnr_trace.push((s * 3, psnr_luma(&l.rgb, &still[..TW * TH])));
        }
        let final_psnr = psnr_trace.last().unwrap().1;
        let avg_refresh_bytes = total_bytes / refresh_count.max(1);
        let kbps = total_bytes as f64 * 8.0 / 60.0 / 1000.0;
        let avg_encode_ms = encode_cpu.as_secs_f64() * 1000.0 / refresh_count as f64;
        let duty_pct = encode_cpu.as_secs_f64() / 60.0 * 100.0;
        let trace_str = psnr_trace
            .iter()
            .map(|(s, p)| format!("{s}s={p:.1}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!("=== 静止 60 秒对比（运动期质量定格在 {psnr_motion:.2} dB）===");
        println!("原版: 发送 0 帧 / 0 字节 / PSNR {psnr_motion:.2} dB（定格）");
        println!(
            "本版: 发送 {refresh_count} 帧 / {total_bytes} 字节（平均 {kbps:.2} kbps）"
        );
        println!(
            "      PSNR {psnr_motion:.2} -> {final_psnr:.2} dB（+{:.2} dB）",
            final_psnr - psnr_motion
        );
        println!(
            "      单帧平均 {avg_refresh_bytes} B；编码耗时 {avg_encode_ms:.2} ms/帧，占空比 {duty_pct:.3}%"
        );
        println!("轨迹: {trace_str}");

        // 回归钉子：提升显著、带宽近零、CPU 近零。
        assert!(final_psnr > psnr_motion + 10.0);
        assert!(kbps < 20.0, "static overhead must stay near zero: {kbps}");
        assert!(duty_pct < 1.0, "static CPU must stay near zero: {duty_pct}");
    }

    // A complete repair may be large; repeated settled frames must be cheap.
    #[test]
    fn test_static_refresh_restores_quality_then_converges_to_small_packets() {
        let quality = Quality::Balanced.ratio();
        let mut l = Loop::new(quality);
        let still = document_frame(3);
        // first encode of an encoder is a keyframe
        let (key_bytes, key, initial_psnr) = l
            .push(&still, false)
            .expect("first frame must not be dropped");
        assert!(key, "first encode must be a keyframe");
        // motion to build a quantized reference
        for i in 0..6 {
            let _ = l.push(&document_frame(i + 10), false);
        }
        let (refresh_bytes, refresh_key, repaired_psnr) = l
            .push(&still, true)
            .expect("refresh frame must not be dropped");
        println!("keyframe = {key_bytes} bytes, static refresh = {refresh_bytes} bytes");
        assert!(!refresh_key);
        assert!(
            repaired_psnr > initial_psnr + 5.0,
            "refinement must restore detail before optimizing byte count"
        );
        // Recovering all quantization residual may initially cost as much as a
        // keyframe. Once repaired, repeated frames must become cheap again.
        let (settled_bytes, settled_key, settled_psnr) =
            l.push(&still, true).expect("settled frame must be encoded");
        assert!(!settled_key);
        assert!(settled_psnr >= repaired_psnr - 0.1);
        assert!(settled_bytes * 10 < key_bytes,
            "settled frame ({settled_bytes} B) must be much smaller than a keyframe ({key_bytes} B)");
    }
}
