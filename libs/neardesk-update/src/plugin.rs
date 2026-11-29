//! The first executable extension point is encoder selection, not frame processing.
//! Plugins can remove hardware candidates. They cannot reorder the built-in chain, remove
//! software recovery, access the filesystem/network, or mutate an existing encoder/session.

use crate::{checked_path, sha256, ComponentKind, Result, VerifiedRelease};
use serde::Deserialize;
use std::{
    path::Path,
    sync::{Arc, RwLock},
};
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

#[derive(Clone, Copy, Debug, Default)]
pub struct EncoderInput {
    /// Stable ABI values: VP8=0, VP9=1, AV1=2, H264=3, H265=4, unknown=5.
    pub codec: i32,
    pub width: i32,
    pub height: i32,
    /// bit 0: GDI capture; bit 1: portable service; bit 2: GPU adapter available.
    pub flags: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyData {
    schema: u32,
    remove: Vec<String>,
}

pub enum EncoderPolicy {
    Data(u8),
    Wasm { engine: Engine, module: Module },
}

impl EncoderPolicy {
    fn data(bytes: &[u8]) -> Result<Self> {
        let policy: PolicyData = serde_json::from_slice(bytes)?;
        if policy.schema != 1 {
            return Err("unsupported encoder policy schema".into());
        }
        let mut mask = 0;
        for name in policy.remove {
            let bit = match name.as_str() {
                "vram" => 1,
                "hwram" => 2,
                _ => return Err("encoder policy may only remove hardware providers".into()),
            };
            if mask & bit != 0 {
                return Err("duplicate encoder provider".into());
            }
            mask |= bit;
        }
        Ok(Self::Data(mask))
    }

    fn wasm(bytes: &[u8]) -> Result<Self> {
        if !bytes.starts_with(b"\0asm") || bytes.len() > 256 * 1024 {
            return Err("plugin must be a Wasm binary no larger than 256 KiB".into());
        }
        let mut config = Config::default();
        config
            .consume_fuel(true)
            .allow_start_fn(false)
            .set_max_recursion_depth(32)
            .wasm_multi_memory(false);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes)?;
        if module.imports().next().is_some() {
            return Err("policy plugins cannot import host functions, memory, or WASI".into());
        }
        let policy = Self::Wasm { engine, module };
        // Prepare before publication to callers. Runtime traps on other inputs remain recoverable.
        for input in [
            EncoderInput::default(),
            EncoderInput {
                codec: 3,
                width: 1920,
                height: 1080,
                flags: 4,
            },
        ] {
            policy.evaluate(input)?;
        }
        Ok(policy)
    }

    pub fn evaluate(&self, input: EncoderInput) -> Result<u8> {
        match self {
            Self::Data(mask) => Ok(*mask),
            Self::Wasm { engine, module } => {
                // Fresh instances make the policy stateless and prevent cross-session leakage.
                // This runs once during encoder selection; there is no VM/lock in the frame loop.
                let limits = StoreLimitsBuilder::new()
                    .memory_size(128 * 1024)
                    .memories(1)
                    .tables(0)
                    .instances(1)
                    .trap_on_grow_failure(true)
                    .build();
                let mut store = Store::new(engine, limits);
                store.limiter(|limits| limits);
                store.set_fuel(50_000)?;
                let linker = Linker::<StoreLimits>::new(engine);
                let instance = linker.instantiate_and_start(&mut store, module)?;
                let abi = instance.get_typed_func::<(), i32>(&store, "neardesk_abi")?;
                if abi.call(&mut store, ())? != 1 {
                    return Err("unsupported policy plugin ABI".into());
                }
                let select =
                    instance.get_typed_func::<(i32, i32, i32, i32), i32>(&store, "encoder_mask")?;
                let mask = select.call(
                    &mut store,
                    (input.codec, input.width, input.height, input.flags),
                )?;
                if !(0..=3).contains(&mask) {
                    return Err("plugin attempted to remove a protected provider".into());
                }
                Ok(mask as u8)
            }
        }
    }
}

pub struct HotGeneration {
    pub digest: String,
    pub sequence: u64,
    pub version: String,
    pub component_version: String,
    policy: EncoderPolicy,
}

impl HotGeneration {
    /// This host currently implements exactly one hot capability. All other releases stay staged.
    pub fn supports(release: &VerifiedRelease) -> bool {
        let components = &release.manifest().components;
        components.len() == 1
            && components[0].id == "encoder-policy"
            && components[0].files.len() == 1
            && components[0].files[0].size <= 256 * 1024
            && matches!(
                components[0].kind,
                ComponentKind::Strategy | ComponentKind::WasmPlugin
            )
    }

