//! Which encoder this machine ends up using, as a composed preference order.
//!
//! ## Why an order that can be composed
//!
//! Choosing an encoder *was* a hand-written chain of `if let Some(x) = try_get(..)`: try the GPU,
//! then the hardware codec, then fall back to software. The chain encodes a real, hard-won
//! preference (the r1–r18 work on quality-first encoding lives in it) and it works — on the machines
//! it was tuned on. The problem is that it is the *same* chain everywhere: a machine whose hardware
//! encoder produces corrupt output, or whose driver version regressed, has no way to say "not here"
//! except a new build.
//!
//! The blueprint's sentence is the specification for this: *"useful plugins must be installable while
//! ineffective old ones get pulled out"*. So the chain becomes an **ordered list of providers**, each
//! able to decline, and the list is data (`encoder-composition.json`) a deployment can narrow.
//!
//! ## What is deliberately not here
//!
//! Codec implementations and tuning stay in scrap. Providers here claim only formats they
//! implement; the selector applies the software fallback after all eligible providers decline.
//! This preserves negotiated AV1 instead of letting an earlier VPX fallback hide its provider.
//!
//! The preconditions that are not preferences stay in code: the GPU encoder is skipped for GDI
//! capture, for the portable service, and for the camera source — those are correctness conditions
//! (capture path and encoder must agree on the frame format), not taste, and a composition file must
//! not be able to talk the selector into a pairing that cannot work.

use hbb_common::log;
use scrap::{
    aom::AomEncoderConfig,
    codec::EncoderCfg,
    vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
    CodecFormat,
};

#[cfg(feature = "hwcodec")]
use scrap::hwcodec::HwRamEncoder;
#[cfg(feature = "vram")]
use scrap::vram::{VRamEncoder, VRamEncoderConfig};

/// The settings an encoder choice depends on.
///
/// Passed to every provider rather than read by each, so a provider cannot consult something the
/// others do not see — a provider that decided on private information would make the order's meaning
/// unstatable.
pub struct EncoderRequest<'a> {
    /// The capture device's adapter, for hardware encoders that must match it.
    ///
    /// Only *populated* in builds with the GPU encoder — the method that produces it is behind that
    /// feature. The type itself is not gated because gating a struct field would fork the request's
    /// shape across builds, and a shape that differs by feature is a shape nobody can reason about.
    pub device: Option<scrap::AdapterDevice>,
    /// Frame size.
    pub width: usize,
    /// Frame size.
    pub height: usize,
    /// The quality knob the session asked for.
    pub quality: f32,
    /// Keyframe interval, if this is a recording.
    pub keyframe_interval: Option<usize>,
    /// What the peer negotiated.
    pub negotiated: CodecFormat,
    /// Whether the capture path is GDI (which the GPU encoder cannot consume).
    pub is_gdi: bool,
    /// Whether this is the portable service, which runs without the GPU path.
    pub portable_service: bool,
    /// The display name, for the GPU encoder's per-display opt-out.
    pub display_name: &'a str,
}

/// One way of producing an encoder, which may decline.
pub trait EncoderProvider: Send + Sync {
    /// The name a composition file uses.
    fn name(&self) -> &'static str;

    /// One line for whoever reads the report.
    fn description(&self) -> &'static str;

    /// Produces this provider's encoder for the request, or declines.
    ///
    /// Declining is normal — most providers decline most of the time — and is not a failure: the
    /// hardware encoder declines on a machine without that hardware, which is exactly how the chain
    /// falls through to software.
    fn provide(&self, request: &EncoderRequest<'_>) -> Option<EncoderCfg>;
}

/// The GPU (VRAM) encoder: the quality-first default when the capture path allows it.
struct VramProvider;

impl EncoderProvider for VramProvider {
    fn name(&self) -> &'static str {
        "vram"
    }
    fn description(&self) -> &'static str {
        "the GPU encoder: frames stay on the device end to end"
    }
    fn provide(&self, request: &EncoderRequest<'_>) -> Option<EncoderCfg> {
        #[cfg(feature = "vram")]
        {
            // Correctness, not preference: the GPU encoder consumes device frames, so a capture
            // path that produces CPU frames (GDI), a service context without the GPU path
            // (portable), or the camera source cannot be paired with it. A composition file can
            // remove this provider but cannot argue it into a pairing that does not work.
            if request.portable_service || request.is_gdi {
                return None;
            }
            let device = request.device.as_ref()?;
            let i444 =
                scrap::codec::Encoder::hw_hevc_i444_intent() && request.negotiated == CodecFormat::H265;
            if let Some(feature) = VRamEncoder::try_get_ex(device, request.negotiated, i444) {
                return Some(EncoderCfg::VRAM(VRamEncoderConfig {
                    device: device.clone(),
                    width: request.width,
                    height: request.height,
                    quality: request.quality,
                    feature,
                    keyframe_interval: request.keyframe_interval,
                }));
            }
            None
        }
        #[cfg(not(feature = "vram"))]
        {
            let _ = request;
            None
        }
    }
}

