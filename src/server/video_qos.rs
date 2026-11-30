use super::*;
mod resources;
mod latency_guard;
mod resource_policy;
use scrap::codec::{Quality, BR_BALANCED, BR_BEST, BR_SPEED};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/*
FPS adjust:
a. new user connected => set to INIT_FPS
b. TestDelay reply => update the user's fps from the excess delay, the reply's delay
   above the baseline this connection has shown so far:
     startup: two consecutive replies with excess < 50 ms permit doubling toward
       the viewer's cap; a higher excess or a brake ends this acceleration;
     excess < DELAY_THRESHOLD_150MS: a good reply; grows the fps, and after a
       reduction returns to the level held before it after two good replies;
     excess >= DELAY_THRESHOLD_150MS: a bad reply; nothing happens until three in a
       row confirm congestion, including after each reduction. FPS drops by a
       fifth at most; a second of excess cannot wait and halves it immediately.
       A recent fast restore also permits halving at 600 ms of excess.
   While the bitrate can still be reduced (ABR) it is reduced first and the fps keeps
   a floor: bitrate-targeted encoders do not send fewer bytes at fewer frames.
c. probe outstanding for more than two seconds => halve the fps for every further
   second, down to MIN_AUTO_FPS and never above the target it found; the late
   reply does not reduce again. Automatic reductions respect this floor unless
   the viewer requested a lower FPS cap.
d. second timeout / TestDelay reply => real fps is the minimum over all users;
   every user starts at INIT_FPS, adapts from its own target and is capped by its
   own limit, never by that minimum or by another user's limit

ratio adjust:
a. user set image quality => update to the maximum ratio of the latest quality
b. 3 seconds timeout => update ratio according to network delay
    When network delay < DELAY_THRESHOLD_150MS, increase ratio, max 150kbps;
    When a user calls for a reduction (two bad replies in a row, or a probe still
    out at the second tick past two seconds), decrease ratio by the step that user's
    own delay and confirmation call for, the most conservative step over all users;
    one slow reply or one short stall does not, and one user's spike is never paired
    with another user's confirmation.
c. confirmed congestion => decrease ratio at once, when the 3 seconds cooldown allows

delay:
    TestDelay shares the video stream, so it measures the queue in front of it rather
    than the path RTT. The baseline starts at the first reply and follows lower
    delays immediately. Old minima expire after 20 fresh replies; a higher window
    minimum is learned gradually only when the recent floor is no longer rising.
    Outstanding-probe checks and their late replies do not age this window.
*/

// Constants
pub const FPS: u32 = 30;
pub const MIN_FPS: u32 = 1;
// Limits for the legacy feedback controller. The running video service uses
// quality_first(), whose frame interval is zero and bypasses this controller.
//
// —— quality_first 的延迟安全阀 ——
// 操作响应与保底帧率优先于画质。“探测超额持续确认”或“探测长时间无应答”意味着
// 发送队列在堆积：可靠传输下延迟会无界增长并拖垮音频/控制共线消息——延迟是
// 有感伤害，优先级高于画质。安全阀只在上述证据下临时分两档下调有效码率
// （Best → 0.75x → Low），严重延迟则由 latency_guard 继续降低码率。
// 全部观看者连续 5 个干净回复后逐档回升。帧间隔始终为零。
const VALVE_BAD_EXCESS_MS: u32 = 600;
const VALVE_BAD_CONFIRM: usize = 3;
const VALVE_STALL_ENGAGE_MS: u128 = 4000;
const VALVE_GOOD_RECOVERY: usize = 5;
const VALVE_MAX_STEPS: u8 = 2;
const VALVE_FACTOR: f32 = 0.5;

// —— 优先级栈的另两环 ——
// 保底帧率（P1）：交付速率低于保底且采集循环整秒无空闲（编码饱和）时，用
// 画质换帧率——阀门降码率 + cpu-used 升速，直到速率回到保底之上。
pub const FLOOR_FPS: usize = 12;
const CADENCE_CONFIRM: u8 = 3;
// 输入实时性（P0）：交互期间编码让路——cpu-used 只升不降，保持编码轻量。
const INPUT_ACTIVE_WINDOW: Duration = Duration::from_millis(300);
pub const MAX_FPS: u32 = 240;
pub const INIT_FPS: u32 = 15;
const MIN_AUTO_FPS: u32 = 5;
const FPS_TIER_HIGH: u32 = MAX_FPS;

// Bitrate ratio constants for different quality levels
const BR_MAX: f32 = 40.0; // 2000 * 2 / 100
const BR_MIN: f32 = 0.2;
const BR_MIN_HIGH_RESOLUTION: f32 = 0.1; // For high resolution, BR_MIN is still too high, so we set a lower limit
const MAX_BR_MULTIPLE: f32 = 1.0;

/// The lowest upward-probe ceiling. Desktop content is visually lossless around this
/// rate for 1080p-1440p. A high-resolution desktop needs proportionally more bits for
/// the same clarity, and a clean link has them, so the ceiling also scales with the
/// encoder's base bitrate. A slow path is still bounded by the delivery receipts rather
/// than by this number.
const BOOST_CEILING_MIN_KBPS: f32 = 40_000.0;
/// The multiple of the encoder's base bitrate the probe may ask for at most. Kept below
/// `BR_MAX`; how much of it a path actually carries is the delivery receipts' decision.
const BOOST_CEILING_BASE_MULTIPLE: f32 = 4.0;
/// Multiplicative step of the upward probe.
const BOOST_STEP: f32 = 1.25;
/// A moving path may use a quarter more than it just delivered: rate control can
/// catch short-term spare capacity, but a target far above the delivered rate only
/// makes frames larger and the picture slower.
const CAPACITY_HEADROOM: f32 = 1.25;
/// Clean delay samples required per upward step.
const BOOST_GOOD_SAMPLES: u32 = 3;
/// A sample only counts toward an upward step while the excess over the path's
/// own baseline is this small. A path that already queues is not spare capacity.
const BOOST_CLEAN_EXCESS_MS: u32 = 40;
/// Absolute cap on the probe multiplier; the bitrate ceiling still applies.
const BOOST_MAX: f32 = 8.0;

const HISTORY_DELAY_LEN: usize = 2;
const ADJUST_RATIO_INTERVAL: usize = 3; // Adjust quality ratio every 3 seconds
const DYNAMIC_SCREEN_THRESHOLD: usize = 2; // Allow increase quality ratio if encode more than 2 times in one second
const DELAY_THRESHOLD_150MS: u32 = 150; // 150ms is the threshold for good network condition
const RESTORE_GUARD_SAMPLES: u8 = 5; // A restored level that congests this soon is lowered

#[derive(Default, Debug, Clone)]
struct UserDelay {
    stall_ticks: u8, // timer ticks the outstanding probe has been out beyond two seconds
    delay_history: VecDeque<u32>,
    fps: Option<u32>,
    rtt_calculator: RttCalculator,
    quick_increase_fps_count: usize,
    increase_fps_count: usize,
    consecutive_bad_samples: usize,
    fps_bad_samples: u8, // fresh bad replies since the last FPS reduction
    good_samples: usize, // since the last reduction, capped at 3
    replies_after_bitrate_reduction: Option<u8>,
    fps_before_congestion: Option<u32>, // level to return to once replies are good again
    samples_since_restore: Option<u8>,  // set by a restore, cleared once it proved stable
    stall_reference_fps: Option<u32>,   // fps when the outstanding probe passed two seconds
    startup_good_samples: u8,           // u8::MAX permanently ends startup acceleration
}

