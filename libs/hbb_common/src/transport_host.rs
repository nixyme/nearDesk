//! Which transports exist here — mounted as plugins, through a context.
//!
//! ## Why this exists
//!
//! `Stream` is an enum, so a transport exists if it was compiled in. That is fine for transports
//! nobody argues about, and wrong for the ones this product's promise rests on: *"the direct
//! connection rate keeps climbing, keeps evolving"* means techniques get added and pulled out **per
//! machine**, and a hardcoded set cannot express "not on this carrier" without a new build.
//!
//! So the set becomes data. A `nearlink_context::Context` holds a [`TransportRegistry`] provided as
//! a service, each transport is mounted as a plugin, and registering one is a **reversible effect**:
//! unmounting the plugin takes the transport back out. A transport that stops working on a network
//! is pulled out by removing it from that machine's composition, and a new one arrives by mounting
//! it — no rebuild either way.
//!
//! ## The two levels, and why they are separate
//!
//! The product is composed of **transports** (this module); a transport is composed of
//! **techniques** (nearLink's own composition, inside `nearlink-engine`). They are separate contexts
//! with separate files because they answer separate questions — "is a nearlink link available to
//! this session at all" and "inside such a link, which way of opening a path is tried" — and folding
//! them into one would make "the punch cadence was raised" and "the transport was removed" the same
//! kind of event in the record.
//!
//! ## What is deliberately *not* here
//!
//! The session encryption, the peer identity handshake and the authorization path. A composition can
//! name transports and nothing else: [`TransportRegistry`] stores descriptions and availability
//! predicates and never constructs a session. This is the same boundary the nearLink side draws, for
//! the same reason — a transport decides *where to try*, never *who is on the other end*.
//!
//! ## Precedence, stated because it is the sort of thing that gets decided by accident
//!
//! A composition can **take a capability away, never grant one the user turned off**. The registry
//! answers "is this transport mounted and allowed here", and the callers combine that with the
//! user's own setting using `and` — see `src/transport_composition.rs`, which owns this side's
//! catalogue because that is where the settings live.

use nearlink_context::{Context, Diagnostic, Key, Plugin, ServiceKey};
use std::sync::{Arc, Mutex};

/// The transport registry: what this build can offer, and whether each is allowed here.
pub const TRANSPORTS: Key<TransportRegistry> = Key::new("transports");

/// One way of carrying a session.
///
/// A description and an availability decision, and nothing else on purpose — see the module note
/// about what is not here. The thing that *uses* a transport (a `Stream`, a link) is constructed by
/// the layer that owns the settings and the keys, not by the registry.
pub trait TransportProvider: Send + Sync {
    /// The name a composition file uses, and the name the gates ask about.
    fn name(&self) -> &str;

    /// One line for whoever reads the composition report.
    fn description(&self) -> &str;

    /// Whether this machine's policy currently allows it.
    ///
    /// Read through the product's existing settings rather than duplicated here: the answer must stay
    /// "what the user chose", and a second copy of that decision is how a transport comes back on
    /// after somebody turned it off.
    fn allowed(&self) -> bool;
}

/// Holds the transports and their availability.
#[derive(Default)]
pub struct TransportRegistry {
    entries: Mutex<Vec<Arc<dyn TransportProvider>>>,
}

impl TransportRegistry {
    /// Creates an empty registry.
    ///
    /// Empty, and populated only by plugins: a registry that pre-registered its own transports would
    /// make "everything is a plugin" a description of the call sites rather than of the program — the
    /// same rule nearLink's technique registry follows for its built-ins.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a transport.
    ///
    /// Refuses a name that is already mounted, rather than replacing it: two providers under one name
    /// is a composition mistake, and the name is what the gates ask about — so a silent replacement
    /// would change which transport answers without anything saying so.
    pub fn register(&self, provider: Arc<dyn TransportProvider>) -> Result<(), String> {
        let mut entries = self.entries.lock().unwrap();
        let name = provider.name().to_string();
        if entries.iter().any(|existing| existing.name() == name) {
            return Err(format!("a transport named `{name}` is already mounted"));
        }
        entries.push(provider);
        Ok(())
    }