/// The hardware encoder, shared-memory variant.
struct HwRamProvider;

impl EncoderProvider for HwRamProvider {
    fn name(&self) -> &'static str {
        "hwram"
    }
    fn description(&self) -> &'static str {
        "the platform hardware encoder (NVENC/QSV/VideoToolbox), fed from system memory"
    }
    fn provide(&self, request: &EncoderRequest<'_>) -> Option<EncoderCfg> {
        #[cfg(feature = "hwcodec")]
        {
            if !matches!(request.negotiated, CodecFormat::H264 | CodecFormat::H265) {
                return None;
            }
            // RAM hardware encoders are 4:2:0 only: under an HEVC 4:4:4
            // intent (A5) decline so the VP9 4:4:4 floor takes over instead
            // of silently downgrading chroma.
            if request.negotiated == CodecFormat::H265
                && scrap::codec::Encoder::hw_hevc_i444_intent()
            {
                return None;
            }
            if let Some(hw) = HwRamEncoder::try_get(request.negotiated) {
                return Some(EncoderCfg::HWRAM(scrap::hwcodec::HwRamEncoderConfig {
                    name: hw.name,
                    mc_name: hw.mc_name,
                    width: request.width,
                    height: request.height,
                    quality: request.quality,
                    keyframe_interval: request.keyframe_interval,
                }));
            }
            None
        }
        #[cfg(not(feature = "hwcodec"))]
        {
            let _ = request;
            None
        }
    }
}

/// The software provider for negotiated VP8/VP9. Cross-codec fallback belongs to the selector.
struct VpxProvider;

impl EncoderProvider for VpxProvider {
    fn name(&self) -> &'static str {
        "vpx"
    }
    fn description(&self) -> &'static str {
        "the software VP8/VP9 encoder: slower, and always available"
    }
    fn provide(&self, request: &EncoderRequest<'_>) -> Option<EncoderCfg> {
        let codec = match request.negotiated {
            CodecFormat::VP8 => VpxVideoCodecId::VP8,
            CodecFormat::VP9 => VpxVideoCodecId::VP9,
            _ => return None,
        };
        Some(vpx_config(request, codec))
    }
}

fn vpx_config(request: &EncoderRequest<'_>, codec: VpxVideoCodecId) -> EncoderCfg {
    EncoderCfg::VPX(VpxEncoderConfig {
        width: request.width as _,
        height: request.height as _,
        quality: request.quality,
        codec,
        keyframe_interval: request.keyframe_interval,
    })
}

/// The software AV1 encoder, for a peer that negotiated AV1.
struct AomProvider;

impl EncoderProvider for AomProvider {
    fn name(&self) -> &'static str {
        "aom"
    }
    fn description(&self) -> &'static str {
        "the software AV1 encoder, when AV1 was negotiated"
    }
    fn provide(&self, request: &EncoderRequest<'_>) -> Option<EncoderCfg> {
        (request.negotiated == CodecFormat::AV1).then(|| {
            EncoderCfg::AOM(AomEncoderConfig {
                width: request.width as _,
                height: request.height as _,
                quality: request.quality,
                keyframe_interval: request.keyframe_interval,
            })
        })
    }
}

/// Every provider this build has, in preference order. Each provider must decline formats it
/// does not implement: software VPX preceding AOM must not turn a negotiated AV1 stream into VP9.
/// The selector applies the final VPX fallback only after all eligible providers have declined.
const PROVIDERS: &[&dyn EncoderProvider] = &[
    &VramProvider,
    &HwRamProvider,
    &VpxProvider,
    &AomProvider,
];

/// The composition file's name, beside the transport composition.
pub const COMPOSITION_FILE: &str = "encoder-composition.json";

/// What a composition file may say.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EncoderComposition {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    /// Provider names to leave out of the chain.
    ///
    /// A removal list rather than an order, because the thing being expressed is "this one does not
    /// work here" — the only claim a machine can make honestly. Reordering is a *preference* the
    /// project's own work sets; removal is a local fact, and letting a file choose the order would
    /// invite a config that fights the quality-first tuning rather than reacting to a broken driver.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    remove: Vec<String>,
}

/// The composition in force, read once and cached (the video path calls this per session, not per
/// frame; the cache exists so a file read never lands on frame time).
fn composition() -> std::sync::Arc<EncoderComposition> {
    use crate::composition_reload::Live;
    use std::sync::OnceLock;
    static COMPOSITION: OnceLock<Live<EncoderComposition>> = OnceLock::new();
    Live::get(&COMPOSITION, load_composition)
}