impl UserDelay {
    fn add_delay(&mut self, delay: u32) {
        if self.delay_history.len() >= HISTORY_DELAY_LEN {
            self.delay_history.pop_front();
        }
        self.delay_history.push_back(delay);
    }

    fn limit_fps_change(
        &mut self,
        current_fps: u32,
        fps: u32,
        delay: u32,
        bitrate_first: bool,
        braked: bool,
    ) -> u32 {
        // A spike stays in the average for several samples; confirm congestion with fresh samples.
        let delay = delay.saturating_sub(self.rtt_calculator.get_rtt().unwrap_or_default());
        if let Some(samples) = self.samples_since_restore.as_mut() {
            *samples = samples.saturating_add(1);
        }
        if delay < DELAY_THRESHOLD_150MS {
            self.consecutive_bad_samples = 0;
            self.fps_bad_samples = 0;
            self.replies_after_bitrate_reduction = None;
            self.good_samples = (self.good_samples + 1).min(3);
            return self.recover(current_fps, fps);
        }
        self.consecutive_bad_samples = (self.consecutive_bad_samples + 1).min(3);
        self.fps_bad_samples = (self.fps_bad_samples + 1).min(3);
        if let Some(replies) = self.replies_after_bitrate_reduction.as_mut() {
            *replies = (*replies + 1).min(2);
        }
        let failed_restore = delay >= 600
            && self
                .samples_since_restore
                .is_some_and(|samples| samples <= RESTORE_GUARD_SAMPLES);
        // A level that congests right after being restored is not the level to return to.
        if self
            .samples_since_restore
            .is_some_and(|samples| samples <= RESTORE_GUARD_SAMPLES)
            && (failed_restore || self.consecutive_bad_samples >= 3)
        {
            self.fps_before_congestion = Some(current_fps - current_fps / 4);
            self.samples_since_restore = None;
        }
        // The timeout brake already reduced for the probe this reply answers.
        if fps >= current_fps || braked {
            return current_fps;
        }
        // An extra second of delay cannot wait for another confirmation.
        if !failed_restore
            && delay < 1000
            && (self.fps_bad_samples < 3
                || (bitrate_first && self.replies_after_bitrate_reduction.unwrap_or_default() < 2))
        {
            return current_fps;
        }
        // A fast restore probes capacity. Roll it back promptly if the queue grows
        // again, rather than waiting through another ordinary confirmation window.
        let divisor = if delay >= 1000 || failed_restore {
            2
        } else {
            5
        };
        self.on_reduction(current_fps);
        fps.max(current_fps.saturating_sub((current_fps / divisor).max(1)))
    }

    // Fresh low-delay replies permit recovery even while the average contains a spike:
    // a little at first, then back to the level held before congestion.
    fn recover(&mut self, current_fps: u32, fps: u32) -> u32 {
        let gradual = current_fps + (current_fps / 10).max(1);
        let level = self
            .fps_before_congestion
            .filter(|level| *level > current_fps);
        match (self.good_samples, level) {
            (2 | 3, Some(level)) => {
                self.fps_before_congestion = None;
                self.samples_since_restore = Some(0);
                fps.max(level)
            }
            (3, None) => {
                self.fps_before_congestion = None;
                fps.max(current_fps + (current_fps / 5).max(2))
            }
            _ => gradual,
        }
    }

    fn accelerate_startup(
        &mut self,
        current_fps: u32,
        fps: u32,
        cap: u32,
        delay: u32,
        braked: bool,
    ) -> u32 {
        if self.startup_good_samples == u8::MAX {
            return fps;
        }
        let excess = delay.saturating_sub(self.rtt_calculator.get_rtt().unwrap_or_default());
        // A low-load sample does not establish capacity: require two clean replies
        // per step and abandon startup probing on the first sign of queue growth.
        if braked || excess >= 50 || current_fps >= cap {
            self.startup_good_samples = u8::MAX;
            return fps;
        }
        self.startup_good_samples += 1;
        if self.startup_good_samples < 2 {
            return fps;
        }
        self.startup_good_samples = 0;
        let accelerated = fps.max(current_fps.saturating_mul(2)).min(cap);
        if accelerated >= cap {
            self.startup_good_samples = u8::MAX;
        }
        accelerated
    }

    // The first reduction of an episode remembers the level to return to.
    fn on_reduction(&mut self, current_fps: u32) {
        self.startup_good_samples = u8::MAX;
        self.good_samples = 0;
        self.fps_bad_samples = 0;
        if self.fps_before_congestion.is_none() {
            self.fps_before_congestion = Some(current_fps);
        }
    }

    // Bitrate is cut on confirmation only: two bad replies in a row, or a probe still
    // outstanding at the second tick past two seconds.  One slow reply or one short
    // stall is jitter, and a static screen would never earn the cut back.
    fn needs_bitrate_reduction(&self) -> bool {
        self.consecutive_bad_samples >= 2 || self.stall_ticks >= 2
    }

    // The bitrate step this viewer's own evidence calls for, None when it calls for
    // none.  Severity and confirmation come from the same viewer; the controller
    // never pairs one viewer's spike with another viewer's confirmation.
    fn ratio_reduction(&self) -> Option<f32> {
        if !self.needs_bitrate_reduction() {
            return None;
        }
        let excess = self.avg_delay();
        let confirmed = self.consecutive_bad_samples >= 3;
        Some(if excess < 200 {
            0.95
        } else if excess < 300 {
            0.9
        } else if excess < 500 {
            if confirmed {
                0.7
            } else {
                0.85
            }
        } else if confirmed {
            0.5
        } else {
            0.8
        })
    }

    // Average delay above the baseline: what the queue adds on top of the path itself.
    fn avg_delay(&self) -> u32 {
        if self.delay_history.is_empty() {
            return DELAY_THRESHOLD_150MS;
        }
        let avg_delay = self.delay_history.iter().sum::<u32>() / self.delay_history.len() as u32;
        avg_delay.saturating_sub(self.rtt_calculator.get_rtt().unwrap_or_default())
    }
}

// User session data structure
#[derive(Default, Debug, Clone)]
struct UserData {
    auto_adjust_fps: Option<u32>, // reserve for compatibility
    custom_fps: Option<u32>,
    quality: Option<(i64, Quality)>, // (time, quality)
    delay: UserDelay,
    record: bool,
    joined_at: Option<Instant>, // set by on_connection_open; the start-up guard's clock
    resource_feedback: resources::Feedback,
    latency_guard: latency_guard::Guard,
    desktop_delivery: Option<latency_guard::DesktopDelivery>,
}

/// The QoS controller's policy numbers, as a deployment may set them.
///
/// ## What is here, and what is deliberately not
///
/// These are the numbers a machine or a network can legitimately disagree about: the frame-rate
/// floor an idle screen is held to, the ceiling a recovered session may climb back to, the rate
/// ratio called "balanced" and the one called "as cheap as it gets". Every default here equals the
/// constant it replaced, so landing this struct changes no session's behaviour; what it adds is that
/// a deployment can change them without a rebuild.
///
/// What is *not* here is the priority stack itself: input latency first, then a guaranteed frame
/// rate, then picture quality (`需求/需求01-体验优先级与资源策略.md`). That is the product's soul
/// rather than a preference, and there is no field for it — a file that tried to say "quality before
/// latency" would be naming a key this struct does not have, and would be refused as unknown rather
/// than quietly ignored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QosPolicy {
    /// Lowest frame rate the controller will settle on.
    pub min_fps: u32,
    /// Highest frame rate it will accept.
    pub max_fps: u32,
    /// Below this many frames in a cadence window, a stalled-but-sending screen is suspected.
    pub floor_fps: usize,
    /// The frame-rate ceiling for viewers without an explicit one.
    pub tier_high_fps: u32,
    /// The rate ratio the controller treats as balanced.
    pub br_balanced: f32,
    /// The lowest rate ratio it will go to.
    pub br_speed: f32,
}

