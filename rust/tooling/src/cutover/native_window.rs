//! Native upgrade only. A guarded running edge cannot start a second copy, but
//! can continue proxying its last accepted routes while the writer is stopped.
use super::*;
use std::io::Write;

impl HostCutover {
    pub(super) fn bind_native_edge(&mut self) -> Result<(), String> {
        if self.authority != AuthorityKind::Postgres {
            return Ok(());
        }
        let prior = self
            .prior_edge_source
            .as_ref()
            .ok_or("native upgrade requires a verified prior edge source")?;
        let binding = |path: &Path, disallowed| {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
                .map_err(|_| "installed edge binding is unavailable")?;
            let metadata = file
                .metadata()
                .map_err(|_| "cannot inspect the installed edge binding")?;
            if !metadata.is_file()
                || metadata.uid() != self.expected_owner.0
                || metadata.mode() & disallowed != 0
                || metadata.len() > 256 * 1024
            {
                return Err("unverified installed edge binding");
            }
            std::io::read_to_string(file).map_err(|_| "cannot read the installed edge binding")
        };
        let env = binding(&self.config.edge_env, 0o027)?;
        let unit = binding(&self.config.edge_unit_path, 0o022)?;
        use install::edge_source::exact_binding as exact;
        let bound = |root: &Path| {
            exact(
                &unit,
                "ExecStart",
                &format!(
                    "/usr/bin/node {}/edge/devcoordinator2-edge.mjs",
                    root.display()
                ),
            ) && exact(
                &env,
                "EDGE_CONSOLE_DIR",
                &format!("{}/console", root.display()),
            )
        };
        if !exact(
            &env,
            "EDGE_UI_SOURCE_REVISION",
            &format!("git:{}", prior.source_commit),
        ) || !(bound(&prior.checkout)
            || (prior.source_commit == self.manifest.source_commit && bound(&prior.repository)))
        {
            maintenance::source_conflict(
                &self.config,
                self.expected_owner.0,
                &prior.source_commit,
                &self.manifest.source_commit,
                devcoordinator2_control::test_admission::installer::Observation::Gateway {},
            );
            return Err(format!(
                "the installed gateway must serve its verified release before native upgrade (installed {}, requested {}). Check install maintenance-status and wait for any active installer. Use install repair-edge-source first, then verify the running script, Console and authorized route.",
                prior.source_commit, self.manifest.source_commit
            ));
        }
        let config = &self.config;
        if let Some(edge) = self.serving_edge {
            return edge.require_same(config, self.runner.as_ref());
        }
        self.serving_edge = Some(
            ServingEdge::observe(
                &config.systemctl,
                self.runner.as_ref(),
                &config.edge_unit,
                &config.edge_unit_path,
            )?
            .ok_or("native upgrade requires a running edge")?,
        );
        Ok(())
    }

    pub(super) fn verify_native_freeze(&self) -> Result<(), String> {
        let config = &self.config;
        let runner = self.runner.as_ref();
        let owner = self.expected_owner.0;
        startup_guard::require_active(&config.transaction_dir, &config.daemon_unit, runner, owner)?;
        startup_guard::require_source_stopped(
            &config.transaction_dir,
            &config.systemctl,
            runner,
            &config.daemon_unit,
            owner,
        )?;
        startup_guard::require_active(
            &startup_guard::edge_transaction(&config.transaction_dir),
            &config.edge_unit,
            runner,
            owner,
        )?;
        self.serving_edge
            .ok_or("native freeze has no verified edge")?
            .require_same(config, runner)?;
        if let Some(ticket) = &self.cancellation {
            ticket.check()?;
        }
        Ok(())
    }

