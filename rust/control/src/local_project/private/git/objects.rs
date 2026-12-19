use super::{
    BTreeMap, Blob, Digest, Id, MAX_BYTES, Repository, Result, Sha1, hex, lowercase_hex, refuse,
    stamp,
};
use flate2::{Decompress, FlushDecompress, Status};
use std::io::{BufRead, BufReader};

fn loose(id: &str) -> Result<String> {
    if !lowercase_hex(id, 40) {
        return Err(refuse());
    }
    Ok(format!("objects/{}/{}", &id[..2], &id[2..]))
}

impl Repository {
    // Require one complete zlib stream (including its checksum) with no
    // trailing bytes. Bound both input and output across the whole revision.
    // Blobs can be large. Keep only their header while hashing all bytes.
    fn object(&mut self, id: &str, kind: &str, limit: u64) -> Result<Vec<u8>> {
        let path = loose(id)?;
        if !self.entries.contains_key(&path) {
            let object_id = gix_hash::ObjectId::from_hex(id.as_bytes()).map_err(|_| refuse())?;
            for pack in &self.packs {
                if let Some(data) = pack.read(&object_id, kind, limit.min(self.expanded))? {
                    self.expanded -= data.len() as u64;
                    return Ok(data);
                }
            }
            return Err(refuse());
        }
        let file = self.file(&path)?;
        let before = stamp(&file)?;
        self.compressed = self.compressed.checked_sub(before.2).ok_or_else(refuse)?;
        let mut input = BufReader::new(&file);
        let mut stream = Decompress::new(true);
        let mut hash = Sha1::new();
        let mut data = Vec::new();
        let mut buffer = [0; 16384];
        loop {
            let chunk = input.fill_buf().map_err(|_| refuse())?;
            let (start, end) = (stream.total_in(), stream.total_out());
            let status = stream
                .decompress(chunk, &mut buffer, FlushDecompress::None)
                .map_err(|_| refuse())?;
            let read = (stream.total_in() - start) as usize;
            let written = (stream.total_out() - end) as usize;
            if stream.total_out() > self.expanded.min(limit + 64) || stream.total_in() > before.2 {
                return Err(refuse());
            }
            input.consume(read);
            hash.update(&buffer[..written]);
            let retain = if kind == "blob" {
                written.min(64 - data.len())
            } else {
                written
            };
            data.extend_from_slice(&buffer[..retain]);
            if status == Status::StreamEnd {
                break;
            }
            if read == 0 && written == 0 {
                return Err(refuse());
            }
        }
        self.expanded -= stream.total_out();
        let offset = data.iter().position(|b| *b == 0).ok_or_else(refuse)? + 1;
        let len = stream.total_out() - offset as u64;
        if stream.total_in() != before.2
            || before != stamp(&file)?
            || hex(&hash.finalize()) != id
            || len > limit
            || data[..offset] != *format!("{kind} {len}\0").as_bytes()
        {
            return Err(refuse());
        }
        Ok(data.split_off(offset))
    }

    // A Git directory sorts as though its name ends with '/'. Consecutive
    // groups in the sorted working inventory are therefore already in tree
    // order. Rebuild the exact tree and cache from those names, never from
    // paths supplied by an object, and require every object on disk.
    pub(super) fn tree(
        &mut self,
        prefix: &[u8],
        entries: &[(&[u8], Blob)],
    ) -> Result<(Id, Vec<u8>)> {
        let mut body = Vec::new();
        let mut children = BTreeMap::new();
        let mut rest = entries;
        while let Some(&(path, blob)) = rest.first() {
            let relative = path.strip_prefix(prefix).ok_or_else(refuse)?;
            let (mode, name, id) = if let Some(slash) = relative.iter().position(|&b| b == b'/') {
                let name = &relative[..slash];
                let group = &path[..prefix.len() + name.len() + 1];
                let count = rest.partition_point(|(p, _)| p.starts_with(group));
                let (subtree, cache) = self.tree(group, &rest[..count])?;
                // The index cache orders subtrees by name length, then bytes.
                children.insert((name.len(), name), cache);
                rest = &rest[count..];
                (0o40000, name, subtree)
            } else {
                self.object(&hex(&blob.id), "blob", MAX_BYTES)?;
                rest = &rest[1..];
                (blob.mode, relative, blob.id)
            };
            body.extend_from_slice(format!("{mode:o} ").as_bytes());
            body.extend_from_slice(name);
            body.push(0);
            body.extend_from_slice(&id);
        }
        let mut hash = Sha1::new();
        hash.update(format!("tree {}\0", body.len()));
        hash.update(&body);
        let id: Id = hash.finalize().into();
        if self.object(&hex(&id), "tree", body.len() as u64)? != body {
            return Err(refuse());
        }
        let name = prefix
            .strip_suffix(b"/")
            .unwrap_or(prefix)
            .rsplit(|&b| b == b'/')
            .next()
            .unwrap_or_default();
        let mut cache = name.to_vec();
        cache.extend_from_slice(format!("\0{} {}\n", entries.len(), children.len()).as_bytes());
        cache.extend_from_slice(&id);
        for child in children.into_values() {
            cache.extend(child);
        }
        Ok((id, cache))
    }

    pub(super) fn commit(&mut self, head: &str, tree: &Id) -> Result<()> {
        let commit = self.object(head, "commit", 1024 * 1024)?;
        let text = std::str::from_utf8(&commit).map_err(|_| refuse())?;
        let (headers, _) = text.split_once("\n\n").ok_or_else(refuse)?;
        let mut lines = headers.split('\n').peekable();
        if lines.next() != Some(format!("tree {}", hex(tree)).as_str()) {
            return Err(refuse());
        }
        while let Some(parent) = lines.peek().and_then(|line| line.strip_prefix("parent ")) {
            if !self.entries.contains_key(&loose(parent)?)
                && !self.packs.iter().any(|pack| pack.contains(parent))
            {
                return Err(refuse());
            }
            lines.next();
        }
        for key in ["author ", "committer "] {
            let (author, time) = lines
                .next()
                .and_then(|line| line.strip_prefix(key))
                .and_then(|line| line.rsplit_once("> "))
                .ok_or_else(refuse)?;
            let (seconds, offset) = time.split_once(' ').ok_or_else(refuse)?;
            if !author.contains(" <")
                || seconds.parse::<u64>().is_err()
                || offset.len() != 5
                || !offset.starts_with(['+', '-'])
                || !offset[1..].bytes().all(|b| b.is_ascii_digit())
            {
                return Err(refuse());
            }
        }
        // The commit object identity already binds all signature bytes.
        // Accept Git's multi-line headers without invoking a signing program
        // or making a claim about the signer.
        let mut signatures = std::collections::BTreeSet::new();
        while let Some(header) = lines.next() {
            let (key, value) = header.split_once(' ').ok_or_else(refuse)?;
            if !matches!(key, "gpgsig" | "gpgsig-sha256")
                || value.is_empty()
                || !signatures.insert(key)
                || !lines.peek().is_some_and(|line| line.starts_with(' '))
            {
                return Err(refuse());
            }
            while lines.next_if(|line| line.starts_with(' ')).is_some() {}
        }
        Ok(())
    }
}