impl Default for QosPolicy {
    fn default() -> Self {
        // Every one of these is the constant that was hard-coded before this struct existed.
        Self {
            min_fps: MIN_FPS,
            max_fps: MAX_FPS,
            floor_fps: FLOOR_FPS,
            tier_high_fps: FPS_TIER_HIGH,
            br_balanced: BR_BALANCED,
            br_speed: BR_SPEED,
        }
    }
}

/// The composition file's name.
pub const QOS_COMPOSITION_FILE: &str = "qos-composition.json";

/// What a composition file may say.
///
/// Unknown keys are refused, which is what keeps the priority stack unreachable: there is no field
/// for it, so naming it is an error rather than a setting that silently does nothing.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct QosComposition {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_fps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_fps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    floor_fps: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tier_high_fps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    br_balanced: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    br_speed: Option<f32>,
}

/// The policy in force: the built-in numbers, plus whatever this machine's file overrides.
///
/// Read once per process. The controller consults it on every adjustment, which happens per report
/// rather than per frame — but a file read per adjustment would still be a file read on the
/// session's path, so it is cached, and the cache is what makes "read the file once" a fact rather
/// than a hope.
pub fn qos_policy() -> QosPolicy {
    use std::sync::OnceLock;
    static POLICY: OnceLock<QosPolicy> = OnceLock::new();
    *POLICY.get_or_init(load_qos_policy)
}

/// The loader, exposed for tests that need to exercise the file path without the process-wide cache.
pub(crate) fn load_qos_policy() -> QosPolicy {
    policy_from(hbb_common::config::Config::path(QOS_COMPOSITION_FILE))
}

/// The file-reading half, so a test can point it at a scratch directory.
pub(crate) fn policy_from(path: std::path::PathBuf) -> QosPolicy {
    let mut policy = QosPolicy::default();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return policy; // No file is the normal state.
    };
    let composition: QosComposition = match serde_json::from_str(&raw) {
        Ok(composition) => composition,
        Err(e) => {
            // Reported and ignored: an unreadable policy file must not stop a session from running.
            // Refusing the session would trade a diagnostic for an outage — the same trade the
            // transport and encoder compositions make.
            eprintln!("qos composition: {path:?} is not readable ({e}); using the built-in policy");
            return policy;
        }
    };
    if composition.version != 1 {
        eprintln!(
            "qos composition: format version {} is not 1; using the built-in policy",
            composition.version
        );
        return policy;
    }
    if let Some(v) = composition.min_fps {
        policy.min_fps = v;
    }
    if let Some(v) = composition.max_fps {
        policy.max_fps = v;
    }
    if let Some(v) = composition.floor_fps {
        policy.floor_fps = v;
    }
    if let Some(v) = composition.tier_high_fps {
        policy.tier_high_fps = v;
    }
    if let Some(v) = composition.br_balanced {
        policy.br_balanced = v;
    }
    if let Some(v) = composition.br_speed {
        policy.br_speed = v;
    }
    // A ceiling below the floor makes every clamp downstream nonsense; refusing the combination and
    // keeping the defaults is the honest response to a file that contradicts itself.
    if policy.max_fps < policy.min_fps {
        eprintln!(
            "qos composition: max_fps ({}) is below min_fps ({}); using the built-in policy",
            policy.max_fps, policy.min_fps
        );
        return QosPolicy::default();
    }
    eprintln!("qos composition: policy overridden by {path:?}: {policy:?}");
    policy
}

#[derive(Default, Debug, Clone)]
struct DisplayData {
    send_counter: usize, // Number of times encode during period
    support_changing_quality: bool,
    resource_budget: resources::Budget,
}

/// Input handlers only publish an instant. They must never wait for codec work under VIDEO_QOS.
#[derive(Clone, Default)]
pub(super) struct InputActivity(Arc<Mutex<Option<Instant>>>);

impl InputActivity {
    pub(super) fn note(&self) {
        *self.0.lock().unwrap() = Some(Instant::now());
    }

    pub(super) fn active(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .is_some_and(|t| t.elapsed() < INPUT_ACTIVE_WINDOW)
    }
}

// Main QoS controller structure
pub struct VideoQoS {
    /// The policy numbers in force: built-in defaults, or this machine's overrides.
    policy: QosPolicy,
    quality_first: bool,
    valve_steps: u8,
    input_activity: InputActivity,
    cadence_short: u8,
    fps: u32,
    ratio: f32,
    users: HashMap<i32, UserData>,
    displays: HashMap<String, DisplayData>,
    bitrate_store: u32,
    /// Upward probe multiplier (1.0 = no probe; the base ratio only).
    boost: f32,
    /// Consecutive clean samples since the last upward step.
    boost_good: u32,
    /// Capture idle ticks in the last reported second. A still screen keeps the
    /// capture loop idle, so its clean delay samples say nothing about the
    /// capacity a moving screen needs.
    last_idle_ticks: usize,
    /// Kilo-bits per second the last moving second actually delivered. A target
    /// above this spends the frame budget of a path that cannot carry it.
    last_motion_kbps: u32,
    /// The ratio most recently handed to the encoder, used to recover the base
    /// bitrate from the encoder's reported bitrate.
    last_ratio: f32,
    adjust_ratio_instant: Instant,
    abr_config: bool,
    first_reply_adjusts_ratio: bool, // false on Linux, where it can create vaapi twice
    content_tier_fps: u32, // default ceiling for viewers without an explicit one
    #[cfg(test)]
    test_now: Option<Instant>,
}

impl Default for VideoQoS {
    fn default() -> Self {
        let policy = qos_policy();
        VideoQoS {
            policy,
            quality_first: false,
            valve_steps: 0,
            input_activity: InputActivity::default(),
            cadence_short: 0,
            fps: FPS,
            ratio: policy.br_balanced,
            users: Default::default(),
            displays: Default::default(),
            bitrate_store: 0,
            boost: 1.0,
            boost_good: 0,
            last_idle_ticks: 0,
            last_motion_kbps: 0,
            last_ratio: BR_BEST,
            adjust_ratio_instant: Instant::now(),
            abr_config: true,
            first_reply_adjusts_ratio: !cfg!(target_os = "linux"),
            content_tier_fps: policy.tier_high_fps,
            #[cfg(test)]
            test_now: None,
        }
    }
}

// Clock; tests drive a virtual clock so timing is deterministic.
impl VideoQoS {
    pub(super) fn with_input_activity(mut self, activity: InputActivity) -> Self {
        self.input_activity = activity;
        self
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.test_now {
            return now;
        }
        Instant::now()
    }

    fn since(&self, instant: Instant) -> Duration {
        self.now().saturating_duration_since(instant)
    }

    #[cfg(test)]
    fn advance_ms(&mut self, ms: u64) {
        self.test_now = Some(self.now() + Duration::from_millis(ms));
    }
}