    /// Removes a transport by name. The inverse of [`TransportRegistry::register`].
    pub fn unregister(&self, name: &str) -> bool {
        let mut entries = self.entries.lock().unwrap();
        match entries.iter().position(|entry| entry.name() == name) {
            Some(position) => {
                entries.remove(position);
                true
            }
            None => false,
        }
    }

    /// Every mounted transport, in mount order.
    pub fn names(&self) -> Vec<String> {
        self.entries.lock().unwrap().iter().map(|entry| entry.name().to_string()).collect()
    }

    /// The mounted transports whose policy currently allows them.
    pub fn allowed(&self) -> Vec<String> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| entry.allowed())
            .map(|entry| entry.name().to_string())
            .collect()
    }

    /// Whether a transport is mounted **and** allowed here.
    ///
    /// Both, and the distinction is the point: a transport that is mounted but the user has turned
    /// off is present and refused, while one that is not mounted does not exist for this build. A
    /// caller that could not tell them apart would report a user's own choice as a missing
    /// capability.
    pub fn allows(&self, name: &str) -> bool {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.name() == name && entry.allowed())
    }

    /// One transport's description, for a report.
    pub fn describe(&self, name: &str) -> Option<String> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.name() == name)
            .map(|entry| entry.description().to_string())
    }
}

/// Provides the transport registry.
pub struct TransportRegistryPlugin;

impl Plugin for TransportRegistryPlugin {
    fn name(&self) -> &str {
        "transports"
    }

    fn apply(&self, ctx: &Context) -> Result<(), String> {
        ctx.provide(TRANSPORTS, TransportRegistry::new()).map_err(|e| format!("{e:?}"))?;
        Ok(())
    }
}

/// A transport, from a fixed description and an availability predicate.
///
/// The predicate is supplied by the caller because the settings it reads live in the product crate,
/// not here: a dependency from this crate back to the one that owns the settings would be a cycle,
/// and copying the settings logic here is how the two drift.
pub struct TransportPlugin {
    name: &'static str,
    description: &'static str,
    allowed: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl TransportPlugin {
    /// Describes a transport.
    pub fn new(
        name: &'static str,
        description: &'static str,
        allowed: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self { name, description, allowed }
    }
}

impl Plugin for TransportPlugin {
    fn name(&self) -> &str {
        self.name
    }

    fn needs(&self) -> Vec<ServiceKey> {
        // Nothing to register into without the registry, so this waits rather than failing. If a
        // composition declines the registry, every transport stays visibly pending instead of the
        // build quietly having none.
        vec![TRANSPORTS.name()]
    }