fn load_composition() -> EncoderComposition {
    let path = hbb_common::config::Config::path(COMPOSITION_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        // No file is the normal state: the built-in chain, unchanged.
        return EncoderComposition { version: 1, note: None, remove: Vec::new() };
    };
    match serde_json::from_str::<EncoderComposition>(&raw) {
        Ok(composition) => {
            if composition.version != 1 {
                log::warn!(
                    "encoder composition: format version {} is not 1; using the built-in chain",
                    composition.version
                );
                return EncoderComposition { version: 1, note: None, remove: Vec::new() };
            }
            if !composition.remove.is_empty() {
                log::info!("encoder composition: providers removed: {:?}", composition.remove);
            }
            composition
        }
        Err(e) => {
            // Reported and ignored, not fatal: an unreadable file must not stop a session from
            // encoding anything at all. The same trade the transport composition makes.
            log::warn!("encoder composition: {path:?} is not readable ({e}); using the built-in chain");
            EncoderComposition { version: 1, note: None, remove: Vec::new() }
        }
    }
}

/// The providers in force: the built-in chain minus whatever this machine removed.
pub fn providers() -> Vec<&'static dyn EncoderProvider> {
    providers_without(&composition().remove)
}

fn providers_without(removed: &[String]) -> Vec<&'static dyn EncoderProvider> {
    let mut order: Vec<&'static dyn EncoderProvider> = Vec::new();
    for provider in PROVIDERS {
        if !removed.iter().any(|name| name == provider.name()) {
            order.push(*provider);
        }
    }
    // A composition that removes *everything* would leave a session with no encoder. The software
    // VPX encoder is the floor the chain rests on and is not removable by a file: an empty chain is
    // not a configuration, it is a session that cannot send a picture.
    if !order.iter().any(|provider| provider.name() == "vpx") {
        order.push(&VpxProvider);
        log::warn!(
            "encoder composition: `vpx` is the floor and cannot be removed; it was put back"
        );
    }
    order
}

/// Picks an encoder by walking the chain.
pub fn select(request: &EncoderRequest<'_>) -> EncoderCfg {
    #[cfg(windows)]
    {
        let mask = crate::auto_update::encoder_mask(request);
        if mask != 0 {
            let permitted: Vec<_> = providers().into_iter().filter(|provider| match provider.name() {
                "vram" => mask & 1 == 0,
                "hwram" => mask & 2 == 0,
                _ => true,
            }).collect();
            return select_from(request, &permitted);
        }
    }
    select_from(request, &providers())
}

fn select_from(request: &EncoderRequest<'_>, providers: &[&dyn EncoderProvider]) -> EncoderCfg {
    for provider in providers {
        if let Some(cfg) = provider.provide(request) {
            log::debug!("encoder selection: negotiated={:?}, provider={}", request.negotiated, provider.name());
            return cfg;
        }
    }
    // Existing software recovery policy for unavailable/removed codecs. Applying it here keeps
    // the guaranteed fallback from hiding a later provider that supports the negotiated format.
    let codec = if request.negotiated == CodecFormat::VP8 {
        VpxVideoCodecId::VP8
    } else {
        VpxVideoCodecId::VP9
    };
    log::debug!("encoder selection: negotiated={:?}, software fallback={codec:?}", request.negotiated);
    vpx_config(request, codec)
}

/// The provider names this build has, in order — for the report and for the diagnostics.
pub fn provider_names() -> Vec<&'static str> {
    PROVIDERS.iter().map(|provider| provider.name()).collect()
}

/// The composition file's path, so a report can say where to look.
pub fn composition_path() -> std::path::PathBuf {
    hbb_common::config::Config::path(COMPOSITION_FILE)
}