// Basic functionality
impl VideoQoS {
    // An uncapped stream is paced by capture events and the existing bounded
    // in-flight frame handoff. Network feedback must not turn it into a timer.
    pub fn quality_first() -> Self {
        Self {
            quality_first: true,
            ratio: BR_BEST,
            abr_config: false,
            ..Default::default()
        }
    }

    // Calculate seconds per frame based on current FPS
    pub fn spf(&self) -> Duration {
        if self.quality_first {
            return Duration::ZERO;
        }
        Duration::from_secs_f32(1. / (self.fps() as f32))
    }

    // Get current FPS within valid range
    pub fn fps(&self) -> u32 {
        let fps = self.fps;
        if fps >= self.policy.min_fps && fps <= self.policy.max_fps {
            fps
        } else {
            FPS
        }
    }

    // Keep the measured bitrate and the ratio applied to that same encoder together.
    pub fn report_encoder_bitrate(&mut self, bitrate: u32, applied_ratio: f32) {
        self.bitrate_store = bitrate;
        self.last_ratio = applied_ratio;
    }

    #[cfg(test)]
    fn store_bitrate(&mut self, bitrate: u32) {
        let applied = self.ratio();
        self.report_encoder_bitrate(bitrate, applied);
    }

    // Get stored bitrate
    pub fn bitrate(&self) -> u32 {
        self.bitrate_store
    }

    /// The ratio the last moving second actually delivered, with a little headroom.
    /// The encoder's reported bitrate and the ratio applied to it recover its base
    /// rate; a path that delivered far less than its target cannot carry a higher
    /// target for motion without making the picture slower.
    fn delivered_ratio(&self) -> Option<f32> {
        if self.last_motion_kbps == 0 || self.bitrate_store == 0 || self.last_ratio <= 0.0 {
            return None;
        }
        let base = self.bitrate_store as f32 / self.last_ratio;
        if base <= 0.0 {
            return None;
        }
        Some(((self.last_motion_kbps as f32 * CAPACITY_HEADROOM) / base).max(BR_SPEED))
    }

    // Get current bitrate ratio with bounds checking
    pub fn ratio(&mut self) -> f32 {
        if self.quality_first {
            let explicit = self.explicit_quality();
            let base = explicit.map_or(BR_BEST, |quality| quality.ratio().max(BR_BEST));
            // The upward probe runs for the default quality and for explicit Best on
            // a real encoder (the reported bitrate is what makes the ceiling
            // meaningful). A lower or custom setting is never overridden, and the
            // policy stays deterministic until the first encoder exists.
            let probe_allowed = explicit.is_none_or(|quality| quality == Quality::Best);
            let probe = if probe_allowed && self.bitrate_store > 0 {
                self.boost
            } else {
                1.0
            };
            let valve = VALVE_FACTOR.powi(self.valve_steps as i32);
            let ceiling = self.adaptive_ceiling();
            let ratio = (base * valve * probe)
                .max(self.policy.br_speed)
                .min(ceiling);
            let ratio = self.qf_latency_cap().map_or(ratio, |cap| ratio.min(cap));
            let ratio = self.delivered_ratio().map_or(ratio, |cap| ratio.min(cap));
            return ratio;
        }
        if self.ratio < BR_MIN_HIGH_RESOLUTION || self.ratio > BR_MAX {
            self.ratio = self.policy.br_balanced;
        }
        self.ratio
    }

    /// The ratio the upward probe may reach, expressed against the encoder's base
    /// bitrate. Before the first encoder reports its bitrate the absolute probe cap
    /// applies; afterwards the ceiling is the smaller of that cap and the absolute
    /// bitrate ceiling for desktop content.
    fn adaptive_ceiling(&self) -> f32 {
        if self.bitrate_store == 0 || self.last_ratio <= 0.0 {
            return BOOST_MAX;
        }
        let base_bitrate = self.bitrate_store as f32 / self.last_ratio;
        if base_bitrate <= 0.0 {
            return BOOST_MAX;
        }
        let ceiling = BOOST_CEILING_MIN_KBPS.max(base_bitrate * BOOST_CEILING_BASE_MULTIPLE);
        (ceiling / base_bitrate).max(BR_BEST)
    }

    // Check if any user is in recording mode
    pub fn record(&self) -> bool {
        self.users.iter().any(|u| u.1.record)
    }

    pub fn set_support_changing_quality(&mut self, video_service_name: &str, support: bool) {
        if let Some(display) = self.displays.get_mut(video_service_name) {
            display.support_changing_quality = support;
        }
    }

    // Check if variable bitrate encoding is supported and enabled
    pub fn in_vbr_state(&self) -> bool {
        !self.quality_first
            && self.abr_config
            && self.displays.iter().all(|e| e.1.support_changing_quality)
    }
}

// User session management
impl VideoQoS {
    // Initialize new user session
    pub fn on_connection_open(&mut self, id: i32) {
        let user = UserData {
            joined_at: Some(self.now()),
            ..Default::default()
        };
        self.users.insert(id, user);
        self.abr_config = Config::get_option("enable-abr") != "N";
    }

    // Clean up user session
    pub fn on_connection_close(&mut self, id: i32) {
        self.users.remove(&id);
        if self.users.is_empty() {
            let reset = if self.quality_first {
                Self::quality_first()
            } else {
                Self::default()
            };
            *self.input_activity.0.lock().unwrap() = None;
            *self = reset.with_input_activity(self.input_activity.clone());
            return;
        }
        // The stream follows the remaining viewers at once; a departed viewer's
        // start-up guard left with its entry.
        self.adjust_fps();
    }

    pub fn user_custom_fps(&mut self, id: i32, fps: u32) {
        if self.quality_first {
            return;
        }
        if fps < self.policy.min_fps || fps > self.policy.max_fps {
            return;
        }
        if let Some(user) = self.users.get_mut(&id) {
            user.custom_fps = Some(fps);
        }
    }

    pub fn user_auto_adjust_fps(&mut self, id: i32, fps: u32) {
        if self.quality_first {
            return;
        }
        if fps < self.policy.min_fps || fps > self.policy.max_fps {
            return;
        }
        if let Some(user) = self.users.get_mut(&id) {
            user.auto_adjust_fps = Some(fps);
        }
    }

    pub fn user_image_quality(&mut self, id: i32, image_quality: i32) {
        let convert_quality = |q: i32| -> Quality {
            if q == ImageQuality::Balanced.value() {
                Quality::Balanced
            } else if q == ImageQuality::Low.value() {
                Quality::Low
            } else if q == ImageQuality::Best.value() {
                Quality::Best
            } else {
                let b = ((q >> 8 & 0xFFF) * 2) as f32 / 100.0;
                Quality::Custom(b.clamp(BR_MIN, BR_MAX))
            }
        };

        let quality = Some((hbb_common::get_time(), convert_quality(image_quality)));
        if let Some(user) = self.users.get_mut(&id) {
            user.quality = quality;
            // update ratio directly
            self.ratio = self.latest_quality().ratio();
        }
    }

    pub fn user_record(&mut self, id: i32, v: bool) {
        if let Some(user) = self.users.get_mut(&id) {
            user.record = v;
        }
    }

    fn valve_step_down(&mut self, why: &str) {
        self.valve_steps = (self.valve_steps + 1).min(VALVE_MAX_STEPS);
        // The probe must not fight the valve: a confirmed congestion event returns the
        // ratio to the base, then the valve's own reduction applies on top.
        self.boost = 1.0;
        self.boost_good = 0;
        log::info!("quality valve step {} ({why})", self.valve_steps);
    }