    pub fn prepare(root: &Path, release: &VerifiedRelease, host_version: &str) -> Result<Self> {
        release.compatible_with(host_version, 1)?;
        if !Self::supports(release) {
            return Err("release requires capabilities not hot-loadable by this host".into());
        }
        let component = &release.manifest().components[0];
        if component.files.len() != 1 {
            return Err("encoder policy must contain exactly one artifact".into());
        }
        let file = &component.files[0];
        if file.size > 256 * 1024 {
            return Err("policy artifact exceeds size limit".into());
        }
        let path = checked_path(root, &format!("{}/{}", component.id, file.path))?;
        let bytes = crate::store::read_bounded(&path, file.size)?;
        if bytes.len() as u64 != file.size || sha256(&bytes) != file.sha256 {
            return Err("policy artifact changed after staging".into());
        }
        let policy = match component.kind {
            ComponentKind::Strategy => EncoderPolicy::data(&bytes)?,
            ComponentKind::WasmPlugin => EncoderPolicy::wasm(&bytes)?,
            ComponentKind::Host => return Err("host code cannot be loaded as a policy".into()),
        };
        Ok(Self {
            digest: release.digest().to_owned(),
            sequence: release.manifest().sequence,
            version: release.manifest().version.clone(),
            component_version: component.version.clone(),
            policy,
        })
    }

    pub fn evaluate(&self, input: EncoderInput) -> Result<u8> {
        self.policy.evaluate(input)
    }
}

/// Readers retain a complete generation for the duration of a call. Retired generations are
/// reclaimed after the last reader releases its Arc; no callback can point into unloaded code.
#[derive(Default)]
pub struct HotSlot(RwLock<Option<Arc<HotGeneration>>>);

impl HotSlot {
    pub fn snapshot(&self) -> Option<Arc<HotGeneration>> {
        self.0.read().unwrap().clone()
    }

    pub fn replace(&self, next: Option<Arc<HotGeneration>>) -> Option<Arc<HotGeneration>> {
        std::mem::replace(&mut *self.0.write().unwrap(), next)
    }

    /// Do not undo a newer generation when an older in-flight call reports a failure late.
    pub fn restore_if_current(&self, failed: u64, previous: Option<Arc<HotGeneration>>) -> bool {
        let mut current = self.0.write().unwrap();
        if current.as_ref().map(|g| g.sequence) != Some(failed) {
            return false;
        }
        *current = previous;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wasm(body: &str) -> Vec<u8> {
        wat::parse_str(format!(
            r#"(module
            (func (export "neardesk_abi") (result i32) i32.const 1)
            (func (export "encoder_mask") (param i32 i32 i32 i32) (result i32) {body}))"#
        ))
        .unwrap()
    }

    fn generation(sequence: u64, mask: i32) -> HotGeneration {
        HotGeneration {
            digest: format!("{sequence:064x}"),
            sequence,
            version: format!("1.0.{sequence}"),
            component_version: "1.0.0".into(),
            policy: EncoderPolicy::wasm(&wasm(&format!("i32.const {mask}"))).unwrap(),
        }
    }

    #[test]
    fn executes_real_code_and_keeps_old_readers_alive_across_swap() {
        let slot = HotSlot::default();
        slot.replace(Some(Arc::new(generation(1, 1))));
        let old_call = slot.snapshot().unwrap();
        let retired = slot.replace(Some(Arc::new(generation(2, 2)))).unwrap();
        let weak = Arc::downgrade(&retired);
        drop(retired);
        assert_eq!(old_call.evaluate(EncoderInput::default()).unwrap(), 1);
        assert_eq!(
            slot.snapshot()
                .unwrap()
                .evaluate(EncoderInput::default())
                .unwrap(),
            2
        );
        assert!(weak.upgrade().is_some());
        drop(old_call);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn cannot_remove_software_providers_or_exceed_execution_budget() {
        assert!(EncoderPolicy::wasm(&wasm("i32.const 4")).is_err());
        assert!(EncoderPolicy::wasm(&wasm("(loop $again br $again) i32.const 0")).is_err());
        assert!(EncoderPolicy::data(br#"{"schema":1,"remove":["vpx"]}"#).is_err());
    }

    #[test]
    fn refuses_imports_start_functions_and_excess_memory() {
        for source in [
            r#"(module (import "host" "read_file" (func)))"#,
            r#"(module (func $start) (start $start))"#,
            r#"(module (memory 100) (func (export "neardesk_abi") (result i32) i32.const 1)
                (func (export "encoder_mask") (param i32 i32 i32 i32) (result i32) i32.const 0))"#,
        ] {
            assert!(EncoderPolicy::wasm(&wat::parse_str(source).unwrap()).is_err());
        }
    }

    #[test]
    fn failed_old_call_cannot_rollback_newer_generation() {
        let slot = HotSlot::default();
        slot.replace(Some(Arc::new(generation(2, 2))));
        assert!(!slot.restore_if_current(1, None));
        assert_eq!(slot.snapshot().unwrap().sequence, 2);
        assert!(slot.restore_if_current(2, None));
        assert!(slot.snapshot().is_none());
    }
}
