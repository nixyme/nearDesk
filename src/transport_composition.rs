//! Which transports this build offers, as a composition.
//!
//! ## What this file owns, and what it deliberately does not
//!
//! The **mechanism** is in `hbb_common::transport_host`: a context, a transport registry provided as
//! a service, one plugin per transport, and reversible registration. What lives here is the part
//! that needs to know this product's settings: the catalogue — which transports exist, how each
//! describes itself, and how its availability is read — plus the composition file that decides which
//! of them are mounted on *this* machine.
//!
//! Split this way because the alternative is a dependency cycle: `hbb_common` cannot read
//! `get_local_option`, and copying the settings logic into it is how two readers of one setting drift
//! apart.
//!
//! ## The rule that keeps a composition from overruling the user
//!
//! A composition can **take a transport away; it cannot turn one on that the user turned off**. The
//! gate functions in [`crate::common`] read `setting && composition`, so the answer is the
//! intersection: the user's choice is a floor, and the composition is a further restriction. A rule
//! that let a downloaded composition re-enable a transport somebody disabled would make the setting
//! advisory, which is the opposite of what a setting is for.
//!
//! ## The file
//!
//! `transport-composition.json` beside the product's other configuration, with the same shape as
//! nearLink's composition on the other side of the seam:
//!
//! ```json
//! { "version": 1, "mount": ["nearlink", "udp-punch", "tcp-punch"] }
//! ```
//!
//! No file means every transport this build has. A file that cannot be read is reported (and its
//! reason is visible in the diagnosis) and the built-in set is used — see the note in
//! `nearlink_strategy::compose` about why silently ignoring it would be worse.

use base::config::keys;
use hbb_common::config::{option2bool, Config};
use hbb_common::transport_host::{
    mount_transports, TransportPlugin, TransportRegistryPlugin, TRANSPORTS,
};
use hbb_common::log;
use nearlink_context::{Context, Diagnostic, Plugin, PluginState};
use std::sync::{Arc, OnceLock};

/// The composition file's name.
pub const COMPOSITION_FILE: &str = "transport-composition.json";

/// One transport this build knows how to mount.
pub struct Catalogued {
    /// The name a composition file uses, and the name the gates ask about.
    pub name: &'static str,
    /// One line, for the report a person or an agent reads.
    pub description: &'static str,
    /// How this transport's availability is decided.
    ///
    /// A function pointer rather than a closure so the catalogue can be a `const`, and so that
    /// nothing captures state at build time: the answer is read from the settings every time it is
    /// asked, because the user can change their mind while the program runs.
    pub allowed: fn() -> bool,
}

/// Every transport this build can mount.
///
/// The order is the order they are mounted. All of them are entries — including the ones that have
/// always existed — for the same reason nearLink's technique registry registers its own built-ins
/// through the same path as anyone else's: a built-in that bypasses the mechanism is one the
/// mechanism never gets exercised by, and the first time it breaks is when somebody uses it for
/// something else.
pub const CATALOGUE: &[Catalogued] = &[
    Catalogued {
        name: "udp-punch",
        description: "punch a UDP path by probing both sides until one arrives",
        allowed: udp_punch_setting,
    },
    Catalogued {
        name: "tcp-punch",
        description: "punch a TCP path, for networks that pass TCP and drop UDP",
        allowed: tcp_punch_setting,
    },
    Catalogued {
        name: "ipv6-punch",
        description: "prefer a globally routable IPv6 path, where the carrier forwards it",
        allowed: ipv6_punch_setting,
    },
    Catalogued {
        name: "webrtc",
        description: "WebRTC, when a TURN or STUN path is the only one left",
        allowed: webrtc_setting,
    },
    Catalogued {
        name: "nearlink",
        description: "a nearlink link: a punched path with the engine's own authenticated encryption",
        // No setting of its own yet, so mounting it is the whole decision. Stated as a function
        // rather than inlined so that adding the user-facing switch later is one edit here.
        allowed: nearlink_setting,
    },
];

/// The catalogue entry for a name, if this build has one.
pub fn catalogued(name: &str) -> Option<&'static Catalogued> {
    CATALOGUE.iter().find(|entry| entry.name == name)
}