    /// 是否处于交互窗口内（最近 300 ms 有输入）。
    pub fn input_active(&self) -> bool {
        self.input_activity.active()
    }

    /// 每秒汇报交付节奏：sends 为当秒发送帧数，idle_ticks 为当秒采集空转
    /// （WouldBlock）次数。sends 在 (0, FLOOR_FPS) 且 idle_ticks == 0 说明屏幕
    /// 在变化、循环却整秒满负荷（编码/管线饱和），帧率正在跌穿保底——连续
    /// CADENCE_CONFIRM 秒确认后降阀门。静止内容（idle_ticks > 0）不算违规。
    pub fn qf_report_cadence(&mut self, sends: usize, idle_ticks: usize, sent_bytes: usize) {
        if !self.quality_first {
            return;
        }
        self.last_idle_ticks = idle_ticks;
        if idle_ticks == 0 && sends > 0 {
            self.last_motion_kbps =
                (sent_bytes.saturating_mul(8) / 1000).min(u32::MAX as usize) as u32;
        }
        if sends > 0 && sends < self.policy.floor_fps && idle_ticks == 0 {
            self.cadence_short = self.cadence_short.saturating_add(1);
            if self.cadence_short >= CADENCE_CONFIRM {
                self.cadence_short = 0;
                self.valve_step_down("delivery below the frame floor");
            }
        } else {
            self.cadence_short = 0;
        }
    }

    // quality_first 的延迟证据：超额（相对各自基线）连续确认才降档，孤立尖峰
    // 不触发；秒级绝对延迟另由 latency_guard 保护，避免积压被学成健康基线。
    // 恢复需要全部观看者连续干净，任何一人仍在超额就不回升。
    fn qf_delay_evidence(&mut self, id: i32, delay: u32) {
        let now = self.now();
        let Some(user) = self.users.get_mut(&id) else {
            return;
        };
        user.delay.rtt_calculator.update(delay);
        let excess =
            delay.saturating_sub(user.delay.rtt_calculator.get_rtt().unwrap_or(delay));
        user.resource_feedback.observe(
            now, excess, user.delay.rtt_calculator.get_rtt().unwrap_or(delay),
        );
        user.guard_severe_delay(now, delay, excess);
        if excess >= VALVE_BAD_EXCESS_MS {
            user.delay.consecutive_bad_samples =
                (user.delay.consecutive_bad_samples + 1).min(VALVE_BAD_CONFIRM);
            user.delay.good_samples = 0;
            let confirmed = user.delay.consecutive_bad_samples >= VALVE_BAD_CONFIRM;
            if confirmed {
                user.delay.consecutive_bad_samples = 0;
            }
            drop(user);
            // Queueing started: return the probe to the base at once, then let the
            // confirmed-sample valve reduce the base if the excess persists.
            self.boost = 1.0;
            self.boost_good = 0;
            if confirmed {
                self.valve_step_down(&format!("excess {excess} ms"));
            }
            return;
        }
        user.delay.consecutive_bad_samples = 0;
        if excess < DELAY_THRESHOLD_150MS {
            user.delay.good_samples = (user.delay.good_samples + 1).min(VALVE_GOOD_RECOVERY);
        }
        drop(user);
        if self.valve_steps > 0
            && self
                .users
                .values()
                .all(|u| u.delay.good_samples >= VALVE_GOOD_RECOVERY)
        {
            self.valve_steps -= 1;
            for u in self.users.values_mut() {
                u.delay.good_samples = 0;
            }
            log::info!("quality valve recovered to step {}", self.valve_steps);
        }
        // Upward probe: a clean path earns one step per BOOST_GOOD_SAMPLES samples,
        // up to the bitrate ceiling. It runs for the default quality and for an
        // explicit Best — "Best" asks for the best picture, so a link with spare
        // capacity should spend it rather than pin the ratio at BR_BEST. A lower or
        // custom choice is a real cap and is never probed. Only clean samples count:
        // an existing queue must not be mistaken for headroom. Any larger excess
        // resets the probe, and the delivery receipts below still bound the rate
        // that a path can actually carry.
        //
        // A still screen must not earn steps either: its refresh frames are tiny,
        // so a clean delay proves nothing about the capacity that motion needs.
        // The probe is evidence about spare capacity for a changing picture, and a
        // static repair that climbed on it would spend the motion frame budget.
        let probe_allowed = self
            .explicit_quality()
            .is_none_or(|quality| quality == Quality::Best);
        if self.valve_steps == 0
            && self.bitrate_store > 0
            && probe_allowed
            && self.last_idle_ticks == 0
            && excess < BOOST_CLEAN_EXCESS_MS
        {
            self.boost_good = self.boost_good.saturating_add(1);
            if self.boost_good >= BOOST_GOOD_SAMPLES {
                self.boost_good = 0;
                let next = (self.boost * BOOST_STEP).min(BOOST_MAX);
                if next > self.boost {
                    self.boost = next;
                    log::info!("quality boost stepped up to {:.2}", self.boost);
                }
            }
        } else {
            self.boost_good = 0;
        }
    }