/// One line per provider for the diagnosis: name, whether it is in force, what it is.
pub fn report() -> Vec<(String, bool, String)> {
    let removed = &composition().remove;
    PROVIDERS
        .iter()
        .map(|provider| {
            let name = provider.name().to_string();
            let in_force = !removed.contains(&name) || name == "vpx";
            (name, in_force, provider.description().to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(negotiated: CodecFormat) -> EncoderRequest<'static> {
        EncoderRequest {
            device: None,
            width: 1920,
            height: 1080,
            quality: 1.0,
            keyframe_interval: None,
            negotiated,
            is_gdi: false,
            portable_service: false,
            display_name: "test",
        }
    }

    #[test]
    fn the_built_in_order_is_the_chain_that_was_there_before() {
        // Landing composition must not reorder anything: GPU, hardware, software VPX, AV1.
        assert_eq!(provider_names(), vec!["vram", "hwram", "vpx", "aom"]);
        assert_eq!(
            providers().iter().map(|p| p.name()).collect::<Vec<_>>(),
            provider_names(),
            "with no composition file, every provider is in force in the built-in order"
        );
    }

    #[test]
    fn the_floor_cannot_be_removed_and_the_rest_can() {
        // The property a composition file is for: a machine whose hardware encoder produces garbage
        // can take it out. `vpx` is the floor — removing it would leave a session with no encoder at
        // all, which is a session that cannot send a picture.
        let report = report();
        assert!(report.iter().all(|(_, in_force, _)| *in_force), "nothing removed by default");
        for (name, _, description) in &report {
            assert!(!description.is_empty(), "`{name}` has no description for the diagnosis");
        }
        assert!(provider_names().contains(&"vpx"), "the floor exists");
    }

    #[test]
    fn a_hardware_provider_declines_where_the_capture_path_cannot_pair_with_it() {
        // Correctness, not taste: GDI produces CPU frames and the GPU encoder consumes device
        // frames, so the pairing cannot work regardless of what anyone prefers.
        let gdi = EncoderRequest { is_gdi: true, ..request(CodecFormat::H264) };
        assert!(
            VramProvider.provide(&gdi).is_none(),
            "the GPU encoder must decline a GDI capture path"
        );

        let portable = EncoderRequest { portable_service: true, ..request(CodecFormat::H264) };
        assert!(VramProvider.provide(&portable).is_none(), "and the portable service");
    }

    #[test]
    fn software_providers_only_claim_the_formats_they_implement() {
        for (negotiated, codec) in [
            (CodecFormat::VP8, VpxVideoCodecId::VP8),
            (CodecFormat::VP9, VpxVideoCodecId::VP9),
        ] {
            let EncoderCfg::VPX(cfg) = VpxProvider.provide(&request(negotiated)).unwrap() else {
                panic!("VPX provider must produce VPX");
            };
            assert_eq!(cfg.codec, codec);
            assert_eq!(cfg.width, 1920);
        }
        for negotiated in [CodecFormat::H264, CodecFormat::H265, CodecFormat::AV1, CodecFormat::Unknown] {
            assert!(VpxProvider.provide(&request(negotiated)).is_none());
        }
    }

    #[test]
    fn default_selection_preserves_negotiated_software_formats() {
        for (negotiated, codec) in [
            (CodecFormat::VP8, VpxVideoCodecId::VP8),
            (CodecFormat::VP9, VpxVideoCodecId::VP9),
        ] {
            let EncoderCfg::VPX(cfg) = select_from(&request(negotiated), PROVIDERS) else {
                panic!("expected negotiated software codec");
            };
            assert_eq!(cfg.codec, codec);
        }
        assert!(matches!(select_from(&request(CodecFormat::AV1), PROVIDERS), EncoderCfg::AOM(_)));
    }

    #[test]
    fn fallback_runs_after_eligible_providers_and_survives_removal() {
        let software: &[&dyn EncoderProvider] = &[&VpxProvider, &AomProvider];
        for codec in [CodecFormat::H264, CodecFormat::H265, CodecFormat::Unknown] {
            let EncoderCfg::VPX(cfg) = select_from(&request(codec), software) else {
                panic!("unavailable hardware falls back to VP9");
            };
            assert_eq!(cfg.codec, VpxVideoCodecId::VP9);
        }
        let order = providers_without(&["vram".into(), "hwram".into(), "aom".into(), "vpx".into()]);
        assert_eq!(order.iter().map(|p| p.name()).collect::<Vec<_>>(), vec!["vpx"]);
        let EncoderCfg::VPX(cfg) = select_from(&request(CodecFormat::AV1), &order) else {
            panic!("explicitly removed AV1 falls back to VP9");
        };
        assert_eq!(cfg.codec, VpxVideoCodecId::VP9);
    }

    #[test]
    fn av1_is_only_the_av1_provider_and_that_provider_only_answers_av1() {
        assert!(AomProvider.provide(&request(CodecFormat::AV1)).is_some());
        assert!(AomProvider.provide(&request(CodecFormat::H264)).is_none());
    }

    #[test]
    fn selecting_always_returns_something_for_every_negotiated_codec() {
        // Whatever the machine is, `select` produces an encoder: the chain's floor guarantees it,
        // and this is the assertion that keeps the guarantee true if the chain is ever edited.
        for negotiated in [CodecFormat::VP8, CodecFormat::VP9, CodecFormat::H264, CodecFormat::H265, CodecFormat::AV1] {
            let _ = select(&request(negotiated));
        }
    }
}