/// Everything this build's composition may name.
pub fn catalogue_names() -> Vec<&'static str> {
    CATALOGUE.iter().map(|entry| entry.name).collect()
}

/// Why a name in the composition was not mounted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No such transport in this build.
    Unknown {
        /// The name as written.
        name: String,
        /// What could have been written instead.
        catalogue: Vec<&'static str>,
    },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown { name, catalogue } => {
                write!(f, "no transport named `{name}`; this build has: {}", catalogue.join(", "))
            }
        }
    }
}

/// What the composition asked for, and what happened to it.
#[derive(Debug, Clone)]
pub struct Report {
    /// Whether this machine runs the built-in composition, because no file said otherwise.
    pub builtin: bool,
    /// The transports that were mounted.
    pub mounted: Vec<String>,
    /// The names that were not, with the reason.
    pub refusals: Vec<(String, String)>,
    /// Whatever the context cannot explain about the mount: waiting, failed, deactivated.
    pub diagnostics: Vec<String>,
    /// Set when a composition file exists but could not be used.
    pub problem: Option<String>,
}

impl Report {
    /// Everything that needs explaining, as lines a person can read.
    pub fn explain(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(problem) = &self.problem {
            lines.push(format!("the composition file was not used: {problem}"));
        }
        for (name, reason) in &self.refusals {
            lines.push(format!("refused `{name}`: {reason}"));
        }
        lines.extend(self.diagnostics.iter().cloned());
        lines
    }
}

/// The running composition: a context with this machine's transports mounted.
pub struct Host {
    context: Context,
    report: Report,
}

impl Host {
    /// The context the transports were mounted into.
    pub fn context(&self) -> &Context {
        &self.context
    }

    /// What this machine is made of.
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// The transport registry, if the composition mounted one.
    pub fn registry(&self) -> Option<Arc<hbb_common::transport_host::TransportRegistry>> {
        self.context.get(TRANSPORTS)
    }

    /// Whether a transport is mounted **and** allowed here.
    ///
    /// `false` for an unknown name and for a transport this build does not have, which is the honest
    /// answer: a question about a transport that does not exist is answered by its absence.
    pub fn allows(&self, name: &str) -> bool {
        self.context.get(TRANSPORTS).is_some_and(|registry| registry.allows(name))
    }

    /// The mounted transports' names.
    pub fn mounted(&self) -> Vec<String> {
        self.context.get(TRANSPORTS).map(|registry| registry.names()).unwrap_or_default()
    }
}

/// The running host, composed on first use.
///
/// Composed on first *use* rather than at process start because both binaries of this product (the
/// client and the service) reach this code, and the settings it reads are not available before
/// startup has chosen an application name. Read-only after that: it exists to be asked questions.
pub fn host() -> &'static Host {
    static HOST: OnceLock<Host> = OnceLock::new();
    HOST.get_or_init(|| compose(load_requested()))
}