    pub fn user_network_delay(&mut self, id: i32, delay: u32) {
        if self.quality_first {
            self.qf_delay_evidence(id, delay);
            return;
        }
        let target_ratio = self.latest_quality().ratio();
        // Fewer frames only save bytes with encoders that size frames for a fixed rate;
        // bitrate-targeted encoders keep the bitrate, so the bitrate has to come down first.
        let bitrate_first = self.can_reduce_bitrate();

        // For bad network, small fps means quick reaction and high quality
        let (min_fps, normal_fps) = if target_ratio >= BR_BEST {
            (8, 16)
        } else if target_ratio >= self.policy.br_balanced {
            (10, 20)
        } else {
            (12, 24)
        };

        // Calculate minimum acceptable delay-fps product
        let dividend_ms = DELAY_THRESHOLD_150MS * min_fps;

        let mut adjust_ratio = false;
        let mut reduce_bitrate = false;
        // The cap is read before the mutable borrow of the user entry.
        let user_cap = self
            .users
            .get(&id)
            .map(|u| self.user_fps_cap(u))
            .unwrap_or(FPS);
        if let Some(user) = self.users.get_mut(&id) {
            let delay = delay.max(10);
            // The reply closes the outstanding probe, braked or not.
            user.delay.stall_ticks = 0;
            let braked = user.delay.stall_reference_fps.take().is_some();
            let old_avg_delay = user.delay.avg_delay();
            if !braked {
                user.delay.rtt_calculator.update(delay);
            }
            user.delay.add_delay(delay);
            let mut avg_delay = user.delay.avg_delay();
            avg_delay = avg_delay.max(10);
            // Each viewer adapts from its own target, starts at INIT_FPS and is capped
            // by its own limit.  The stream follows the slowest viewer in adjust_fps;
            // neither that minimum nor another viewer's limit feeds back into it.
            let current_fps = user.delay.fps.unwrap_or(INIT_FPS.min(user_cap));
            let mut fps = current_fps;

            // Adaptive FPS adjustment based on network delay:
            if avg_delay < 50 {
                user.delay.quick_increase_fps_count += 1;
                let mut step = if fps < normal_fps { 1 } else { 0 };
                if user.delay.quick_increase_fps_count >= 3 {
                    // After 3 consecutive good samples, increase more aggressively
                    user.delay.quick_increase_fps_count = 0;
                    step = 5;
                }
                fps = min_fps.max(fps + step);
            } else if avg_delay < 100 {
                let step = if avg_delay < old_avg_delay {
                    if fps < normal_fps {
                        1
                    } else {
                        0
                    }
                } else {
                    0
                };
                fps = min_fps.max(fps + step);
            } else if avg_delay < DELAY_THRESHOLD_150MS {
                fps = min_fps.max(fps);
            } else {
                let devide_fps = ((fps as f32) / (avg_delay as f32 / DELAY_THRESHOLD_150MS as f32))
                    .ceil() as u32;
                if avg_delay < 200 {
                    fps = min_fps.max(devide_fps);
                } else if avg_delay < 300 {
                    fps = min_fps.min(devide_fps);
                } else if avg_delay < 600 {
                    fps = dividend_ms / avg_delay;
                } else {
                    fps = (dividend_ms / avg_delay).min(devide_fps);
                }
            }

            if avg_delay < DELAY_THRESHOLD_150MS {
                user.delay.increase_fps_count += 1;
            } else {
                user.delay.increase_fps_count = 0;
            }
            if user.delay.increase_fps_count >= 3 {
                // After 3 stable samples, try increasing FPS
                user.delay.increase_fps_count = 0;
                fps += 1;
            }

            // Reset quick increase counter if network condition worsens
            if avg_delay > 50 {
                user.delay.quick_increase_fps_count = 0;
            }

            if bitrate_first {
                // While the bitrate can still come down, the frame rate keeps its floor.
                fps = fps.max(min_fps);
            }
            fps = fps.max(MIN_AUTO_FPS.min(user_cap));
            fps = user
                .delay
                .limit_fps_change(current_fps, fps, delay, bitrate_first, braked);
            fps = user
                .delay
                .accelerate_startup(current_fps, fps, user_cap, delay, braked);
            reduce_bitrate = bitrate_first
                && user.delay.needs_bitrate_reduction()
                && user.delay.replies_after_bitrate_reduction.is_none();
            fps = fps.clamp(self.policy.min_fps, user_cap);
            // first network delay message
            adjust_ratio = user.delay.fps.is_none();
            user.delay.fps = Some(fps);
            let base = user.delay.rtt_calculator.get_rtt().unwrap_or_default();
            log::trace!(
                "qos_trace t={} id={id} delay={delay} base={base} excess={} avg={avg_delay} bad={} good={} braked={braked} fps={fps} ratio={:.3} reduce_bitrate={reduce_bitrate}",
                hbb_common::get_time(),
                delay.saturating_sub(base),
                user.delay.consecutive_bad_samples,
                user.delay.good_samples,
                self.ratio,
            );
        }
        self.adjust_fps();
        // A viewer's first reply is one more trigger of the periodic adjustment and
        // keeps its cooldown: a viewer joining right after a cut must not spend the
        // other viewers' evidence a second time.
        if adjust_ratio
            && self.first_reply_adjusts_ratio
            && self.since(self.adjust_ratio_instant).as_secs() >= ADJUST_RATIO_INTERVAL as u64
        {
            self.adjust_ratio(false);
        }
        if reduce_bitrate
            && self.since(self.adjust_ratio_instant).as_secs() >= ADJUST_RATIO_INTERVAL as u64
        {
            self.adjust_ratio(false);
        }
    }

    pub fn user_delay_response_elapsed(&mut self, id: i32, elapsed: u128) {
        if self.quality_first {
            self.qf_guard_stall(id, elapsed);
            if let Some(user) = self.users.get_mut(&id) {
                let baseline = user.delay.rtt_calculator.get_rtt().unwrap_or(150) as u128;
                if elapsed > baseline + 40 {
                    user.resource_feedback.stalled();
                }
            }
            // A probe outstanding this long means the queue cannot drain at
            // all: emergency step, straight to the valve floor.
            if elapsed >= VALVE_STALL_ENGAGE_MS && self.valve_steps < VALVE_MAX_STEPS {
                self.valve_steps = VALVE_MAX_STEPS;
                log::info!(
                    "quality valve emergency: probe outstanding {elapsed} ms, ratio floor"
                );
            }
            return;
        }
        if elapsed <= 2000 {
            return;
        }
        // The tier-aware cap is read before the mutable borrow of the user entry.
        let user_cap = self
            .users
            .get(&id)
            .map(|u| self.user_fps_cap(u))
            .unwrap_or(FPS);
        let Some(user) = self.users.get_mut(&id) else {
            return;
        };
        user.delay.stall_ticks = user.delay.stall_ticks.saturating_add(1);
        user.delay.add_delay(elapsed as u32);
        // Halve for every second the probe stays out beyond the first: two seconds
        // halve, three quarter, and so on down to the floor.
        let reference = match user.delay.stall_reference_fps {
            Some(reference) => reference,
            None => {
                let reference = user.delay.fps.unwrap_or(INIT_FPS.min(user_cap));
                user.delay.stall_reference_fps = Some(reference);
                user.delay.on_reduction(reference);
                reference
            }
        };
        let divisor = 1u32 << ((elapsed / 1000) as u32).saturating_sub(1).min(5);
        // The floor is a floor, not a lift: a target already below it stays.
        let current = user.delay.fps.unwrap_or(reference);
        let fps = (reference / divisor)
            .clamp(MIN_AUTO_FPS.min(user_cap), user_cap)
            .min(current);
        user.delay.fps = Some(fps);
        log::trace!(
            "qos_trace t={} id={id} timeout={elapsed} fps={fps}",
            hbb_common::get_time()
        );
        self.adjust_fps();
    }
}

// Common adjust functions
impl VideoQoS {
    pub fn new_display(&mut self, video_service_name: String) {
        self.displays
            .insert(video_service_name, DisplayData::default());
    }

    pub fn remove_display(&mut self, video_service_name: &str) {
        self.displays.remove(video_service_name);
    }

    pub fn update_display_data(&mut self, video_service_name: &str, send_counter: usize) {
        if let Some(display) = self.displays.get_mut(video_service_name) {
            display.send_counter += send_counter;
        }
        self.adjust_fps();
        let abr_enabled = self.in_vbr_state();
        if abr_enabled {
            if self.since(self.adjust_ratio_instant).as_secs() >= ADJUST_RATIO_INTERVAL as u64 {
                let dynamic_screen = self
                    .displays
                    .iter()
                    .any(|d| d.1.send_counter >= ADJUST_RATIO_INTERVAL * DYNAMIC_SCREEN_THRESHOLD);
                self.adjust_ratio(dynamic_screen);
            }
        } else {
            self.ratio = self.latest_quality().ratio();
        }
    }

    #[inline]
    fn highest_fps(&self) -> u32 {
        self.users
            .values()
            .map(|u| self.user_fps_cap(u))
            .min()
            .unwrap_or(FPS)
            .clamp(self.policy.min_fps, self.policy.max_fps)
    }

    // The frame rate ceiling this viewer's target may grow to: their explicit
    // custom / auto-adjust limit, or the content-driven tier when they set none.
    // An explicit request always wins; the tier only replaces the built-in
    // default, so it can neither cap a viewer that asked for more nor lift one
    // that asked for less.
    fn user_fps_cap(&self, user: &UserData) -> u32 {
        let mut fps = user.custom_fps.unwrap_or(self.content_tier_fps);
        if let Some(auto_adjust_fps) = user.auto_adjust_fps {
            if fps == 0 || auto_adjust_fps < fps {
                fps = auto_adjust_fps;
            }
        }
        fps.clamp(self.policy.min_fps, self.policy.max_fps)
    }

