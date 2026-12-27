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
    set-property)
        test "$2" = --runtime
        test "$4" = "AllowedCPUs=${4#AllowedCPUs=}"
        group="cgroup$(sed -n 's/^ControlGroup=//p' "units/$3")"
        echo "$*" >> actions
        sed -i "s/^AllowedCPUs=.*/$4/" "units/$3"
        value=${4#AllowedCPUs=}
        # A busy cgroup can reject an empty mask despite manager success.
        if test -z "$value"; then exit 0; fi
        echo "$value" > "$group/cpuset.cpus"
        if test ! -f stale; then echo "$value" > "$group/cpuset.cpus.effective"; fi ;;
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

// The real acceptance path inspects the running processes. Here the same
// manager adapter can also see topologies and readback failures that we
// cannot create on the shared host.
#[test]
fn test_cpu_partition_and_release_follow_the_actual_parent_and_unit() {
    use crate::systemd::{
        SystemdError,
        cpus::{self, TestUnits},
    };
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let fixture = FixtureUnits::reserve(driver(base), base, 1000, Some("a123c456")).unwrap();
    let mut cli = fixture.systemd.clone();
    let slice = "devcoordinator2-tests.slice";
    let prefix = fixture.unit_prefix();
    let unit = crate::ids::unit_name(&prefix, "w0123456789abcdef", "20261227T234501Z-a1b2c3");
    cli.test_units = Some(TestUnits::new(&prefix, slice));
    let registration = cli.test_cpu_control().unwrap();
    let path = slice_path(slice).join(&unit);
    let group = cli.cgroup_root.join(path.strip_prefix("/").unwrap());
    fs::create_dir_all(&group).unwrap();
    let service = base.join("units").join(&unit);
    let properties = format!(
        "Id={unit}\nLoadState=loaded\nActiveState=active\nTransient=yes\nSlice={slice}\nControlGroup={}\nInvocationID=one\nAllowedCPUs=\n",
        path.display()
    );
    fs::write(&service, &properties).unwrap();
    fs::write(group.join("cgroup.events"), "populated 1").unwrap();
    fs::write(cli.cgroup_root.join("cpuset.cpus.effective"), "0-15").unwrap();
    let root = base.join("cpu");
    for cpu in 0..16 {
        let dir = root.join(format!("cpu{cpu}/topology"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("physical_package_id"), (cpu % 2).to_string()).unwrap();
        fs::write(
            dir.join("thread_siblings_list"),
            format!("{},{}", cpu % 8, cpu % 8 + 8),
        )
        .unwrap();
    }
    fs::write(root.join("online"), "0-15").unwrap();
    let partition = || cpus::partition(&cli, &unit, &root);
    // No cpuset files below the root before first activation. Two sockets
    // are interleaved, with non-adjacent siblings and a usable non-boot set.
    assert_eq!(
        partition().unwrap(),
        ("1,3,5,7,9,11,13,15".into(), "0,2,4,6,8,10,12,14".into())
    );
    let parent = group.parent().unwrap().join("cpuset.cpus.effective");
    fs::write(&parent, "0-11").unwrap();
    assert!(partition().is_err());
    fs::write(&parent, "0-14").unwrap();
    fs::write(root.join("online"), "0-13").unwrap();
    let (timed, ordinary) = partition().unwrap();
    assert_eq!(timed, "2-5,10-13");
    assert_eq!(ordinary, "0-1,6-9");
    fs::write(root.join("cpu8/topology/thread_siblings_list"), "8").unwrap();
    assert!(partition().is_err());

    let apply = || registration.set_test_cpus(&unit, &timed, "");
    let reset = || registration.set_test_cpus(&unit, "", &timed);
    let actions = base.join("actions");
    for invalid in [
        unit.replace(&prefix, "other-test"),
        unit.replace("w0123", "w*"),
        slice.to_owned(),
    ] {
        assert!(matches!(
            registration.set_test_cpus(&invalid, &timed, ""),
            Err(SystemdError::Invalid(_))
        ));
    }
    for mask in ["-3", "4-1", "1,1", "2;echo", "0-999999999", "15"] {
        assert!(matches!(
            registration.set_test_cpus(&unit, mask, ""),
            Err(SystemdError::Invalid(_))
        ));
    }
    for foreign in [
        properties.replace("Transient=yes", "Transient=no"),
        properties.replace("Slice=devcoordinator2-tests.slice", "Slice=other.slice"),
        properties.replace("ControlGroup=/", "ControlGroup=/../"),
        properties.replace("AllowedCPUs=", "AllowedCPUs=0-3"),
    ] {
        fs::write(&service, foreign).unwrap();
        assert!(matches!(apply(), Err(SystemdError::Invalid(_))));
    }
    // No registration may adopt an identical operator mask, even to restore it.
    for mask in [timed.as_str(), "0-14"] {
        fs::write(
            &service,
            properties.replace("AllowedCPUs=", &format!("AllowedCPUs={mask}")),
        )
        .unwrap();
        fs::write(group.join("cpuset.cpus"), mask).unwrap();
        fs::write(group.join("cpuset.cpus.effective"), mask).unwrap();
        assert!(matches!(apply(), Err(SystemdError::Invalid(_))));
        assert!(matches!(reset(), Err(SystemdError::Invalid(_))));
    }
    fs::remove_file(group.join("cpuset.cpus.effective")).unwrap();
    fs::write(&service, &properties).unwrap();
    // A direct operator limit also matters when systemd has no setting.
    fs::write(group.join("cpuset.cpus"), "0-2").unwrap();
    assert!(matches!(apply(), Err(SystemdError::Invalid(_))));
    assert!(!actions.exists());
    fs::remove_file(group.join("cpuset.cpus")).unwrap();
    assert!(reset().unwrap());
    assert!(apply().unwrap());
    assert!(apply().unwrap());
    assert!(registration.set_test_cpus(&unit, "", &ordinary).is_err());
    assert!(reset().unwrap());
    assert!(reset().unwrap());
    assert_eq!(
        fs::read_to_string(&actions).unwrap(),
        format!(
            "set-property --runtime {unit} AllowedCPUs={timed}\nset-property --runtime {unit} AllowedCPUs=0-14\n"
        )
    );

    // A later timed check can reuse our own verified full list, but only
    // within the same registration, invocation and effective parent.
    let other = cli.test_cpu_control().unwrap();
    assert!(matches!(
        other.set_test_cpus(&unit, &timed, ""),
        Err(SystemdError::Invalid(_))
    ));
    let restored = fs::read_to_string(&service).unwrap();
    fs::write(
        &service,
        restored.replace("InvocationID=one", "InvocationID=two"),
    )
    .unwrap();
    assert!(matches!(apply(), Err(SystemdError::Invalid(_))));
    assert!(matches!(reset(), Err(SystemdError::Invalid(_))));
    fs::write(&service, &restored).unwrap();
    fs::write(&parent, "0-13").unwrap();
    assert!(matches!(apply(), Err(SystemdError::Invalid(_))));
    fs::write(&parent, "0-14").unwrap();
    assert_eq!(fs::read_to_string(&actions).unwrap().lines().count(), 2);

    // The manager accepted a change but the kernel kept the old effective
    // mask. Signal rollback even though the manager's property matches.
    fs::write(base.join("stale"), "").unwrap();
    assert!(matches!(apply(), Err(SystemdError::Operation(_))));
    fs::remove_file(base.join("stale")).unwrap();
    assert!(reset().unwrap());
    assert!(apply().unwrap());
    fs::write(base.join("stale"), "").unwrap();
    assert!(matches!(reset(), Err(SystemdError::Operation(_))));
    // Recovery can confirm the late kernel update without a second write.
    fs::write(group.join("cpuset.cpus.effective"), "0-14").unwrap();
    assert!(reset().unwrap());
    fs::write(&service, "").unwrap();
    assert!(reset().is_err());
    fs::write(&service, format!("Id={unit}\nLoadState=not-found\n")).unwrap();
    assert!(reset().is_err());
    fs::write(group.join("cgroup.events"), "populated 0").unwrap();
    assert!(!reset().unwrap());
}