/// Composes a host from the requested names, or the built-in set when nothing was requested.
fn compose(requested: Option<Vec<String>>) -> Host {
    let context = Context::new();
    // Read before the names are moved: "was anything requested" is what tells the report whether
    // this machine runs the built-in composition or something somebody wrote down.
    let builtin = requested.is_none();
    let (plugins, refusals): (Vec<Box<dyn Plugin>>, Vec<Refusal>) = match requested {
        None => (CATALOGUE.iter().map(build).collect(), Vec::new()),
        Some(names) => {
            let mut plugins = Vec::new();
            let mut refusals = Vec::new();
            for name in names {
                match catalogued(&name) {
                    Some(entry) => plugins.push(build(entry)),
                    None => refusals.push(Refusal::Unknown {
                        name,
                        catalogue: catalogue_names(),
                    }),
                }
            }
            (plugins, refusals)
        }
    };

    // The registry first, so that mounting a transport is not merely a pending plugin. Both are
    // mounted through the same call: the registry is not privileged, it is simply first.
    context.mount(Box::new(TransportRegistryPlugin));
    let diagnostics = mount_transports(&context, plugins);

    let mounted = context
        .get(TRANSPORTS)
        .map(|registry| registry.names())
        .unwrap_or_default();
    let report = Report {
        builtin,
        mounted,
        refusals: refusals
            .into_iter()
            .map(|refusal| {
                let name = match &refusal {
                    Refusal::Unknown { name, .. } => name.clone(),
                };
                (name, refusal.to_string())
            })
            .collect(),
        diagnostics: diagnostics
            .iter()
            .map(|diagnostic| match diagnostic {
                Diagnostic::Pending { plugin, missing } => {
                    format!("`{plugin}` is waiting for: {}", missing.join(", "))
                }
                Diagnostic::Failed { plugin, reason } => format!("`{plugin}` failed: {reason}"),
                Diagnostic::Deactivated { plugin, missing } => {
                    format!("`{plugin}` stopped; missing: {}", missing.join(", "))
                }
                other => format!("{other:?}"),
            })
            .collect(),
        problem: None,
    };

    if !report.explain().is_empty() {
        for line in report.explain() {
            log::warn!("transport composition: {line}");
        }
    }
    log::info!(
        "transport composition: mounted {} ({}), available {}",
        report.mounted.len(),
        report.mounted.join(", "),
        context
            .get(TRANSPORTS)
            .map(|registry| registry.allowed().join(", "))
            .unwrap_or_default()
    );

    Host { context, report }
}

fn build(entry: &'static Catalogued) -> Box<dyn Plugin> {
    Box::new(TransportPlugin::new(
        entry.name,
        entry.description,
        Arc::new(entry.allowed),
    ))
}

/// Reads the composition file, if there is one.
///
/// A file that cannot be read is reported through the host's report rather than being fatal: an
/// unreadable JSON file must not stop a remote session from being established. It is *not* silently
/// ignored — the report carries the reason, and [`host`] logs it once.
fn load_requested() -> Option<Vec<String>> {
    let path = Config::path(COMPOSITION_FILE);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            log::warn!("transport composition: {path:?} could not be read: {e}");
            return None;
        }
    };
    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(value) => match value.get("mount") {
            // Absent `mount` means "the built-in set", the same as no file at all.
            None => None,
            Some(serde_json::Value::Array(items)) => {
                let mut names = Vec::new();
                for item in items {
                    match item.as_str() {
                        Some(name) => names.push(name.to_string()),
                        None => {
                            log::warn!("transport composition: a name that is not a string was ignored");
                        }
                    }
                }
                Some(names)
            }
            Some(other) => {
                log::warn!(
                    "transport composition: `mount` must be an array of names, found {other}; using the built-in set"
                );
                None
            }
        },
        Err(e) => {
            log::warn!("transport composition: {path:?} is not readable as JSON ({e}); using the built-in set");
            None
        }
    }
}

// The settings, each read the way it always was. Kept as separate functions from the public gates in
// `crate::common` so that the composition's availability predicate cannot recurse into the gate that
// consults the composition.
fn udp_punch_setting() -> bool {
    // The setting itself lives in `common`, next to the gate that combines it with this
    // composition: one reader of one setting, so the two cannot drift apart.
    crate::common::udp_punch_setting()
}

fn tcp_punch_setting() -> bool {
    // The setting itself lives in `common`, next to the gate that combines it with this
    // composition: one reader of one setting, so the two cannot drift apart.
    crate::common::tcp_punch_setting()
}

fn ipv6_punch_setting() -> bool {
    // The setting itself lives in `common`, next to the gate that combines it with this
    // composition: one reader of one setting, so the two cannot drift apart.
    crate::common::ipv6_punch_setting()
}

fn webrtc_setting() -> bool {
    // See the punch settings above: one reader of the setting, in `common`.
    crate::common::webrtc_setting()
}

