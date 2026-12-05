use super::*;
use std::cell::Cell;

pub(super) fn generate(root: &Path, operator: &Operator) -> Result<()> {
    generate_at(root, &operator.fstab, &operator.journal.units)
}

fn generate_at(root: &Path, fstab: &Path, units: &[String; 4]) -> Result<()> {
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).map_err(|_| "cannot create fixture generator identity")?;
    let output = root.join(format!("generated-{:x}", u64::from_le_bytes(random)));
    for path in [
        &output,
        &output.join("normal"),
        &output.join("early"),
        &output.join("late"),
    ] {
        std::fs::create_dir(path).map_err(|_| "cannot create isolated generator output")?;
    }
    run(
        Path::new("/usr/lib/systemd/system-generators/systemd-fstab-generator"),
        ["normal", "early", "late"]
            .iter()
            .map(|s| output.join(s).into_os_string())
            .collect(),
        [
            (
                OsString::from("SYSTEMD_FSTAB"),
                fstab.as_os_str().to_owned(),
            ),
            (OsString::from("SYSTEMD_SYSROOT_FSTAB"), "/dev/null".into()),
        ]
        .into(),
    )?;
    let proof_path = root.join("unit-proofs.json");
    let previous: BTreeMap<String, FileProof> = if proof_path.exists() {
        serde_json::from_slice(&protected(&proof_path)?)
            .map_err(|_| "invalid fixture unit proofs")?
    } else {
        BTreeMap::new()
    };
    let mut current = BTreeMap::new();
    for unit in units {
        let destination = Path::new("/run/systemd/system").join(unit);
        if destination.exists() {
            if previous.get(unit) != Some(&file_proof(&destination)?.0) {
                return fail("fixture unit name collision or replacement");
            }
            std::fs::remove_file(&destination)
                .map_err(|_| "cannot retire exact fixture generated unit")?;
        }
        let source = output.join("normal").join(unit);
        if source.exists() {
            let (_, bytes) = file_proof(&source)?;
            current.insert(unit.clone(), create(&destination, &bytes, 0o644, None)?);
        }
    }
    if proof_path.exists() {
        std::fs::remove_file(&proof_path).map_err(|_| "cannot update fixture unit proofs")?;
    }
    create(
        &proof_path,
        &serde_json::to_vec(&current).map_err(|_| "invalid fixture proof")?,
        0o600,
        None,
    )?;
    open_directory(Path::new("/run/systemd/system"))
        .map_err(|_| "fixture unit parent unavailable")?
        .sync_all()
        .map_err(|_| "cannot sync fixture units")?;
    systemctl(&["daemon-reload"])?;
    Ok(())
}

struct Fixture {
    root: PathBuf,
    backing: PathBuf,
    root_native: Native,
    backing_native: Native,
    units: [String; 4],
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let fstab = self.root.join("fstab");
        let previous: BTreeMap<String, FileProof> = protected(&self.root.join("unit-proofs.json"))
            .ok()
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or_default();
        let mut safe = true;
        for unit in &self.units {
            let path = Path::new("/run/systemd/system").join(unit);
            if path.exists() {
                if previous.get(unit) != file_proof(&path).ok().as_ref().map(|p| &p.0) {
                    safe = false;
                    continue;
                }
                safe &= systemctl(&["stop", unit]).is_ok();
                safe &= std::fs::remove_file(&path).is_ok();
            }
        }
        let _ = systemctl(&["daemon-reload"]);
        let old = self.root.join("old/primary");
        let new = self.root.join("new/primary");
        if safe
            && no_endpoint_mounts(&old, &new).is_ok()
            && std::fs::symlink_metadata(&self.root).is_ok_and(|m| native(&m) == self.root_native)
            && std::fs::symlink_metadata(&self.backing)
                .is_ok_and(|m| native(&m) == self.backing_native)
            && std::fs::read(self.root.join("fixture-marker"))
                .is_ok_and(|b| b == self.backing.as_os_str().as_encoded_bytes())
            && std::fs::read(self.backing.join("fixture-marker"))
                .is_ok_and(|b| b == self.root.as_os_str().as_encoded_bytes())
            && fstab.starts_with(&self.root)
        {
            let _ = std::fs::remove_dir_all(&self.root);
            let _ = std::fs::remove_dir_all(&self.backing);
        } else {
            eprintln!("fixture custody retained for inspection; no unsafe cleanup attempted");
        }
    }
}

