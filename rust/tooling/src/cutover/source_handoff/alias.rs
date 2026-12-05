//! The private transaction retains a hard link to its own symlink inode. This
//! makes both directions of the exchange recoverable after any process exit.
use super::*;
use std::io::ErrorKind;
const WITNESS: &str = "canonical-original-read-link";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OriginalReadAlias {
    device: u64,
    inode: u64,
    uid: u32,
    gid: u32,
}

impl OriginalReadAlias {
    pub(super) fn create(
        transaction: &Path,
        new: &Path,
        principal: (u32, u32),
    ) -> Result<Self, String> {
        let parent = directory(transaction)?;
        let dst = directory(new.parent().ok_or("source destination has no parent")?)?;
        if parent
            .metadata()
            .map_err(|_| "private witness directory is unavailable")?
            .dev()
            != dst
                .metadata()
                .map_err(|_| "source destination is unavailable")?
                .dev()
        {
            return Err("a continuous original source path requires a private transaction on the source filesystem".into());
        }
        rustix::fs::symlinkat(new, &parent, WITNESS)
            .map_err(|_| "cannot create the unique private source alias witness")?;
        let witness = transaction.join(WITNESS);
        std::os::unix::fs::lchown(&witness, Some(principal.0), Some(principal.1))
            .map_err(|_| "cannot assign the original source locator to its registered owner")?;
        let m =
            std::fs::symlink_metadata(&witness).map_err(|_| "source alias witness disappeared")?;
        let result = Self {
            device: m.dev(),
            inode: m.ino(),
            uid: principal.0,
            gid: principal.1,
        };
        result.require(&witness, new)?;
        parent
            .sync_all()
            .map_err(|_| "cannot sync the private source witness")?;
        Ok(result)
    }
    fn require(&self, path: &Path, new: &Path) -> Result<(), String> {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|_| "expected original source alias is missing")?;
        if !meta.is_symlink()
            || (meta.dev(), meta.ino(), meta.uid(), meta.gid())
                != (self.device, self.inode, self.uid, self.gid)
            || std::fs::read_link(path).ok().as_deref() != Some(new)
        {
            return Err(
                "original source alias no longer matches its private transaction witness".into(),
            );
        }
        Ok(())
    }
    fn exchange(a: &Path, b: &Path) -> Result<(), String> {
        let ap = directory(a.parent().ok_or("source has no parent")?)?;
        let bp = directory(b.parent().ok_or("source has no parent")?)?;
        rustix::fs::renameat_with(
            &ap,
            a.file_name().ok_or("source has no name")?,
            &bp,
            b.file_name().ok_or("destination has no name")?,
            rustix::fs::RenameFlags::EXCHANGE,
        )
        .map_err(|_| "atomic source and original read alias exchange failed")?;
        ap.sync_all()
            .and_then(|_| bp.sync_all())
            .map_err(|_| "atomic source exchange directory sync failed".into())
    }
    pub(super) fn forward(&self, transaction: &Path, old: &Path, new: &Path) -> Result<(), String> {
        self.require(&transaction.join(WITNESS), new)?;
        let from = directory(transaction)?;
        let to = directory(new.parent().ok_or("source destination has no parent")?)?;
        rustix::fs::linkat(&from,WITNESS,&to,new.file_name().ok_or("source destination has no name")?,rustix::fs::AtFlags::empty()).map_err(|_|"source destination was already present or could not receive the exact alias witness")?;
        to.sync_all()
            .map_err(|_| "cannot sync staged source alias")?;
        self.require(new, new)?;
        Self::exchange(old, new)?;
        self.require(old, new)
    }
    pub(super) fn physical<'a>(
        &self,
        old: &'a Path,
        new: &'a Path,
        identity: &str,
    ) -> Result<&'a Path, String> {
        let matches = |p: &Path| {
            OfflineSourceRelocation::physical_identity(p)
                .ok()
                .as_deref()
                == Some(identity)
        };
        if matches(old) {
            Ok(old)
        } else if matches(new) {
            self.require(old, new)?;
            Ok(new)
        } else {
            Err("original source alias and physical source cannot be proved".into())
        }
    }
    pub(super) fn restore(
        &self,
        transaction: &Path,
        old: &Path,
        new: &Path,
        identity: &str,
    ) -> Result<(), String> {
        self.require(&transaction.join(WITNESS), new)?;
        if self.physical(old, new, identity)? == new {
            Self::exchange(old, new)?;
        }
        if OfflineSourceRelocation::physical_identity(old)
            .ok()
            .as_deref()
            != Some(identity)
        {
            return Err("original source identity did not return atomically".into());
        }
        match std::fs::symlink_metadata(new) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => Err("cannot inspect the returned source alias".into()),
            Ok(_) => {
                self.require(new, new)?;
                let parent = directory(new.parent().ok_or("source has no parent")?)?;
                rustix::fs::unlinkat(
                    &parent,
                    new.file_name().ok_or("source has no name")?,
                    rustix::fs::AtFlags::empty(),
                )
                .map_err(|_| "cannot unlink the returned source alias witness")?;
                parent
                    .sync_all()
                    .map_err(|_| "cannot sync returned alias removal".into())
            }
        }
    }
}
