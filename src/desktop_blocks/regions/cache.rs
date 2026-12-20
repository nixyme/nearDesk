//! Per-display, per-generation history. Only literals enter the dictionary.
//! A reference is a wire location, never a hash of potentially different pixels.
use super::super::{rect, DesktopBlock, DesktopBlocks, MAX_TILES};
use hbb_common::{anyhow::anyhow, bail, bytes::Bytes, ResultType};
use std::collections::{HashMap, VecDeque};

const INDEX_BITS: usize = 10;
const _: () = assert!(MAX_TILES <= 1 << INDEX_BITS);
const INDEX_MASK: u64 = (1 << INDEX_BITS) - 1;
pub(crate) const MAX_TRANSACTION: u64 = u64::MAX >> INDEX_BITS;
const HISTORY_BYTES: usize = 2 * 1024 * 1024;
const HISTORY_TILES: usize = 2 * MAX_TILES;

fn key(transaction: u64, index: u32) -> u64 {
    (transaction << INDEX_BITS) | u64::from(index)
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Literal {
    width: usize,
    height: usize,
    compressed: bool,
    data: Bytes,
}

impl Literal {
    fn new(tile: &DesktopBlock, width: u32, height: u32) -> Option<Self> {
        let (_, _, width, height) = rect(tile.index as _, width as _, height as _).ok()?;
        Some(Self {
            width,
            height,
            compressed: tile.compressed,
            data: tile.data.clone(),
        })
    }
}

#[derive(Default)]
pub(crate) struct History {
    by_id: HashMap<u64, Literal>,
    by_content: HashMap<Literal, u64>,
    fifo: VecDeque<u64>,
    bytes: usize,
    committed: u64,
}

impl History {
    pub(crate) fn duplicate(&self, transaction: u64) -> bool {
        transaction <= self.committed
    }

    // Insert in wire order only after atomic application (or its receipt). A lost
    // receipt can cause a retransmission, which must not advance the eviction window.
    pub(crate) fn commit(&mut self, batch: &DesktopBlocks, sender: bool) {
        if !batch.cache_tiles || batch.transaction <= self.committed {
            return;
        }
        self.committed = batch.transaction;
        for tile in batch.blocks.iter().filter(|t| t.cache_ref == 0) {
            let Some(mut literal) = Literal::new(tile, batch.width, batch.height) else {
                continue;
            };
            let id = key(batch.transaction, tile.index);
            if sender {
                self.by_content.insert(literal.clone(), id);
            } else {
                // Do not pin a complete network message for its last surviving tile.
                literal.data = Bytes::copy_from_slice(&literal.data);
            }
            self.bytes += literal.data.len();
            self.fifo.push_back(id);
            self.by_id.insert(id, literal);
            while self.bytes > HISTORY_BYTES || self.fifo.len() > HISTORY_TILES {
                let Some(old) = self.fifo.pop_front() else {
                    break;
                };
                if let Some(entry) = self.by_id.remove(&old) {
                    self.bytes -= entry.data.len();
                    if sender && self.by_content.get(&entry) == Some(&old) {
                        self.by_content.remove(&entry);
                    }
                }
            }
        }
    }

    pub(crate) fn expand(&self, batch: &DesktopBlocks, fresh: bool) -> ResultType<DesktopBlocks> {
        let mut expanded = batch.clone();
        let mut positions = [usize::MAX; MAX_TILES];
        for (position, tile) in expanded.blocks.iter_mut().enumerate() {
            if tile.cache_ref == 0 {
                positions[tile.index as usize] = position;
                continue;
            }
            let transaction = tile.cache_ref >> INDEX_BITS;
            let index = (tile.cache_ref & INDEX_MASK) as usize;
            let source = if transaction == batch.transaction {
                // Positions are recorded only for earlier literals, never for refs.
                positions
                    .get(index)
                    .and_then(|&i| batch.blocks.get(i))
                    .and_then(|t| Literal::new(t, batch.width, batch.height))
            } else if !fresh && transaction < batch.transaction {
                self.by_id.get(&tile.cache_ref).cloned()
            } else {
                None
            }
            .ok_or_else(|| anyhow!("missing desktop tile reference"))?;
            let (_, _, w, h) = rect(tile.index as _, batch.width as _, batch.height as _)?;
            if (source.width, source.height) != (w, h) {
                bail!("desktop tile reference geometry changed");
            }
            tile.data = source.data;
            tile.compressed = source.compressed;
            tile.cache_ref = 0;
        }
        Ok(expanded)
    }
}

#[derive(Default)]
pub(super) struct InBatch(HashMap<Literal, u64>);

impl InBatch {
    pub(super) fn encode(
        &mut self,
        history: &History,
        batch: &DesktopBlocks,
        tile: &DesktopBlock,
    ) -> Option<DesktopBlock> {
        // A maximum-width varint reference with its tag costs eleven bytes.
        if !batch.cache_tiles || tile.data.len() <= 11 {
            return None;
        }
        let literal = Literal::new(tile, batch.width, batch.height)?;
        let id = self
            .0
            .get(&literal)
            .or_else(|| history.by_content.get(&literal));
        if let Some(&cache_ref) = id {
            return Some(DesktopBlock {
                index: tile.index,
                version: tile.version,
                cache_ref,
                ..Default::default()
            });
        }
        self.0.insert(literal, key(batch.transaction, tile.index));
        None
    }
}