    pub(super) fn switch_native_edge(&mut self) -> Result<(), String> {
        self.verify_native_freeze()?;
        startup_guard::stop_edge(&self.config, self.runner.as_ref())?;
        self.serving_edge = None;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ServingEdge {
    pid: u32,
    started: u64,
}

impl ServingEdge {
    pub(super) fn observe(
        systemctl: &Path,
        runner: &dyn CommandRunner,
        unit: &str,
        fragment: &Path,
    ) -> Result<Option<Self>, String> {
        let output = startup_guard::command(
            runner,
            systemctl,
            [
                "show",
                "--property=Id",
                "--property=FragmentPath",
                "--property=LoadState",
                "--property=ActiveState",
                "--property=MainPID",
                "--property=ExecMainStartTimestampMonotonic",
                unit,
            ]
            .map(OsString::from)
            .to_vec(),
        )?;
        let values = output
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect::<std::collections::BTreeMap<_, _>>();
        if values.get("Id") != Some(&unit)
            || values.get("FragmentPath").copied() != fragment.to_str()
            || values.get("LoadState") != Some(&"loaded")
        {
            return Err("native upgrade cannot verify the installed edge unit".into());
        }
        let pid = values.get("MainPID").and_then(|v| v.parse::<u32>().ok());
        if pid == Some(0)
            && matches!(
                values.get("ActiveState"),
                Some(&"inactive") | Some(&"failed")
            )
        {
            return Ok(None);
        }
        let started = values
            .get("ExecMainStartTimestampMonotonic")
            .and_then(|v| v.parse::<u64>().ok());
        match (values.get("ActiveState"), pid, started) {
            (Some(&"active"), Some(pid), Some(started)) if pid > 0 && started > 0 => {
                Ok(Some(Self { pid, started }))
            }
            _ => Err("native upgrade cannot verify the running edge process".into()),
        }
    }

    pub(super) fn require_same(
        self,
        config: &HostCutoverConfig,
        runner: &dyn CommandRunner,
    ) -> Result<(), String> {
        if Self::observe(
            &config.systemctl,
            runner,
            &config.edge_unit,
            &config.edge_unit_path,
        )? != Some(self)
        {
            return Err(
                "the guarded edge stopped or changed identity during native verification".into(),
            );
        }
        Ok(())
    }
}

pub(super) const AVAILABLE: &str = "cancel-before-migration.available";
pub(super) const REQUESTED: &str = "cancel-before-migration.requested";
const CLOSED: &str = "cancel-before-migration.closed";

/// The owner and installer race for one directory entry. Keep the original file
/// open so a copied, stale, hard-linked or replaced ticket cannot win the race.
pub(super) struct Cancellation {
    transaction: PathBuf,
    ticket: File,
    owner: u32,
    expected: Value,
}

impl Cancellation {
    pub(super) fn issue(transaction: &Path, commit: &str, owner: u32) -> Result<Self, String> {
        for name in [AVAILABLE, REQUESTED, CLOSED] {
            if startup_guard::exists(&transaction.join(name))? {
                return Err("native cancellation ticket already exists in this transaction".into());
            }
        }
        let expected = serde_json::json!({"schema":1,"transaction":transaction,
            "candidate_commit":commit,"nonce":random_hex(24)?});
        let mut ticket = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(transaction.join(AVAILABLE))
            .map_err(|_| "cannot issue a private native cancellation ticket")?;
        serde_json::to_writer(&mut ticket, &expected)
            .map_err(|_| "cannot encode the native cancellation ticket")?;
        ticket
            .flush()
            .and_then(|()| ticket.sync_all())
            .and_then(|()| File::open(transaction)?.sync_all())
            .map_err(|_| "cannot persist the native cancellation ticket")?;
        Ok(Self {
            transaction: transaction.to_owned(),
            ticket,
            owner,
            expected,
        })
    }

    fn validate(&self, name: &str) -> Result<(), String> {
        let path = self.transaction.join(name);
        let original = self
            .ticket
            .metadata()
            .map_err(|_| "native cancellation ticket is unavailable")?;
        let actual = path
            .symlink_metadata()
            .map_err(|_| "native cancellation ticket is missing")?;
        if !actual.is_file()
            || actual.nlink() != 1
            || (actual.dev(), actual.ino()) != (original.dev(), original.ino())
            || actual.mode() & 0o7777 != 0o600
            || finalize::private(&path, self.owner)? != self.expected
        {
            return Err("native cancellation ticket is foreign, duplicated or changed".into());
        }
        for other in [AVAILABLE, REQUESTED, CLOSED] {
            if other != name && startup_guard::exists(&self.transaction.join(other))? {
                return Err("native cancellation ticket is duplicated".into());
            }
        }
        Ok(())
    }

    fn cancelled(&self) -> Result<(), String> {
        self.validate(REQUESTED)?;
        Err("native upgrade cancelled before migration".into())
    }

    pub(super) fn check(&self) -> Result<(), String> {
        if startup_guard::exists(&self.transaction.join(REQUESTED))? {
            self.cancelled()
        } else {
            Ok(())
        }
    }

    pub(super) fn close(&self) -> Result<(), String> {
        let directory = File::open(&self.transaction)
            .map_err(|_| "native cancellation directory is unavailable")?;
        match unix_fs::renameat_with(
            &directory,
            AVAILABLE,
            &directory,
            CLOSED,
            unix_fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {
                directory
                    .sync_all()
                    .map_err(|_| "cannot persist the native migration boundary")?;
                self.validate(CLOSED)
            }
            Err(rustix::io::Errno::NOENT) => self.cancelled(),
            Err(_) => {
                Err("cannot close native cancellation without replacing existing evidence".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket_in(root: &Path) -> Cancellation {
        Cancellation::issue(root, &"a".repeat(40), root.metadata().unwrap().uid()).unwrap()
    }

    fn request(directory: &File) -> rustix::io::Result<()> {
        unix_fs::renameat_with(
            directory,
            AVAILABLE,
            directory,
            REQUESTED,
            unix_fs::RenameFlags::NOREPLACE,
        )
    }

    #[test]
    fn only_one_of_cancellation_and_migration_can_consume_the_live_ticket() {
        use std::sync::Barrier;
        let issued = tempfile::tempdir().unwrap();
        let ticket = ticket_in(issued.path());
        let directory = File::open(issued.path()).unwrap();
        request(&directory).unwrap();
        assert!(
            ticket
                .close()
                .unwrap_err()
                .contains("cancelled before migration")
        );
        assert_eq!(request(&directory), Err(rustix::io::Errno::NOENT));

        let promoted = tempfile::tempdir().unwrap();
        let ticket = ticket_in(promoted.path());
        let directory = File::open(promoted.path()).unwrap();
        ticket.close().unwrap();
        assert_eq!(request(&directory), Err(rustix::io::Errno::NOENT));
        assert!(ticket.close().is_err());
        assert!(!promoted.path().join(REQUESTED).exists());

        // Race the same two renames used at the promotion boundary.
        for _ in 0..8 {
            let root = tempfile::tempdir().unwrap();
            let ticket = ticket_in(root.path());
            let directory = File::open(root.path()).unwrap();
            let barrier = Barrier::new(2);
            std::thread::scope(|scope| {
                let owner = scope.spawn(|| {
                    barrier.wait();
                    request(&directory)
                });
                barrier.wait();
                let promotion = ticket.close();
                match owner.join().unwrap() {
                    Ok(()) => {
                        assert!(
                            promotion
                                .unwrap_err()
                                .contains("cancelled before migration")
                        );
                        assert!(root.path().join(REQUESTED).is_file());
                        assert!(!root.path().join(CLOSED).exists());
                    }
                    Err(error) => {
                        assert_eq!(error, rustix::io::Errno::NOENT);
                        promotion.unwrap();
                        assert!(root.path().join(CLOSED).is_file());
                        assert!(!root.path().join(REQUESTED).exists());
                    }
                }
            });
        }
    }

    #[test]
    fn replaced_stale_or_duplicated_tickets_neither_cancel_nor_promote() {
        for tamper in [
            "copy",
            "duplicate",
            "link",
            "stale",
            "changed",
            "mode",
            "foreign",
            "closed",
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut ticket = ticket_in(root.path());
            let available = root.path().join(AVAILABLE);
            let requested = root.path().join(REQUESTED);
            let closed = root.path().join(CLOSED);
            match tamper {
                "copy" => {
                    std::fs::copy(&available, &requested).unwrap();
                    std::fs::remove_file(&available).unwrap();
                }
                "duplicate" => {
                    std::fs::copy(&available, &requested).unwrap();
                }
                "link" => std::fs::hard_link(&available, &requested).unwrap(),
                "stale" => {
                    let other = tempfile::tempdir().unwrap();
                    let _old = ticket_in(other.path());
                    std::fs::rename(other.path().join(AVAILABLE), &requested).unwrap();
                    std::fs::remove_file(&available).unwrap();
                }
                "changed" => {
                    std::fs::rename(&available, &requested).unwrap();
                    std::fs::write(&requested, b"{}").unwrap();
                }
                "mode" => {
                    std::fs::rename(&available, &requested).unwrap();
                    std::fs::set_permissions(&requested, std::fs::Permissions::from_mode(0o644))
                        .unwrap();
                }
                "foreign" => {
                    std::fs::rename(&available, &requested).unwrap();
                    ticket.owner ^= 1;
                }
                "closed" => std::fs::write(&closed, b"preserve").unwrap(),
                _ => unreachable!(),
            }
            if requested.exists() {
                assert!(
                    !ticket
                        .check()
                        .unwrap_err()
                        .contains("cancelled before migration"),
                    "{tamper}"
                );
            }
            assert!(
                !ticket
                    .close()
                    .unwrap_err()
                    .contains("cancelled before migration"),
                "{tamper}"
            );
            if tamper == "closed" {
                assert_eq!(std::fs::read(closed).unwrap(), b"preserve");
            }
            assert!(Cancellation::issue(root.path(), &"a".repeat(40), ticket.owner).is_err());
        }
    }
}
