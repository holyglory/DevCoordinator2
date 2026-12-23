use super::*;
use std::os::unix::fs::PermissionsExt;

const ID: &str = "d0123456789abcdef";
const LINKS: &str = "RequiredBy=\nBoundBy=\nConsistsOf=\nRequisiteOf=\nPropagatesStopTo=";

// Exercise the same bounded command adapter as the real harness. Every read
// and write stays under the test directory, including cgroup.events.
fn driver(base: &Path) -> SystemdCli {
    let path = base.join("fixture-manager");
    fs::create_dir(base.join("units")).unwrap();
    fs::write(
        &path,
        r#"#!/bin/sh
set -eu
cd "${0%/*}"
case "$1" in
    list-units)
        if test -f collision; then echo 'existing.slice loaded active active'; fi
        for file in units/$6; do
            if test -f "$file"; then echo "${file#units/} loaded"; fi
        done ;;
    show) cat "units/$2" ;;
    reset-failed|stop)
        echo "$1 $2" >> actions
        test ! -f hold
        rm -- "units/$2" ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    SystemdCli::with_paths(path, base.join("never-launch"), base.join("cgroup"))
}

fn slice(name: &str) -> String {
    format!(
        "Id={name}\nActiveState=active\nLoadState=loaded\nTransient=no\nFragmentPath=\nDropInPaths=\n{LINKS}\nTasksCurrent=0\nControlGroup={}\n",
        slice_path(name).display()
    )
}

fn failed(base: &Path, name: &str, leaf: &str) -> String {
    format!(
        "Id={name}\nLoadState=loaded\nActiveState=failed\nTransient=yes\nFragmentPath=/run/systemd/transient/{name}\nDropInPaths=\n{LINKS}\nUser=1000\nWorkingDirectory={}/runtime/deployments/{ID}/gen-1\nSlice={leaf}\nMainPID=0\nControlPID=0\nControlGroup=\nTasksCurrent=[not set]\n",
        base.display()
    )
}

#[test]
fn retires_failed_build_then_only_its_private_empty_slices() {
    for case in [Some("a123c456"), None] {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let fixture = FixtureUnits::reserve(driver(base), base, 1000, case).unwrap();
        let deploy = format!("{}-deploy", fixture.instance);
        let unit = format!("{deploy}-{ID}-build-g1.service");
        let leaf = format!("{deploy}-{ID}.slice");
        let files = base.join("units");
        fs::write(files.join(&unit), failed(base, &unit, &leaf)).unwrap();
        let mut hierarchy = vec![
            leaf,
            format!("{deploy}.slice"),
            format!("{}.slice", fixture.instance),
        ];
        if case.is_some() {
            hierarchy.push(format!("{}.slice", fixture.private));
        }
        let mut actions = format!("reset-failed {unit}\n");
        for name in hierarchy {
            fs::write(files.join(&name), slice(&name)).unwrap();
            let group = base
                .join("cgroup")
                .join(slice_path(&name).strip_prefix("/").unwrap());
            fs::create_dir_all(&group).unwrap();
            fs::write(group.join("cgroup.events"), "populated 0\n").unwrap();
            actions.push_str(&format!("stop {name}\n"));
        }
        let ancestor = format!("{}.slice", fixture.private.rsplit_once('-').unwrap().0);
        let reused = format!(
            "{}-{}.slice",
            fixture.private.rsplit_once('-').unwrap().0,
            std::process::id()
        );
        for other in [&ancestor, &reused] {
            fs::write(files.join(other), slice(other)).unwrap();
        }
        fs::write(base.join("failed-authority.pgdump"), "original diagnosis").unwrap();
        fixture
            .retire(fixture.inventory().unwrap(), &[(ID.to_owned(), None)])
            .unwrap();
        // A stale inventory can include an already-collected name. No
        // mutation is necessary after confirming the new inventory.
        fixture
            .retire(
                vec![unit, format!("{deploy}.slice")],
                &[(ID.to_owned(), None)],
            )
            .unwrap();
        assert_eq!(fs::read_to_string(base.join("actions")).unwrap(), actions);
        assert!(files.join(ancestor).exists() && files.join(reused).exists());
        assert_eq!(
            fs::read_to_string(base.join("failed-authority.pgdump")).unwrap(),
            "original diagnosis"
        );
    }
}

#[test]
fn rejects_an_occupied_namespace_and_a_replaced_marker() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let cli = driver(base);
    fs::write(base.join("collision"), "").unwrap();
    assert!(FixtureUnits::reserve(cli.clone(), base, 1000, None).is_err());
    fs::remove_file(base.join("collision")).unwrap();
    assert!(FixtureUnits::reserve(cli.clone(), base, 1000, None).is_err());
    let path = base.join(OWNERSHIP_MARKER);
    fs::remove_file(&path).unwrap();
    let owner = FixtureUnits::reserve(cli, base, 1000, None).unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"schema=1\n").unwrap();
    assert!(owner.check_owner().is_err());
    assert!(!base.join("actions").exists());
}

