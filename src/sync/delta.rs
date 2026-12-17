//! Reuse verified bytes already present under the receiving sync root. File agreement,
//! publication and conflict handling still use the fixed-block manifest.
use super::{
    blocks, chunks, limits, mutation, rooted,
    scan::{FileIndexEntry, FolderIndex},
    workspace::{Mutation, WorkspacePeer},
    BLOCK_SIZE,
};
use hbb_common::{anyhow::anyhow, bail, ResultType};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs,
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    path::Path,
};

const COPY_BATCH: usize = 128;
const SHIFT_MIN_BLOCKS: usize = 8;

#[derive(Clone, Copy)]
struct Basis<'a> {
    path: &'a str,
    offset: u64,
}

pub(super) struct Catalog<'a> {
    initial: &'a FolderIndex,
    source: &'a FolderIndex,
    previous: &'a FolderIndex,
    previous_source: Option<&'a super::journal::Observation>,
    moved: Option<RenameBases<'a>>,
    blocks: Option<HashMap<&'a str, Basis<'a>>>,
}

#[derive(Default)]
struct RenameBases<'a> {
    by_id: HashMap<super::journal::Object, &'a str>,
    by_size: BTreeMap<u64, VecDeque<&'a str>>,
}

pub(super) struct Catalogs<'a> {
    local: Catalog<'a>,
    remote: Catalog<'a>,
}

impl<'a> Catalogs<'a> {
    pub fn new(local: &'a FolderIndex, remote: &'a FolderIndex, agreed: &'a FolderIndex) -> Self {
        Self {
            local: Catalog::new(local, remote, agreed, agreed.peer_observation.as_ref()),
            remote: Catalog::new(remote, local, agreed, agreed.observation.as_ref()),
        }
    }

    pub fn destination(&mut self, push: bool) -> &mut Catalog<'a> {
        if push {
            &mut self.remote
        } else {
            &mut self.local
        }
    }
}

impl<'a> Catalog<'a> {
    fn new(
        initial: &'a FolderIndex,
        source: &'a FolderIndex,
        previous: &'a FolderIndex,
        previous_source: Option<&'a super::journal::Observation>,
    ) -> Self {
        Self {
            initial,
            source,
            previous,
            previous_source,
            moved: None,
            blocks: None,
        }
    }

    fn renamed_bases(&mut self, path: &str, size: u64) -> Vec<(&'a str, u64)> {
        let moves = self.moved.get_or_insert_with(|| {
            let mut moves = RenameBases::default();
            for name in self.previous.files.keys() {
                let Some(entry) = self.initial.files.get(name) else {
                    continue;
                };
                if entry.blocks.len() < SHIFT_MIN_BLOCKS {
                    continue;
                }
                if let Some(id) = self.previous_source.and_then(|o| o.objects.get(name)) {
                    moves.by_id.entry(*id).or_insert(name);
                }
                let names = moves.by_size.entry(entry.size).or_default();
                if self.source.files.contains_key(name) {
                    names.push_back(name);
                } else {
                    names.push_front(name);
                }
            }
            moves
        });
        if let Some(name) = self
            .source
            .observation
            .as_ref()
            .and_then(|o| o.objects.get(path))
            .and_then(|id| moves.by_id.get(id))
        {
            return vec![(*name, self.initial.files[*name].size)];
        }
        // An editor can replace the inode, and a one-way sync can keep the old name.
        // Try at most two previously agreed files, preferring a missing name at equal size.
        let slack = (size / 16).max(BLOCK_SIZE as u64);
        let below = moves
            .by_size
            .range(size.saturating_sub(slack)..=size)
            .next_back();
        let above = moves
            .by_size
            .range(size.saturating_add(1)..=size.saturating_add(slack))
            .next();
        let mut sizes: Vec<_> = below.into_iter().chain(above).collect();
        sizes.sort_by_key(|(s, _)| size.abs_diff(**s));
        sizes
            .into_iter()
            .flat_map(|(s, names)| names.iter().map(move |&name| (name, *s)))
            .take(2)
            .collect()
    }

    fn lookup(&mut self) -> &mut HashMap<&'a str, Basis<'a>> {
        self.blocks.get_or_insert_with(|| {
            let mut lookup = HashMap::new();
            for (path, entry) in &self.initial.files {
                for (id, hash) in entry.blocks.iter().enumerate() {
                    lookup.entry(hash.as_str()).or_insert(Basis {
                        path,
                        offset: id as u64 * BLOCK_SIZE as u64,
                    });
                }
            }
            lookup
        })
    }