    // Get latest quality settings from all users
    pub fn latest_quality(&self) -> Quality {
        self.users
            .iter()
            .map(|(_, u)| u.quality)
            .filter(|q| *q != None)
            .max_by(|a, b| a.unwrap_or_default().0.cmp(&b.unwrap_or_default().0))
            .flatten()
            .unwrap_or((
                0,
                if self.quality_first {
                    Quality::Best
                } else {
                    Quality::Balanced
                },
            ))
            .1
    }

    /// The quality a viewer actually chose, if any. The [`Self::latest_quality`]
    /// fallback is a policy default, not a choice; the upward probe must only act
    /// on the default so an explicit setting is never overridden.
    fn explicit_quality(&self) -> Option<Quality> {
        self.users
            .values()
            .filter_map(|user| user.quality)
            .max_by_key(|(time, _)| *time)
            .map(|(_, quality)| quality)
    }

    // Lowest ratio the latest quality allows: keeps about 1Mbps at high resolutions.
    fn min_ratio(&self) -> f32 {
        let current_bitrate = self.bitrate();
        let ratio_1mbps = if current_bitrate > 0 {
            Some((self.ratio * 1000.0 / current_bitrate as f32).max(BR_MIN_HIGH_RESOLUTION))
        } else {
            None
        };
        match self.latest_quality() {
            Quality::Best => {
                let mut min = BR_BEST / 2.5;
                if let Some(ratio_1mbps) = ratio_1mbps {
                    if min > ratio_1mbps {
                        min = ratio_1mbps;
                    }
                }
                min.max(BR_MIN)
            }
            Quality::Balanced => {
                let mut min = (self.policy.br_balanced / 2.0).min(0.4);
                if let Some(ratio_1mbps) = ratio_1mbps {
                    if min > ratio_1mbps {
                        min = ratio_1mbps;
                    }
                }
                min.max(BR_MIN_HIGH_RESOLUTION)
            }
            Quality::Low | Quality::Custom(_) => BR_MIN_HIGH_RESOLUTION,
        }
    }

    // Whether congestion can still be answered with a lower bitrate.  Within two
    // percent of the floor another step is not worth waiting a cooldown for.
    fn can_reduce_bitrate(&self) -> bool {
        self.in_vbr_state() && !self.displays.is_empty() && self.ratio > self.min_ratio() * 1.02
    }

    // Every ratio adjustment starts a new window for the dynamic screen counters.
    fn reset_send_counters(&mut self) {
        self.displays.values_mut().for_each(|d| d.send_counter = 0);
    }

    // Adjust quality ratio based on network delay and screen changes
    fn adjust_ratio(&mut self, dynamic_screen: bool) {
        if !self.in_vbr_state() {
            return;
        }
        // Get maximum delay from all users
        let max_delay = self.users.iter().map(|u| u.1.delay.avg_delay()).max();
        let Some(max_delay) = max_delay else {
            return;
        };
        // Each viewer judges its own delay; the stream takes the most conservative
        // step any viewer asks for.
        let reduction = self
            .users
            .values()
            .filter_map(|u| u.delay.ratio_reduction())
            .reduce(f32::min);
        if reduction.is_none() && max_delay >= DELAY_THRESHOLD_150MS {
            // Elevated but unconfirmed: no change, and no cooldown either, so a
            // confirmation on the next reply is acted on at once.
            self.reset_send_counters();
            return;
        }

        let target_ratio = self.latest_quality().ratio();
        let current_ratio = self.ratio;
        let current_bitrate = self.bitrate();

        // Calculate ratio for adding 150kbps bandwidth
        let ratio_add_150kbps = if current_bitrate > 0 {
            Some((current_bitrate + 150) as f32 * current_ratio / current_bitrate as f32)
        } else {
            None
        };

        let min = self.min_ratio();
        let max = target_ratio * MAX_BR_MULTIPLE;

        let mut v = current_ratio;

        // Three bad replies in a row confirm congestion; with a bitrate-targeted
        // encoder the bitrate is then the only thing that drains the queue, so it
        // comes down hard.  Increases need every viewer below the threshold.
        if let Some(factor) = reduction {
            v = current_ratio * factor;
        } else if max_delay < 50 {
            if dynamic_screen {
                v = current_ratio * 1.15;
            }
        } else if max_delay < 100 {
            if dynamic_screen {
                v = current_ratio * 1.1;
            }
        } else if dynamic_screen {
            v = current_ratio * 1.05;
        }

        // Limit quality increase rate for better stability
        if let Some(ratio_add_150kbps) = ratio_add_150kbps {
            if v > ratio_add_150kbps
                && ratio_add_150kbps > current_ratio
                && current_ratio >= self.policy.br_speed
            {
                v = ratio_add_150kbps;
            }
        }

        if reduction.is_some() {
            for user in self.users.values_mut() {
                if user.delay.needs_bitrate_reduction()
                    && user.delay.replies_after_bitrate_reduction.is_none()
                {
                    // One outstanding probe may have started before the bitrate change.
                    user.delay.replies_after_bitrate_reduction =
                        Some(if v.clamp(min, max) < current_ratio {
                            0
                        } else {
                            2
                        });
                }
            }
        }
        self.ratio = v.clamp(min, max);
        self.reset_send_counters();
        self.adjust_ratio_instant = self.now();
    }

    // Adjust fps based on network delay and user response time
    fn adjust_fps(&mut self) {
        if self.quality_first {
            return;
        }
        let highest_fps = self.highest_fps();
        // Get minimum fps from all users
        let mut fps = self
            .users
            .iter()
            .map(|u| u.1.delay.fps.unwrap_or(INIT_FPS))
            .min()
            .unwrap_or(INIT_FPS);

        // Every viewer inside its first second keeps the stream at INIT_FPS to
        // ensure stability; each viewer carries its own start-up clock.
        if self.users.values().any(|u| {
            u.joined_at
                .is_some_and(|joined| self.since(joined).as_secs() < 1)
        }) {
            fps = fps.min(INIT_FPS);
        }

        // Ensure fps stays within valid range
        self.fps = fps.clamp(self.policy.min_fps, highest_fps);
    }
}

#[derive(Default, Debug, Clone)]
struct RttCalculator {
    baseline: Option<u32>,
    samples: VecDeque<u32>,
}

impl RttCalculator {
    const WINDOW_SAMPLES: usize = 20;
    const MAX_INCREASE_MS: u32 = 50;

    pub fn update(&mut self, delay: u32) {
        if self.samples.len() >= Self::WINDOW_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(delay);
        let baseline = self.baseline.unwrap_or(delay).min(delay);
        self.baseline = Some(baseline);

        if self.samples.len() < Self::WINDOW_SAMPLES {
            return;
        }
        let half = Self::WINDOW_SAMPLES / 2;
        let older_min = self.samples.iter().take(half).min().copied();
        let recent_min = self.samples.iter().skip(half).min().copied();
        let (Some(older_min), Some(recent_min)) = (older_min, recent_min) else {
            return;
        };
        // A rising floor can be a growing queue. Allow 10 ms of probe granularity,
        // but wait for it to settle before forgetting the old baseline.
        if recent_min > older_min.saturating_add(10) {
            return;
        }
        let rise = older_min.min(recent_min).saturating_sub(baseline);
        if rise > 0 {
            self.baseline = Some(baseline + (rise / 2).clamp(1, Self::MAX_INCREASE_MS));
        }
    }