fn directory(path: &Path, mode: u32, owner: Option<(u32, u32)>) {
    std::fs::create_dir(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    if let Some((uid, gid)) = owner {
        let path = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::chown(path.as_ptr(), uid, gid) }, 0);
    }
}

fn git(path: &Path, uid: u32, gid: u32, args: &[&str]) -> String {
    let mut argv: Vec<OsString> = vec![
        format!("--reuid={uid}").into(),
        format!("--regid={gid}").into(),
        "--init-groups".into(),
        "--reset-env".into(),
        "--".into(),
        "/usr/bin/git".into(),
        "-C".into(),
        path.as_os_str().to_owned(),
        "-c".into(),
        "core.hooksPath=/dev/null".into(),
        "-c".into(),
        "core.fsmonitor=false".into(),
    ];
    argv.extend(args.iter().map(OsString::from));
    run(Path::new("/usr/bin/setpriv"), argv, BTreeMap::new()).unwrap()
}

fn receipt(request: &Request) -> Receipt {
    Receipt {
        relocation_id: "operator-fixture-only".into(),
        project_id: request.prepare.project_id.clone(),
        repository_id: request.prepare.repository_id.clone(),
        worktree_id: request.prepare.worktree_id.clone(),
        old_path: request.prepare.old_path.clone(),
        new_path: request.prepare.new_path.clone(),
        fingerprint: "operator-fixture-not-a-registry-acceptance-receipt".into(),
        method: "retarget_bind_mount".into(),
        pending_deployments: vec![],
        state: "prepared".into(),
        checkout_revision: 1,
        prepared_at: "2026-11-29T00:00:00Z".into(),
        verified_at: None,
        committed_at: None,
    }
}