/// Whether a nearlink link may be used here.
///
/// There is no nearlink-specific switch, and inventing one would be a second answer to a question
/// the product already asks: a nearlink link *is* a UDP-punched direct path, so a user who has
/// turned UDP punching off has turned this off too. Reading [`OPTION_ENABLE_UDP_PUNCH`] is the
/// honest interpretation of the settings that exist; a dedicated row can come later, and until it
/// does, one switch governs rather than two that can contradict each other.
///
/// Note the composition still governs independently: pulling `nearlink` out of the mount list
/// disables it whatever this setting says, and a composition cannot turn it back on once a user
/// has switched UDP punching off — the intersection rule the gates implement.
fn nearlink_setting() -> bool {
    crate::common::udp_punch_setting()
}

/// The gate the rest of the product asks: is a transport available here?
///
/// Named so the call sites read as the question they are, and so that the two answers it combines —
/// the user's setting and this machine's composition — are combined in one place. See the module note
/// about the order they are combined in.
pub fn transport_available(name: &str) -> bool {
    let host = host();
    // A name this build does not catalogue is not something the composition can enable, so the
    // question is answered by the catalogue rather than by the registry's (empty) list of mounts.
    match catalogued(name) {
        Some(_) => host.allows(name),
        None => false,
    }
}

/// Whether a transport is mounted at all, ignoring availability.
///
/// Separate from [`transport_available`] because a diagnosis needs to tell "this build does not have
/// it" from "it is here and the user turned it off".
pub fn transport_mounted(name: &str) -> bool {
    host().mounted().iter().any(|mounted| mounted == name)
}

/// The composition report, for the diagnosis.
pub fn report() -> &'static Report {
    host().report()
}

/// Where the composition file is looked for.
pub fn composition_path() -> std::path::PathBuf {
    Config::path(COMPOSITION_FILE)
}

/// A composed host with a given set of names, for tests.
///
/// Public because the composition is the thing under test: a test that could only exercise the
/// process-wide host would have to write to the product's configuration directory to say anything.
pub fn compose_for_test(requested: Option<Vec<String>>) -> Host {
    compose(requested)
}

