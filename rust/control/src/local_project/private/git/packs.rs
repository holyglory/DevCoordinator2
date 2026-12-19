//! Feed only bytes read from verified, bounded descriptors to Gitoxide.
//! No path lookup, Git process, alternate object database or mapping of
//! mutable user files is involved.
use super::{
    Cost, Digest, Limits, Repository, Result, Sha1, hex, lowercase_hex, reason, refuse, small_file,
};
use gix_hash::{Kind, ObjectId};
use gix_pack::{data, index};
use std::collections::BTreeSet;

pub(super) fn name(path: &str) -> Option<(&str, &str)> {
    let (stem, ext) = path.strip_prefix("objects/pack/pack-")?.split_once('.')?;
    (lowercase_hex(stem, 40) && matches!(ext, "idx" | "pack" | "rev" | "bitmap" | "mtimes"))
        .then_some((stem, ext))
}

pub(super) struct Pack {
    index: index::File<Vec<u8>>,
    data: data::File<Vec<u8>>,
}

impl Pack {
    pub(super) fn contains(&self, id: &str) -> bool {
        ObjectId::from_hex(id.as_bytes()).is_ok_and(|id| self.index.lookup(id).is_some())
    }

    pub(super) fn read(&self, id: &ObjectId, kind: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        let Some(position) = self.index.lookup(id) else {
            return Ok(None);
        };
        let entry = self
            .data
            .entry(self.index.pack_offset_at_index(position))
            .map_err(|_| refuse())?;
        let mut bytes = vec![];
        let outcome = self
            .data
            .decode_entry(
                entry,
                &mut bytes,
                &mut gix_zlib::Inflate::default(),
                &|base, _| {
                    self.index
                        .lookup(base)
                        .map(|pos| {
                            self.data
                                .entry(self.index.pack_offset_at_index(pos))
                                .map(data::decode::entry::ResolvedBase::InPack)
                        })
                        .transpose()
                },
                &mut gix_pack::cache::Never,
            )
            .map_err(|_| reason("A Git pack entry was invalid or exceeded the decoding budget."))?;
        let actual = Sha1::new()
            .chain_update(format!("{kind} {}\0", bytes.len()))
            .chain_update(&bytes)
            .finalize();
        if bytes.len() as u64 > limit
            || outcome.kind.as_bytes() != kind.as_bytes()
            || actual[..] != *id.as_slice()
        {
            return Err(refuse());
        }
        Ok(Some(bytes))
    }
}

fn checked_bytes(
    repo: &Repository,
    path: &str,
    limits: &Limits,
    cost: &mut Cost,
) -> Result<Vec<u8>> {
    let bound = limits.max_pack_bytes.saturating_sub(cost.pack_bytes);
    let entry = repo.entries.get(path).ok_or_else(refuse)?;
    if entry.2 > bound {
        return Err(reason(
            "The Git pack files exceed the owner profile's memory budget.",
        ));
    }
    let bytes = small_file(&repo.file(path)?, bound)?;
    cost.pack_bytes += bytes.len() as u64;
    let end = bytes.len().checked_sub(20).ok_or_else(refuse)?;
    if Sha1::digest(&bytes[..end])[..] != bytes[end..] {
        return Err(reason(
            "A Git pack or index did not match its stored checksum.",
        ));
    }
    Ok(bytes)
}

pub(super) fn load(repo: &Repository, limits: &Limits, cost: &mut Cost) -> Result<Vec<Pack>> {
    let names = repo
        .entries
        .keys()
        .filter_map(|path| name(path).map(|(stem, _)| stem))
        .collect::<BTreeSet<_>>();
    let mut packs = Vec::new();
    for stem in names {
        let index_name = format!("objects/pack/pack-{stem}.idx");
        let index_bytes = checked_bytes(repo, &index_name, limits, cost)?;
        let index = index::File::from_data(index_bytes, index_name.into(), Kind::Sha1)
            .map_err(|_| refuse())?;
        let data_name = format!("objects/pack/pack-{stem}.pack");
        let data_bytes = checked_bytes(repo, &data_name, limits, cost)?;
        let data = data::File::from_data(data_bytes, data_name.into(), Kind::Sha1)
            .map_err(|_| refuse())?
            .with_alloc_limit_bytes(Some(limits.max_pack_bytes as usize));
        if index.num_objects() != data.num_objects()
            || data.checksum() != index.pack_checksum()
            || hex(data.checksum().as_slice()) != stem
        {
            return Err(refuse());
        }
        packs.push(Pack { index, data });
    }
    Ok(packs)
}