#[test]
#[ignore = "root-only marker-bound real systemd/fstab-generator rehearsal; explicit non-root fixture Git UID/GID required"]
fn real_fstab_automount_retargets_restores_and_recovers_an_interrupted_rename() {
    assert_eq!(unsafe { libc::geteuid() }, 0);
    let uid: u32 = std::env::var("DC2_TEST_MOUNTED_GIT_UID")
        .unwrap()
        .parse()
        .unwrap();
    let gid: u32 = std::env::var("DC2_TEST_MOUNTED_GIT_GID")
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(uid, 0);
    assert_eq!(
        std::fs::read_link("/proc/self/ns/mnt").unwrap(),
        std::fs::read_link("/proc/1/ns/mnt").unwrap(),
        "PID1 must see the unique disposable fixture mounts"
    );
    let live_fstab = file_proof(Path::new("/etc/fstab")).unwrap().0;
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).unwrap();
    let marker = format!("dc2-bind-{:x}", u64::from_le_bytes(random));
    let root = Path::new("/var/lib").join(format!("devcoordinator2-rustint-{marker}"));
    let backing = Path::new("/dev/shm").join(&marker);
    directory(&root, 0o711, None);
    directory(&backing, 0o2770, Some((uid, gid)));
    for name in ["old", "new", "journals"] {
        directory(
            &root.join(name),
            if name == "journals" { 0o700 } else { 0o711 },
            None,
        );
    }
    directory(&root.join("siblings"), 0o2770, Some((uid, gid)));
    let old = root.join("old/primary");
    let new = root.join("new/primary");
    directory(&old, 0, None);
    create(
        &root.join("fixture-marker"),
        backing.as_os_str().as_encoded_bytes(),
        0o600,
        None,
    )
    .unwrap();
    create(
        &backing.join("fixture-marker"),
        root.as_os_str().as_encoded_bytes(),
        0o644,
        None,
    )
    .unwrap();
    let point = native(&std::fs::symlink_metadata(&old).unwrap());
    assert_ne!(point.dev, std::fs::metadata(&backing).unwrap().dev());
    git(&backing, uid, gid, &["init", "--initial-branch=main"]);
    std::fs::write(backing.join("tracked"), b"committed\n").unwrap();
    std::fs::write(backing.join(".gitignore"), b"ignored\nfixture-marker\n").unwrap();
    git(&backing, uid, gid, &["add", "tracked", ".gitignore"]);
    git(
        &backing,
        uid,
        gid,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
        ],
    );
    std::fs::write(
        backing.join("tracked"),
        b"committed\nvaluable dirty fixture data\n",
    )
    .unwrap();
    std::fs::write(backing.join("untracked"), b"preserved unpublished bytes\n").unwrap();
    std::fs::write(backing.join("ignored"), b"preserved generated bytes\n").unwrap();
    let proofs: Vec<_> = ["tracked", "untracked", "ignored"]
        .iter()
        .map(|s| file_proof(&backing.join(s)).unwrap().0)
        .collect();
    let all_units: [String; 4] = units(old.to_str().unwrap())
        .unwrap()
        .into_iter()
        .chain(units(new.to_str().unwrap()).unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let _fixture = Fixture {
        root: root.clone(),
        backing: backing.clone(),
        root_native: native(&std::fs::metadata(&root).unwrap()),
        backing_native: native(&std::fs::metadata(&backing).unwrap()),
        units: all_units.clone(),
    };
    let fstab = root.join("fstab");
    let original = format!(
        "# unrelated fixture row and spacing survive\n{}\t{}\tnone\tbind,nofail,x-systemd.automount,x-systemd.requires-mounts-for=/dev/shm\t0 0\n# retained sentinel\n",
        backing.display(),
        old.display()
    );
    create(&fstab, original.as_bytes(), 0o640, None).unwrap();
    let file = OpenOptions::new().read(true).open(&fstab).unwrap();
    let key = CString::new("user.dc2_fixture").unwrap();
    assert_eq!(
        unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                key.as_ptr(),
                b"preserved".as_ptr().cast(),
                9,
                0,
            )
        },
        0
    );
    drop(file);
    generate_at(&root, &fstab, &all_units).unwrap();
    for unit in &all_units[..2] {
        systemctl(&["start", unit]).unwrap();
    }
    assert_eq!(physical(&old).unwrap(), physical(&backing).unwrap());
    let sibling = root.join("siblings/linked");
    git(
        &old,
        uid,
        gid,
        &["worktree", "add", "--detach", sibling.to_str().unwrap()],
    );
    assert!(
        std::fs::read_to_string(sibling.join(".git"))
            .unwrap()
            .contains(old.to_str().unwrap())
    );
    let request = Request {
        prepare: Prepare {
            allow_stopped_compose_rebind: false,
            preserve_idle_test_fifos: false,
            linked_private_submodule: None,
            preserve_external_environment_reads: false,
            preserve_stopped_source_environment: false,
            retained_cwd_reader: None,
            additional_cwd_readers: Vec::new(),
            terminal_git_fixtures: None,
            retained_git_input_manifest: None,
            preserve_inactive_finite_compose: false,
            retained_project_directory: None,
            module_member_moves: None,
            project_id: "fixture".into(),
            repository_id: "fixture".into(),
            worktree_id: "fixture".into(),
            old_path: old.to_str().unwrap().into(),
            new_path: new.to_str().unwrap().into(),
            expected_checkout_revision: 1,
            idempotency_key: marker.clone(),
        },
        client: "/usr/bin/true".into(),
        backing: backing.clone(),
        git_uid: uid,
        git_gid: gid,
        mountpoint: point.clone(),
    };
    let state = Cell::new("prepared");
    let refresh = |_: &Path, request: &Request, _: &FileProof| {
        let mut value = receipt(request);
        value.state = state.get().into();
        Ok(value)
    };
    let operation = root.join("journals").join(&marker);
    let mut operator = Operator::plan(
        &operation,
        &fstab,
        Manager::Fixture(root.clone()),
        request.clone(),
        refresh,
    )
    .unwrap();
    let _lock = lock(&operation).unwrap();
    assert!(lock(&operation).is_err());
    let initial_fstab = file_proof(&fstab).unwrap().0;
    // A real changed fstab is detected before stopping the working source mount.
    let mut changed = OpenOptions::new().append(true).open(&fstab).unwrap();
    changed.write_all(b"# concurrent unrelated edit\n").unwrap();
    assert!(
        operator
            .switch(true, refresh, false)
            .unwrap_err()
            .contains("fstab changed")
    );
    changed.set_len(original.len() as u64).unwrap();
    drop(changed);
    assert_eq!(file_proof(&fstab).unwrap().0, initial_fstab);
    let error = operator.switch(true, refresh, true).unwrap_err();
    assert!(error.contains("fixture interruption"));
    assert!(!old.exists());
    assert_eq!(native(&std::fs::metadata(&new).unwrap()), point);
    assert_eq!(file_proof(&fstab).unwrap().0, initial_fstab);
    drop(operator);
    // Load only the durable journal. The resumed operation discovers the native
    // no-replace rename even though no post-rename stage was saved.
    let mut operator = Operator::load(&operation).unwrap();
    operator.fstab = fstab.clone();
    operator.manager = Manager::Fixture(root.clone());
    assert_eq!(operator.journal.stage, "forward_intent");
    directory(&old, 0, None);
    assert!(
        operator
            .switch(true, refresh, false)
            .unwrap_err()
            .contains("replaced")
    );
    std::fs::remove_dir(&old).unwrap();
    operator.move_mountpoint(true).unwrap(); // discover the durable rename without moving again
    operator.publish_fstab(true).unwrap(); // further crash window before daemon-reload
    drop(operator);
    let mut operator = Operator::load(&operation).unwrap();
    operator.fstab = fstab.clone();
    operator.manager = Manager::Fixture(root.clone());
    operator.switch(true, refresh, false).unwrap();
    assert_eq!(operator.journal.stage, "forward_ready");
    assert_eq!(physical(&new).unwrap(), physical(&backing).unwrap());
    assert!(!old.exists());
    let listing = git(&new, uid, gid, &["worktree", "list", "--porcelain"]);
    assert!(listing.contains(new.to_str().unwrap()));
    assert!(
        std::fs::read_to_string(sibling.join(".git"))
            .unwrap()
            .contains(new.to_str().unwrap())
    );
    for (name, proof) in ["tracked", "untracked", "ignored"].into_iter().zip(&proofs) {
        assert_eq!(&file_proof(&backing.join(name)).unwrap().0, proof);
    }
    state.set("committed");
    assert!(
        operator
            .switch(false, refresh, false)
            .unwrap_err()
            .contains("not pending")
    );
    assert_eq!(physical(&new).unwrap(), physical(&backing).unwrap());
    state.set("prepared");
    operator.switch(false, refresh, false).unwrap();
    operator.switch(false, refresh, false).unwrap(); // durable restore retry repairs and rechecks again
    assert_eq!(operator.journal.stage, "restored");
    assert!(!new.exists());
    assert_eq!(physical(&old).unwrap(), physical(&backing).unwrap());
    assert_eq!(std::fs::read(&fstab).unwrap(), original.as_bytes());
    let restored = file_proof(&fstab).unwrap().0;
    assert_eq!(restored.native.mode, initial_fstab.native.mode);
    assert_eq!(restored.attributes, initial_fstab.attributes);
    assert!(
        std::fs::read_to_string(sibling.join(".git"))
            .unwrap()
            .contains(old.to_str().unwrap())
    );
    for (name, proof) in ["tracked", "untracked", "ignored"].into_iter().zip(&proofs) {
        assert_eq!(&file_proof(&backing.join(name)).unwrap().0, proof);
    }
    // Separate pending operation proves post-commit cleanup cannot authorize a reverse.
    let operation2 = root.join("journals").join(format!("{marker}-second"));
    let mut operator2 = Operator::plan(
        &operation2,
        &fstab,
        Manager::Fixture(root.clone()),
        request,
        refresh,
    )
    .unwrap();
    operator2.switch(true, refresh, false).unwrap();
    state.set("committed");
    operator2.finish(refresh).unwrap();
    assert!(!operator2.journal.restore_file.exists());
    assert!(operator2.switch(false, refresh, false).is_err());
    assert_eq!(
        file_proof(Path::new("/etc/fstab")).unwrap().0,
        live_fstab,
        "the live fstab must never change"
    );
    println!(
        "passed: real generated automount forward/restore, durable rename recovery, Git pointers, source bytes/native IDs, concurrent-fstab/replaced-path/committed-state refusals; live fstab unchanged"
    );
}