    pub fn get_rtt(&self) -> Option<u32> {
        self.baseline
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stable_qos() -> VideoQoS {
        let mut qos = VideoQoS::default();
        qos.advance_ms(2000);
        qos.users.insert(1, UserData::default());
        // Pump the viewer to the default cap (the high tier): the steady state
        // every scenario below starts from.
        for _ in 0..40 {
            qos.user_network_delay(1, 10);
        }
        assert_eq!(qos.fps(), FPS_TIER_HIGH);
        qos
    }

    #[test]
    fn isolated_delay_spike_does_not_lower_fps() {
        let mut qos = stable_qos();
        for delay in [800, 10, 10, 10] {
            qos.user_network_delay(1, delay);
            assert_eq!(qos.fps(), FPS_TIER_HIGH);
        }
    }

    #[test]
    fn occasional_spikes_do_not_accumulate_congestion() {
        let mut qos = stable_qos();
        for delay in [800, 10, 10].repeat(20) {
            qos.user_network_delay(1, delay);
            assert_eq!(qos.fps(), FPS_TIER_HIGH);
        }
    }

    #[test]
    fn sustained_delay_reduces_fps_gradually() {
        let mut qos = stable_qos();
        // From the 60 cap: three bad replies confirm a cut, the reduction
        // clears the counter, so every third reply cuts a fifth again.
        for expected_fps in [240, 240, 192, 192, 192, 154] {
            qos.user_network_delay(1, 800);
            assert_eq!(qos.fps(), expected_fps);
        }
    }

    #[test]
    fn delay_history_keeps_two_samples() {
        let mut delay = UserDelay::default();
        for sample in [1, 2, 3] {
            delay.add_delay(sample);
        }
        assert_eq!(delay.delay_history.len(), HISTORY_DELAY_LEN);
    }

    #[test]
    fn response_timeout_halves_fps_for_each_second_outstanding() {
        let mut qos = stable_qos();
        for (elapsed, expected) in [(2001, 120), (3001, 60), (4001, 30), (5001, 15), (6001, 7)] {
            qos.user_delay_response_elapsed(1, elapsed);
            assert_eq!(qos.fps(), expected, "{elapsed} ms outstanding");
        }
    }

    #[test]
    fn severe_delay_does_not_wait_for_another_reply() {
        let mut qos = stable_qos();
        qos.user_network_delay(1, 1200);
        assert_eq!(qos.fps(), 120);
    }

    #[test]
    fn response_timeout_recovers_in_two_good_replies() {
        let mut qos = stable_qos();
        qos.user_delay_response_elapsed(1, 3000);
        assert_eq!(qos.fps(), 60);
        qos.user_network_delay(1, 3200);
        assert_eq!(
            qos.fps(),
            60,
            "the late reply belongs to the stall that was braked"
        );
        qos.user_delay_response_elapsed(1, 0);
        qos.user_network_delay(1, 10);
        assert_eq!(
            qos.fps(),
            66,
            "one good reply must not restore the full frame rate"
        );
        qos.user_network_delay(1, 10);
        assert_eq!(
            qos.fps(),
            FPS_TIER_HIGH,
            "the second good reply restores the frame rate"
        );
        qos.user_network_delay(1, 10);
        assert_eq!(qos.fps(), FPS_TIER_HIGH, "the third keeps the restored frame rate");
    }

    #[test]
    fn restore_aims_lower_after_a_restore_that_congested() {
        let mut qos = stable_qos();
        for _ in 0..2 {
            qos.user_network_delay(1, 1200);
        }
        assert_eq!(qos.fps(), 60);
        qos.user_network_delay(1, 10);
        qos.user_network_delay(1, 10);
        assert_eq!(qos.fps(), FPS_TIER_HIGH);
        // The restored level congests at once, so the next restore aims lower.
        for _ in 0..3 {
            qos.user_network_delay(1, 400);
        }
        assert!(qos.fps() < FPS_TIER_HIGH);
        qos.user_network_delay(1, 10);
        qos.user_network_delay(1, 10);
        assert!(
            qos.fps() < FPS_TIER_HIGH,
            "no return to the level that failed: {}",
            qos.fps()
        );
        qos.user_network_delay(1, 10);
        assert_eq!(qos.fps(), FPS_TIER_HIGH, "ordinary recovery can still reach the cap");
    }

    #[test]
    fn custom_fps_limit_applies_during_delay_spike() {
        let mut qos = stable_qos();
        qos.user_custom_fps(1, 12);
        qos.user_network_delay(1, 800);
        assert_eq!(qos.fps(), 12);
    }

    mod adaptation;
    mod baseline;
    mod invariants;
    mod jitter;
    mod recovery;
    mod robustness;
    mod sim;
    mod smoke;
    mod startup;
    mod tier;
    mod quality_first;
}

#[cfg(test)]
mod qos_policy_tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("neardesk-qos-policy-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(QOS_COMPOSITION_FILE)
    }

    #[test]
    fn the_defaults_are_the_constants_they_replaced() {
        // Landing a policy struct must not change one number. If this fails, composition changed a
        // session's behaviour, which is the one thing it must never do by default.
        let policy = QosPolicy::default();
        assert_eq!(policy.min_fps, MIN_FPS);
        assert_eq!(policy.max_fps, MAX_FPS);
        assert_eq!(policy.floor_fps, FLOOR_FPS);
        assert_eq!(policy.tier_high_fps, FPS_TIER_HIGH);
        assert_eq!(policy.br_balanced, BR_BALANCED);
        assert_eq!(policy.br_speed, BR_SPEED);
    }

    #[test]
    fn no_file_means_the_built_in_policy() {
        let missing = std::env::temp_dir().join("neardesk-qos-policy-absent").join(QOS_COMPOSITION_FILE);
        assert_eq!(policy_from(missing), QosPolicy::default());
    }

    #[test]
    fn a_file_overrides_only_what_it_names() {
        let path = scratch("partial");
        std::fs::write(&path, r#"{"version":1,"floor_fps":6}"#).unwrap();
        let policy = policy_from(path);
        assert_eq!(policy.floor_fps, 6, "the named knob moved");
        assert_eq!(policy.min_fps, MIN_FPS, "and nothing else did");
        assert_eq!(policy.tier_high_fps, FPS_TIER_HIGH);
    }

    #[test]
    fn the_priority_stack_is_not_expressible() {
        // The thing a composition file must *not* be able to say. There is no field for the priority
        // stack, so a file naming it is refused as unknown — visibly, in the parse — rather than
        // accepted and quietly ignored.
        let path = scratch("priority");
        std::fs::write(
            &path,
            r#"{"version":1,"quality_first":true,"floor_fps":6}"#,
        )
        .unwrap();
        let policy = policy_from(path);
        assert_eq!(
            policy,
            QosPolicy::default(),
            "a file that tries to state the priority stack is refused whole, not partly applied"
        );
    }

    #[test]
    fn a_file_that_contradicts_itself_falls_back_whole() {
        let path = scratch("contradiction");
        std::fs::write(&path, r#"{"version":1,"min_fps":240,"max_fps":10}"#).unwrap();
        assert_eq!(policy_from(path), QosPolicy::default());
    }

    #[test]
    fn a_future_format_version_is_refused_rather_than_misread() {
        let path = scratch("future");
        std::fs::write(&path, r#"{"version":99,"floor_fps":6}"#).unwrap();
        assert_eq!(policy_from(path), QosPolicy::default());
    }
}