#[test]
fn refuses_live_ambiguous_and_foreign_units() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let fixture = FixtureUnits::reserve(driver(base), base, 1000, None).unwrap();
    let prefix = format!("{}-deploy", fixture.instance);
    let unit = format!("{prefix}-{ID}-build-g1.service");
    let leaf = format!("{prefix}-{ID}.slice");
    let files = base.join("units");
    let deployments = [(ID.to_owned(), None)];
    let service = failed(base, &unit, &leaf);
    for (from, to) in [
        ("MainPID=0", "MainPID=22"),
        ("ControlPID=0", "ControlPID=22"),
        ("ActiveState=failed", "ActiveState=active"),
        ("ControlGroup=", "ControlGroup=/unrelated"),
        ("Transient=yes", "Transient=no"),
        ("FragmentPath=", "FragmentPath=/etc/unit"),
        ("DropInPaths=", "DropInPaths=/etc/override"),
        ("BoundBy=", "BoundBy=foreign.service"),
        ("User=1000", "User=1001"),
        ("Slice=", "Slice=foreign-"),
        ("WorkingDirectory=", "WorkingDirectory=/elsewhere"),
        ("Id=", "Id=alias-"),
        ("LoadState=loaded", "LoadState=not-found"),
    ] {
        fs::write(files.join(&unit), service.replace(from, to)).unwrap();
        assert!(
            fixture.retire(vec![unit.clone()], &deployments).is_err(),
            "{from}"
        );
    }
    fs::write(files.join(&unit), service).unwrap();
    assert!(fixture.retire(vec![unit.clone()], &[]).is_err());
    fs::remove_file(files.join(&unit)).unwrap();
    let group = base
        .join("cgroup")
        .join(slice_path(&leaf).strip_prefix("/").unwrap());
    fs::create_dir_all(&group).unwrap();
    fs::write(group.join("cgroup.events"), "populated 0\n").unwrap();
    for (from, to) in [
        ("TasksCurrent=0", "TasksCurrent=2"),
        ("TasksCurrent=0", ""),
        ("Transient=no", "Transient=yes"),
        ("FragmentPath=", "FragmentPath=/etc/unit"),
        ("RequiredBy=", "RequiredBy=someone-else.service"),
        ("RequisiteOf=", "RequisiteOf=foreign.service"),
        ("PropagatesStopTo=", "PropagatesStopTo=other.slice"),
        ("ConsistsOf=", ""),
        ("ControlGroup=", "ControlGroup=/unrelated-"),
        ("Id=", "Id=alias-"),
    ] {
        fs::write(files.join(&leaf), slice(&leaf).replace(from, to)).unwrap();
        assert!(fixture.retire_slice(&leaf).is_err(), "{from}");
    }
    fs::write(files.join(&leaf), slice(&leaf)).unwrap();
    assert!(fixture.retire(vec![leaf.clone()], &[]).is_err());
    fs::write(group.join("cgroup.events"), "populated 1\n").unwrap();
    assert!(fixture.retire_slice(&leaf).is_err());
    assert!(!base.join("actions").exists());
}

#[test]
fn stops_only_a_bound_root_service_and_detects_a_failed_reset() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let fixture = FixtureUnits::reserve(driver(base), base, 1000, Some("abcdef01")).unwrap();
    let prefix = format!("{}-deploy-{ID}", fixture.instance);
    let leaf = format!("{prefix}.slice");
    let unit = format!("{prefix}-worker-g1.service");
    let files = base.join("units");
    let running = failed(base, &unit, &leaf)
        .replace("ActiveState=failed", "ActiveState=active")
        .replace(
            "ControlGroup=",
            &format!("ControlGroup={}/{unit}", slice_path(&leaf).display()),
        )
        .replace("MainPID=0", "MainPID=15");
    fs::write(files.join(&unit), &running).unwrap();
    let ids = [(ID.to_owned(), None)];
    assert!(fixture.retire(fixture.inventory().unwrap(), &ids).is_err());
    let incorrect = [
        ids[0].clone(),
        ("dffffffffffffffff".into(), Some(unit.clone())),
    ];
    assert!(
        fixture
            .retire(fixture.inventory().unwrap(), &incorrect)
            .is_err()
    );
    let bound = [(ID.to_owned(), Some(unit.clone()))];
    fs::write(
        files.join(&unit),
        running.replace("ControlGroup=", "ControlGroup=/unrelated"),
    )
    .unwrap();
    assert!(
        fixture
            .retire(fixture.inventory().unwrap(), &bound)
            .is_err()
    );
    assert!(!base.join("actions").exists());
    fs::write(files.join(&unit), running).unwrap();
    fixture
        .retire(fixture.inventory().unwrap(), &bound)
        .unwrap();
    assert_eq!(
        fs::read_to_string(base.join("actions")).unwrap(),
        format!("stop {unit}\n")
    );

    let shared = "devcoordinator2-tests.slice";
    let test = format!(
        "{}-w0123456789abcdef-20261222T001122Z-abcdef.service",
        fixture.unit_prefix()
    );
    fs::write(files.join(shared), slice(shared)).unwrap();
    fs::write(files.join(&test), failed(base, &test, shared)).unwrap();
    fixture.retire(fixture.inventory().unwrap(), &[]).unwrap();
    assert_eq!(
        fs::read_to_string(base.join("actions")).unwrap(),
        format!("stop {unit}\nreset-failed {test}\n")
    );
    assert!(files.join(shared).exists());

    let build = format!("{prefix}-build-g1.service");
    fs::write(files.join(&build), failed(base, &build, &leaf)).unwrap();
    fs::write(base.join("hold"), "").unwrap();
    let error = fixture
        .retire(fixture.inventory().unwrap(), &ids)
        .unwrap_err();
    assert!(error.contains(&build));
    assert!(files.join(build).exists());
}
