//! Exercise actual check processes in the private instance. Observe the kernel's
//! scheduling mask independently of the daemon's topology and status code.

use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;

type Cpus = BTreeSet<usize>;

struct Check {
    socket: UnixStream,
    pid: libc::pid_t,
}

impl Check {
    fn ready(listener: &UnixListener) -> Result<Self, String> {
        let socket = await_database_case(listener)?;
        let mut peer = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut size = size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: socket is live and both output buffers have the stated sizes.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut peer).cast(),
                &mut size,
            )
        };
        ensure!(
            result == 0 && size as usize == size_of::<libc::ucred>() && peer.pid > 0,
            "could not identify the check process"
        );
        Ok(Self {
            socket,
            pid: peer.pid,
        })
    }

    fn cpus(&self) -> Result<Cpus, String> {
        let mut mask = std::mem::MaybeUninit::<libc::cpu_set_t>::zeroed();
        // SAFETY: mask has space for cpu_set_t. Inspect only initialized bits
        // after sched_getaffinity succeeds, within the CPU_SETSIZE bound.
        unsafe {
            if libc::sched_getaffinity(self.pid, size_of::<libc::cpu_set_t>(), mask.as_mut_ptr())
                != 0
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let mask = mask.assume_init();
            Ok((0..libc::CPU_SETSIZE as usize)
                .filter(|&cpu| libc::CPU_ISSET(cpu, &mask))
                .collect())
        }
    }

    fn finish(mut self) -> Result<(), String> {
        self.socket.write_all(b"1").map_err(|e| e.to_string())
    }
}

fn cores(cpus: &Cpus) -> Result<BTreeSet<String>, String> {
    cpus.iter()
        .map(|cpu| {
            let path = format!("/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list");
            fs::read_to_string(path).map_err(|e| e.to_string())
        })
        .collect()
}

fn restore(ordinary: &Check, all: &Cpus) -> Result<(), String> {
    wait_for_value(
        "ordinary CPU access after the measured check",
        Duration::from_secs(10),
        || Ok((ordinary.cpus()? == *all).then_some(Value::Null)),
    )?;
    Ok(())
}