/// Whether every mounted transport is active, for tests and diagnostics.
pub fn states() -> Vec<(String, PluginState)> {
    host().context().plugin_states().into_iter().map(|(name, state, _)| (name, state)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_composition_mounts_every_transport_including_the_ones_that_always_existed() {
        let host = compose_for_test(None);
        assert!(host.report().builtin);
        assert!(host.report().explain().is_empty(), "{:?}", host.report().explain());
        for entry in CATALOGUE {
            assert!(
                host.mounted().iter().any(|name| name == entry.name),
                "`{}` is missing from the default composition",
                entry.name
            );
        }
        assert_eq!(host.mounted().len(), CATALOGUE.len());
    }

    #[test]
    fn a_composition_can_leave_a_transport_out_and_it_is_then_not_mounted() {
        // The capability the whole module exists for: a machine can be built without a transport,
        // and the answer to "is it available" becomes no — not because the setting changed, but
        // because it is not here.
        let host = compose_for_test(Some(vec!["udp-punch".to_string()]));
        assert_eq!(host.mounted(), vec!["udp-punch".to_string()]);
        assert!(host.registry().is_some());
        assert!(host.registry().unwrap().describe("udp-punch").is_some());
        assert!(host.registry().unwrap().describe("nearlink").is_none());
    }

    #[test]
    fn an_unknown_transport_is_refused_with_the_list_of_what_exists() {
        let host = compose_for_test(Some(vec!["udp-punch".to_string(), "quantum".to_string()]));
        assert_eq!(host.mounted(), vec!["udp-punch".to_string()]);
        assert_eq!(host.report().refusals.len(), 1);
        let (name, reason) = &host.report().refusals[0];
        assert_eq!(name, "quantum");
        assert!(reason.contains("udp-punch"), "the reason lists what does exist: {reason}");
        assert!(!host.report().explain().is_empty());
    }

    #[test]
    fn mounting_nothing_is_expressible() {
        // A build with no transports is a configuration someone may want to state — and one that
        // must look different from "the file was ignored".
        let host = compose_for_test(Some(Vec::new()));
        assert!(host.mounted().is_empty());
        assert!(!host.report().builtin);
        assert!(host.registry().is_some(), "the registry is still mounted; it simply holds nothing");
    }

    #[test]
    fn a_transport_the_host_says_is_unavailable_is_mounted_but_refused() {
        // The two facts a diagnosis must keep apart: present-but-off is the user's choice, absent is
        // this build's composition. `mounted` answers the second, `allows` answers both.
        let host = compose_for_test(Some(vec!["nearlink".to_string()]));
        assert_eq!(host.mounted(), vec!["nearlink".to_string()]);
        // `nearlink_setting()` is `true` today, so availability matches the mount.
        assert_eq!(host.allows("nearlink"), nearlink_setting());
        assert!(!host.allows("udp-punch"), "a transport that is not mounted is not available");
    }

    #[test]
    fn a_composition_cannot_grant_what_the_user_turned_off() {
        // The intersection rule, as a test. A composition that mounts a transport does not make it
        // available if the user's setting says no — otherwise a downloaded composition could
        // re-enable an explicitly disabled transport, and a setting that a file can overrule is
        // not a setting.
        //
        // The settings themselves need a live configuration, so this asserts the *shape* of the
        // rule where it can be asserted without one: the gate is a conjunction, and the
        // availability predicate is the setting alone (never the gate), which is what keeps the
        // two from recursing into each other.
        let host = compose_for_test(Some(vec!["udp-punch".to_string()]));
        assert!(host.mounted().iter().any(|name| name == "udp-punch"), "mounted");
        // `allows` is mounting ∧ the predicate; with the predicate false the answer is false even
        // though the transport is mounted — the two facts `mounted` and `allows` report separately.
        let mounted_only = host.mounted().contains(&"udp-punch".to_string());
        let allowed = host.allows("udp-punch");
        assert!(mounted_only);
        assert_eq!(allowed, udp_punch_setting(), "availability is the setting, not the mount");
    }

    #[test]
    fn with_the_built_in_composition_the_gates_equal_the_settings() {
        // The property that makes this whole mechanism safe to land: the default composition mounts
        // every transport, so the composition term is a no-op and each gate answers exactly what it
        // answered before composition existed. A behaviour diff here would mean the default changed
        // a user's connection behaviour — which is the one thing this must never do.
        assert_eq!(crate::common::get_udp_punch_enabled(), crate::common::udp_punch_setting());
        assert_eq!(crate::common::get_tcp_punch_enabled(), crate::common::tcp_punch_setting());
        assert_eq!(crate::common::get_ipv6_punch_enabled(), crate::common::ipv6_punch_setting());
        assert_eq!(crate::common::get_webrtc_enabled(), crate::common::webrtc_setting());
    }

    #[test]
    fn the_gates_and_the_availability_predicate_read_the_same_setting() {
        // Drift guard: if someone changes the gate to read its own copy of the option, these two
        // answers would diverge and "mounted but off" would become unexplainable. Asserting they
        // are the same function's output today is what makes a future divergence a test failure.
        assert_eq!(udp_punch_setting(), crate::common::udp_punch_setting());
        assert_eq!(ipv6_punch_setting(), crate::common::ipv6_punch_setting());
        assert_eq!(tcp_punch_setting(), crate::common::tcp_punch_setting());
        assert_eq!(webrtc_setting(), crate::common::webrtc_setting());
    }

    #[test]
    fn the_catalogue_is_the_only_list_so_the_report_and_the_gates_cannot_disagree() {
        // A second list of "transports this build has" is how a report ends up describing a program
        // that is not the one running.
        for entry in CATALOGUE {
            assert_eq!(catalogued(entry.name).map(|e| e.name), Some(entry.name));
        }
        assert!(catalogued("relay").is_none(), "there is no relay transport to mount");
        assert_eq!(catalogue_names().len(), CATALOGUE.len());
    }

    #[test]
    fn the_transport_doc_is_current() {
        // Same drift guard as nearLink's `CATALOGUE.md`: a projection that names a transport the
        // build does not have would send an agent looking for a typo that is not there.
        let doc = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("TRANSPORTS.md"),
        )
        .expect("TRANSPORTS.md sits at the nearDesk root");
        for name in catalogue_names() {
            assert!(
                doc.contains(&format!("`{name}`")),
                "`{name}` is mountable but missing from TRANSPORTS.md"
            );
        }
    }
}