    // Newly published files can supply later transfers in the same round (also on a first sync).
    pub fn published(&mut self, path: &'a str, entry: &'a FileIndexEntry) {
        let lookup = self.lookup();
        for (id, hash) in entry.blocks.iter().enumerate() {
            lookup.insert(
                hash,
                Basis {
                    path,
                    offset: id as u64 * BLOCK_SIZE as u64,
                },
            );
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyBlock {
    source: String,
    offset: u64,
    block: usize,
    digest: String,
}

pub(super) fn decode_copies<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<CopyBlock>, D::Error> {
    struct Batch;
    impl<'de> serde::de::Visitor<'de> for Batch {
        type Value = Vec<CopyBlock>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a bounded list of sync block copies")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut copies = Vec::new();
            while let Some(copy) = seq.next_element()? {
                if copies.len() == COPY_BATCH {
                    return Err(serde::de::Error::custom("too many sync block copies"));
                }
                copies.push(copy);
            }
            Ok(copies)
        }
    }
    d.deserialize_seq(Batch)
}

pub(super) fn signatures(root: &str, path: &str, size: u64) -> ResultType<Vec<u8>> {
    let base = mutation::allowed_root_for(root, path)?;
    let file = rooted::read(base, path)?;
    if file.metadata()?.len() != size {
        bail!("sync chunk source changed");
    }
    chunks::signatures(file, size)
}

fn donor_unavailable(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::NotFound
            | ErrorKind::NotADirectory
            | ErrorKind::PermissionDenied
            | ErrorKind::IsADirectory
    )
}

fn open_donor(root: &str, source: &str) -> ResultType<Option<fs::File>> {
    let path = match mutation::target(root, source) {
        Ok(path) => path,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| donor_unavailable(e.kind())) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    match fs::symlink_metadata(&path) {
        Ok(meta) if super::paths::is_link(&meta) => bail!("invalid sync reuse source"),
        Ok(meta) if !meta.is_file() => return Ok(None),
        Ok(_) => (),
        Err(e) if donor_unavailable(e.kind()) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    match rooted::read(Path::new(root), source) {
        Ok(file) => Ok(Some(file)),
        Err(e) if donor_unavailable(e.kind()) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn copy_blocks(
    root: &str,
    path: &str,
    tag: &str,
    stage: Option<&str>,
    size: u64,
    copies: &[CopyBlock],
) -> ResultType<Vec<u8>> {
    if copies.is_empty()
        || copies.len() > COPY_BATCH
        || size.div_ceil(BLOCK_SIZE as u64) > limits::MAX_BLOCKS as u64
    {
        bail!("invalid sync reuse batch");
    }
    let target = mutation::target(root, path)?;
    let partial = mutation::checked_partial(root, &target, tag, stage)?;
    let mut output: Option<fs::File> = None;
    let mut donor = None;
    let mut previous = None;
    let mut buffer = vec![0; BLOCK_SIZE];
    let mut copied = vec![0; copies.len()];
    for (result, item) in copied.iter_mut().zip(copies) {
        let len =
            blocks::length(size, item.block).ok_or_else(|| anyhow!("invalid sync reuse block"))?;
        if item.digest.len() != 32
            || !item.digest.bytes().all(|b| b.is_ascii_hexdigit())
            || item.offset > limits::MAX_BLOCKS as u64 * BLOCK_SIZE as u64 - len as u64
        {
            bail!("invalid sync reuse range or digest");
        }
        if previous != Some(item.source.as_str()) {
            donor = open_donor(root, &item.source)?;
            previous = Some(&item.source);
        }
        let Some(file) = donor.as_mut() else { continue };
        file.seek(SeekFrom::Start(item.offset))?;
        let bytes = &mut buffer[..len];
        match file.read_exact(bytes) {
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => continue,
            result => result?,
        }
        if blocks::block_hash(bytes) == item.digest {
            let file = match &mut output {
                Some(file) => file,
                None => output.insert(rooted::Entry::staging(Path::new(root), &partial, true)?.sized_partial(size)?),
            };
            file.seek(SeekFrom::Start(item.block as u64 * BLOCK_SIZE as u64))?;
            file.write_all(bytes)?;
            *result = 1;
        }
    }
    Ok(copied)
}

// A matching variable chunk gives an offset in the old file even when bytes were
// inserted ahead of it. Probe the corresponding fixed blocks; a range extending past
// the match is only a candidate and will be checked against its own strong digest.
fn shifted_bases<'a>(
    bases: &mut [Option<Basis<'a>>],
    path: &'a str,
    incoming: u64,
    expected: u64,
    source_chunks: &[u8],
    destination_chunks: &[u8],
) -> ResultType<()> {
    let mut dest = HashMap::new();
    for c in chunks::decode(destination_chunks, expected)? {
        dest.entry((c.digest, c.len)).or_insert(c.offset);
    }
    for c in chunks::decode(source_chunks, incoming)? {
        let Some(&offset) = dest.get(&(c.digest, c.len)) else {
            continue;
        };
        let first = c.offset.div_ceil(BLOCK_SIZE as u64) as usize;
        let end = (c.offset + u64::from(c.len)).div_ceil(BLOCK_SIZE as u64) as usize;
        for id in first..end {
            let start = id as u64 * BLOCK_SIZE as u64;
            let donor = offset + (start - c.offset);
            let len = (incoming - start).min(BLOCK_SIZE as u64);
            if bases[id].is_none() && donor + len <= expected {
                bases[id] = Some(Basis {
                    path,
                    offset: donor,
                });
            }
        }
    }
    Ok(())
}

pub(super) fn stage_reused(
    peer: &mut dyn WorkspacePeer,
    catalog: &mut Catalog<'_>,
    local: &str,
    remote: &str,
    path: &str,
    incoming: &FileIndexEntry,
    expected: Option<&FileIndexEntry>,
    push: bool,
    tag: &str,
    stage: Option<&str>,
    mut lease: Option<&mut super::lease::Pair>,
) -> ResultType<Vec<bool>> {
    let mut bases: Vec<_> = incoming
        .blocks
        .iter()
        .enumerate()
        .map(|(id, hash)| {
            if expected.and_then(|entry| entry.blocks.get(id)) == Some(hash) {
                Some(Basis {
                    path,
                    offset: id as u64 * BLOCK_SIZE as u64,
                })
            } else {
                catalog.lookup().get(hash.as_str()).copied()
            }
        })
        .collect();
    let worth_scanning = |bases: &[Option<Basis<'_>>]| {
        bases
            .iter()
            .filter(|b| b.is_none())
            .nth(SHIFT_MIN_BLOCKS - 1)
            .is_some()
    };
    if worth_scanning(&bases) {
        let donors = match expected {
            Some(old) if old.blocks.len() >= SHIFT_MIN_BLOCKS => vec![(path, old.size)],
            Some(_) => Vec::new(),
            None => catalog.renamed_bases(path, incoming.size),
        };
        if !donors.is_empty() {
            let mut manifest = |is_remote: bool, name: &str, size: u64| {
                if is_remote {
                    peer.delta_reply(&Mutation::ChunkSignatures {
                        root: remote.into(),
                        path: name.into(),
                        size,
                    })
                } else {
                    signatures(local, name, size)
                }
            };
            let source = manifest(!push, path, incoming.size)?;
            for (donor, size) in donors {
                let dest = match manifest(push, donor, size) {
                    Ok(data) => data,
                    // An alternate donor is only a hint. Literal reads and publication
                    // retain their own source and destination checks.
                    Err(_) if donor != path => continue,
                    Err(e) => return Err(e),
                };
                shifted_bases(&mut bases, donor, incoming.size, size, &source, &dest)?;
                if !worth_scanning(&bases) {
                    break;
                }
            }
        }
    }
    let mut reused = vec![false; bases.len()];
    let mut candidates = bases.into_iter().enumerate().filter_map(|(block, basis)| {
        basis.map(|b| CopyBlock {
            source: b.path.to_owned(),
            offset: b.offset,
            block,
            digest: incoming.blocks[block].clone(),
        })
    });
    loop {
        let copies: Vec<_> = candidates.by_ref().take(COPY_BATCH).collect();
        if copies.is_empty() {
            break;
        }
        if !peer.connected() {
            bail!("file connection closed during sync reuse");
        }
        if let Some(pair) = lease.as_deref_mut() {
            pair.renew(peer)?;
        }
        let ids: Vec<_> = copies.iter().map(|item| item.block).collect();
        let command = Mutation::CopyBlocks {
            root: (if push { remote } else { local }).to_owned(),
            path: path.to_owned(),
            tag: tag.to_owned(),
            stage: stage.map(str::to_owned),
            size: incoming.size,
            copies,
        };
        let flags = if push {
            peer.delta_reply(&command)?
        } else {
            mutation::apply_reply(&command, &[])?
        };
        if flags.len() != ids.len() || flags.iter().any(|&flag| flag > 1) {
            bail!("invalid sync reuse reply");
        }
        let mut staged = 0;
        for (id, flag) in ids.into_iter().zip(flags) {
            if flag == 1 {
                reused[id] = true;
                staged += super::blocks::length(incoming.size, id).unwrap_or(0) as u64;
            }
        }
        if let Some(progress) = peer.transfer_progress() {
            progress.stage(staged);
        }
    }
    Ok(reused)
}