pub(super) fn exercise(world: &mut World) -> Result<(), String> {
    let (listener, gate) = database_case_gate(world)?;
    let command = fixture_command(
        world,
        &["hold-socket", gate.to_str().ok_or("invalid path")?],
    );
    let mut config = unit_config(&command, Some(120))?;
    config.push_str("[test.complete]\ntimeout_seconds=120\n");
    for (name, requires) in [
        ("prepare", &[][..]),
        ("measure", &["prepare"][..]),
        ("report", &["measure"][..]),
    ] {
        config.push_str(&check_toml(name, &command, &[], requires, "process", &[])?);
    }
    // Hold a real process inside a check that will then return a failure.
    let mut fail = vec![
        "/bin/sh".into(),
        "-c".into(),
        r#""$@" && exit 7"#.into(),
        "fixture".into(),
    ];
    fail.extend(command);
    config.push_str(&format!("[test.fail]\ntimeout_seconds=120\n[[test.fail.check]]\nname='exit'\ntier='release'\ncommand={}\n",command_json(&fail)?));
    world.write_config(&config)?;
    world.git(&["add", "."])?;
    world.git(&["commit", "-qm", "held checks for CPU reservation"])?;
    let sibling = |name| -> Result<PathBuf, String> {
        let path = world.base.join(name);
        fs::create_dir(&path).map_err(|e| e.to_string())?;
        chown_path(&path, world.harness.caller_uid, world.harness.caller_gid)?;
        world.git(&[
            "worktree",
            "add",
            "--detach",
            path.to_str().ok_or("invalid worktree")?,
            "HEAD",
        ])?;
        Ok(path)
    };
    let measured = sibling("measured")?;
    let late = sibling("late")?;
    let ordinary_run = world.start_fresh(json!({"path":world.repo,"test":"unit"}), None)?;
    let ordinary = Check::ready(&listener)?;
    let all = ordinary.cpus()?;
    let available = cores(&all)?;
    let params = json!({"path":measured,"test":"complete","timed_checks":["measure"]});
    let run = world.start_fresh(params, None)?;
    let prepare = Check::ready(&listener)?;
    ensure!(
        prepare.cpus()? == all && ordinary.cpus()? == all,
        "reserved cores before the timed check"
    );
    prepare.finish()?;
    let deadline = Duration::from_secs(30);
    let id = test_run_id(&run)?;
    if available.len() <= 4 {
        world.wait_status_for(&measured, Some(id), &["failed"], deadline)?;
        restore(&ordinary, &all)?;
    } else {
        let measure = Check::ready(&listener)?;
        let timed = measure.cpus()?;
        let other = ordinary.cpus()?;
        ensure!(
            cores(&timed)?.len() == 4
                && cores(&timed)?.is_disjoint(&cores(&other)?)
                && !other.is_empty()
                && (&timed | &other) == all,
            "measured and ordinary CPU access did not split whole cores: {:?} / {:?} of {:?}",
            timed,
            other,
            all
        );
        world.measurements.insert(
            "reserved_physical_cores".into(),
            cores(&timed)?.len() as u128,
        );
        world.measurements.insert(
            "ordinary_physical_cores".into(),
            cores(&other)?.len() as u128,
        );
        let late_run = world.start_fresh(json!({"path":late,"test":"unit"}), None)?;
        let newcomer = Check::ready(&listener)?;
        ensure!(
            newcomer.cpus()? == other,
            "late arrival escaped the reservation"
        );
        measure.finish()?;
        let report = Check::ready(&listener)?;
        restore(&ordinary, &all)?;
        restore(&newcomer, &all)?;
        restore(&report, &all)?;
        report.finish()?;
        world.wait_status_for(&measured, Some(id), &["passed"], deadline)?;
        newcomer.finish()?;
        world.wait_status_for(&late, Some(test_run_id(&late_run)?), &["passed"], deadline)?;

        let cancel = world.start_fresh(
            json!({"path":measured,"test":"unit","timed_checks":["main"]}),
            Some(id),
        )?;
        let held = Check::ready(&listener)?;
        ensure!(
            held.cpus()? == timed && ordinary.cpus()? == other,
            "second reservation missing"
        );
        data(&world.call("test.stop", json!({"path":measured}))?)?;
        world.wait_status_for(
            &measured,
            Some(test_run_id(&cancel)?),
            &["cancelled"],
            deadline,
        )?;
        restore(&ordinary, &all)?;

        let failing = world.start_fresh(
            json!({"path":measured,"test":"fail","timed_checks":["exit"]}),
            Some(test_run_id(&cancel)?),
        )?;
        let timed_failure = Check::ready(&listener)?;
        ensure!(
            timed_failure.cpus()? == timed && ordinary.cpus()? == other,
            "failed check was not placed"
        );
        timed_failure.finish()?;
        world.wait_status_for(
            &measured,
            Some(test_run_id(&failing)?),
            &["failed"],
            deadline,
        )?;
        restore(&ordinary, &all)?;
    }
    ordinary.finish()?;
    world.wait_run_status(&ordinary_run, &["passed"], deadline)?;
    world.wait_units_empty(deadline)?;
    if available.len() > 4 {
        let crash = world.start_fresh(
            json!({"path":world.repo,"test":"unit","timed_checks":["main"]}),
            Some(test_run_id(&ordinary_run)?),
        )?;
        let active = Check::ready(&listener)?;
        ensure!(
            cores(&active.cpus()?)?.len() == 4,
            "missing reservation before restart"
        );
        world.stop_daemon(true)?;
        world.start_daemon(None, None, None)?;
        world.wait_run_status(&crash, &["interrupted"], deadline)?;
        world.wait_units_empty(deadline)?;
        let after = world.start_fresh(
            json!({"path":world.repo,"test":"unit"}),
            Some(test_run_id(&crash)?),
        )?;
        let unreserved = Check::ready(&listener)?;
        ensure!(
            unreserved.cpus()? == all,
            "CPU reservation survived restart"
        );
        unreserved.finish()?;
        world.wait_run_status(&after, &["passed"], deadline)?;
    }
    world.wait_units_empty(deadline)
}