    fn apply(&self, ctx: &Context) -> Result<(), String> {
        let registry = ctx.require(TRANSPORTS)?;
        let name = self.name;
        let allowed = Arc::clone(&self.allowed);
        registry.register(Arc::new(Described { name, description: self.description, allowed }))?;
        // Registration is an effect: unmounting the plugin takes the transport back out. Without the
        // inverse, "pull out the transport that stopped working here" would leave it answering the
        // gates — a removal that removes nothing.
        ctx.effect(move || Box::new(move || {
            registry.unregister(name);
        }));
        Ok(())
    }
}

/// A transport described by name, one line of prose, and a predicate.
struct Described {
    name: &'static str,
    description: &'static str,
    allowed: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl TransportProvider for Described {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        self.description
    }
    fn allowed(&self) -> bool {
        (self.allowed)()
    }
}

/// Mounts a named set of transports into a context.
///
/// Returns the registry and whatever needs explaining. A name that cannot be built is refused by the
/// caller's catalogue before it gets here; this function's job is the mounting, and the diagnostics
/// it returns are about what happened while mounting, not about the names.
pub fn mount_transports(ctx: &Context, plugins: Vec<Box<dyn Plugin>>) -> Vec<Diagnostic> {
    for plugin in plugins {
        ctx.mount(plugin);
    }
    let mut diagnostics = ctx.pending();
    diagnostics.extend(ctx.faults());
    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearlink_context::PluginState;

    fn always() -> Arc<dyn Fn() -> bool + Send + Sync> {
        Arc::new(|| true)
    }

    fn never() -> Arc<dyn Fn() -> bool + Send + Sync> {
        Arc::new(|| false)
    }

    #[test]
    fn a_transport_is_mounted_and_can_be_taken_away_again() {
        // The whole point: the set of transports is data, and removing one is complete.
        let ctx = Context::new();
        ctx.mount(Box::new(TransportRegistryPlugin));
        let mounted = ctx.mount(Box::new(TransportPlugin::new("udp-punch", "UDP hole punch", always())));

        let registry = ctx.require(TRANSPORTS).expect("the registry plugin provided it");
        assert_eq!(registry.names(), vec!["udp-punch".to_string()]);
        assert!(registry.allows("udp-punch"));
        assert_eq!(mounted.state(), PluginState::Active);

        mounted.dispose();
        assert!(registry.names().is_empty(), "unmounting took the transport back out");
        assert!(!registry.allows("udp-punch"));
    }

    #[test]
    fn a_transport_that_is_mounted_but_turned_off_is_not_the_same_as_a_missing_one() {
        // The distinction a caller needs: "the user turned this off" and "this build does not have
        // it" call for completely different next steps, and a report that merged them would present
        // the user's own choice as a missing capability.
        let ctx = Context::new();
        ctx.mount(Box::new(TransportRegistryPlugin));
        ctx.mount(Box::new(TransportPlugin::new("nearlink", "a nearlink link", never())));
        let registry = ctx.require(TRANSPORTS).expect("provided");

        assert_eq!(registry.names(), vec!["nearlink".to_string()], "it is mounted");
        assert!(!registry.allows("nearlink"), "and refused by policy");
        assert!(registry.describe("nearlink").is_some());
        assert_eq!(registry.allowed().len(), 0);
    }

    #[test]
    fn the_registry_starts_empty_and_is_populated_only_by_plugins() {
        // Nothing built in: a build that mounts no transports has none, and says so by having none.
        let ctx = Context::new();
        ctx.provide(TRANSPORTS, TransportRegistry::new()).expect("first provision");
        let registry = ctx.require(TRANSPORTS).expect("provided");
        assert!(registry.names().is_empty());

        ctx.mount(Box::new(TransportPlugin::new("tcp-punch", "TCP hole punch", always())));
        assert_eq!(
            registry.names(),
            vec!["tcp-punch".to_string()],
            "the transport arrived through a plugin, not through the registry's own code"
        );
    }

    #[test]
    fn a_transport_without_a_registry_waits_and_says_what_for() {
        let ctx = Context::new();
        let mounted = ctx.mount(Box::new(TransportPlugin::new("nearlink", "a nearlink link", always())));
        assert_eq!(mounted.state(), PluginState::Pending);
        match &ctx.pending()[0] {
            Diagnostic::Pending { plugin, missing } => {
                assert_eq!(plugin, "nearlink");
                assert_eq!(missing, &vec![TRANSPORTS.name()]);
            }
            other => panic!("expected a pending diagnostic, got {other:?}"),
        }
    }

    #[test]
    fn two_transports_cannot_share_a_name() {
        // The name is what the gates ask about, so a silent replacement would change which transport
        // answers without anything saying so.
        let ctx = Context::new();
        ctx.mount(Box::new(TransportRegistryPlugin));
        ctx.mount(Box::new(TransportPlugin::new("nearlink", "first", always())));
        let second = ctx.mount(Box::new(TransportPlugin::new("nearlink", "second", always())));
        assert_eq!(second.state(), PluginState::Failed);
        assert!(
            ctx.faults()
                .iter()
                .any(|d| matches!(d, Diagnostic::Failed { reason, .. } if reason.contains("already mounted"))),
            "the refusal names the transport: {:?}",
            ctx.faults()
        );
    }

    #[test]
    fn availability_is_read_every_time_not_captured_at_mount() {
        // A transport's policy is the user's setting, and the user can change it while the program
        // runs. Capturing the answer at mount time would freeze the decision at startup — the exact
        // bug that makes "I turned it off" not take effect until a restart.
        let ctx = Context::new();
        let gate = Arc::new(Mutex::new(false));
        let read = Arc::clone(&gate);
        let allowed: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || *read.lock().unwrap());
        ctx.mount(Box::new(TransportRegistryPlugin));
        ctx.mount(Box::new(TransportPlugin::new("nearlink", "a nearlink link", allowed)));

        let registry = ctx.require(TRANSPORTS).expect("provided");
        assert!(!registry.allows("nearlink"));
        *gate.lock().unwrap() = true;
        assert!(registry.allows("nearlink"), "the setting is read on demand");
    }
}
