//! Exercise the real asynchronous worker, maintenance cursor and capacity
//! admission together. Only the broker's long queue age is advanced.
use super::*;
use crate::{
    capacity::{CapacityBroker, MIN_EPOCH_SECONDS, ProcMetrics, SAMPLE_INTERVAL},
    platform::{HostClock, HostMonotonicClock, HostRandom, MonotonicClock},
    storage::builds::tests::{begin, profile, setup},
};
use std::{
    future::{Future, poll_fn},
    task::Poll,
    time::Instant,
};

#[derive(Default)]
struct QueueAge(AtomicUsize, HostMonotonicClock);

impl MonotonicClock for QueueAge {
    fn seconds(&self) -> f64 {
        self.0.load(Ordering::SeqCst) as f64 + self.1.seconds()
    }
}

async fn wait_pending<F: Future>(mut request: std::pin::Pin<&mut F>) {
    assert!(poll_fn(|cx| Poll::Ready(request.as_mut().poll(cx).is_pending())).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admitted_observations_progress_together_under_foreground_backlog() {
    run_backlog(4).await;
    run_backlog(1).await;
}

async fn run_backlog(requested_capacity: u32) {
    let (fixture, mut service, builds) = setup();
    let age = Arc::new(QueueAge::default());
    let broker = CapacityBroker::with_adapters(
        fixture.database.clone(),
        fixture.config.socket_path.clone(),
        4,
        Arc::new(HostClock),
        age.clone(),
        Arc::new(HostRandom),
        Box::new(ProcMetrics::default()),
        SAMPLE_INTERVAL,
        MIN_EPOCH_SECONDS,
    )
    .unwrap();
    service.capacity = broker.clone();
    let capacity = requested_capacity.min(broker.snapshot().unwrap().learned_capacity);
    broker.set_cap(Some(capacity), "fixture").unwrap();
    let caller = system_caller();
    let uid = caller.uid;
    let scheduler =
        Arc::new(crate::maintenance::Scheduler::new(fixture.database.clone(), 2, 8).unwrap());
    service.set_maintenance_scheduler(Arc::downgrade(&scheduler));
    let (stop, shutdown) = watch::channel(false);
    broker.register_run("holders", uid).unwrap();
    let mut occupied = Vec::new();
    for _ in 0..capacity {
        occupied.push(
            broker
                .admit_native("holders", "long-running", uid, shutdown.clone())
                .await
                .unwrap(),
        );
    }
    let mut requests = Vec::new();
    for i in 0..15 {
        requests.push(
            service
                .scan(
                    api::Scan {
                        root: None,
                        repository_id: Some("project-alpha".into()),
                        idempotency_key: format!("backlog-scan-{i}"),
                    },
                    &caller,
                )
                .unwrap(),
        );
    }
    for i in 0..23 {
        let target = builds.join(format!("cache-{i}"));
        std::fs::create_dir(&target).unwrap();
        let mut build = begin(&target, api::BuildPurpose::Reusable);
        build.run_id = format!("{:032x}", i + 1);
        service.build(build.clone(), &caller).unwrap();
        profile(&target);
        build.action = api::BuildAction::Succeeded;
        let item = service.build(build, &caller).unwrap();
        requests.push(
            service
                .revalidate(
                    api::Revalidate {
                        artifact_id: item.artifact_id,
                        expected_revision: item.revision,
                        idempotency_key: format!("backlog-target-{i}"),
                    },
                    &caller,
                )
                .unwrap(),
        );
    }
    let mut workers = tokio::task::JoinSet::new();
    for job in &requests {
        let service = service.clone();
        let signal = shutdown.clone();
        let job = job.clone();
        let mut future = Box::pin(async move { service.run_job(job, uid, signal).await });
        wait_pending(future.as_mut()).await;
        workers.spawn(future);
    }
    let mut foreground = Vec::new();
    for i in 0..112 {
        let run = format!("foreground-{i}");
        broker.register_run(&run, uid).unwrap();
        let capacity = broker.clone();
        let signal = shutdown.clone();
        let mut future =
            Box::pin(async move { capacity.admit_native(&run, "test", uid, signal).await });
        wait_pending(future.as_mut()).await;
        foreground.push(future);
    }
    assert_eq!(broker.snapshot().unwrap().waiting, 150);
    // Exactly one slot becomes available. Each foreground grant ends
    // one measured window. Keep all other long leaves active throughout.
    let mut slot = occupied.pop().unwrap();
    let mut steps = vec![];
    // A real process inventory can occupy an entire single-slot turn.
    // Allow at most one foreground admission per required step. Workers
    // that reached two steps keep competing normally, but their extra
    // work cannot hide a peer that is still waiting for its first two.
    let required = 2 * requests.len();
    let mut previous = 0;
    let mut stalled = 0;
    for (turn, leaf) in foreground.iter_mut().take(required).enumerate() {
        age.0.fetch_add(60, Ordering::SeqCst);
        let start = Instant::now();
        drop(slot);
        slot = tokio::time::timeout(Duration::from_secs(30), leaf)
            .await
            .unwrap()
            .unwrap();
        let elapsed = start.elapsed();
        steps = fixture.database.read(|c| {
            let mut query = c.prepare(
                "SELECT j.kind,j.state,COALESCE(m.attempts,0),
                    COALESCE(m.last_status,j.job_json->>'error_code',''),m.cursor#>>'{}'=j.job_id
                 FROM storage_jobs j LEFT JOIN coordinator_maintenance m ON m.job_key='storage:'||j.job_id
                 WHERE j.kind IN ('scan','revalidate') ORDER BY j.kind,j.job_id"
            )?;
            Ok(query.query_map([], |r| Ok((
                r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,u64>(2)?,
                r.get::<_,String>(3)?, r.get::<_,Option<bool>>(4)?,
            )))?.collect::<Result<Vec<_>,_>>()?)
        }).unwrap();
        for kind in ["scan", "revalidate"] {
            let mut observed = std::collections::BTreeMap::new();
            for (_, state, count, reason, _) in steps.iter().filter(|s| s.0 == kind) {
                *observed.entry((state, count, reason)).or_insert(0_u32) += 1;
            }
            eprintln!(
                "capacity={capacity} foreground=112 turn={turn} until_next={elapsed:?} {kind} steps={observed:?}"
            );
        }
        let progress: usize = steps
            .iter()
            .map(|s| match s.1.as_str() {
                "completed" | "failed" => 2,
                "running" if s.3 == "continuing" && s.4 == Some(true) => s.2.min(2) as usize,
                _ => 0,
            })
            .sum();
        stalled = if progress > previous { 0 } else { stalled + 1 };
        previous = progress;
        if progress == required || stalled == 2 {
            break;
        }
    }
    stop.send(true).unwrap();
    while let Some(done) = workers.join_next().await {
        done.unwrap();
    }
    drop(foreground);
    drop(slot);
    drop(occupied);
    scheduler.shutdown_and_join();
    assert_eq!(broker.snapshot().unwrap().active, 0);
    assert_eq!(broker.snapshot().unwrap().waiting, 0);
    assert!(
        stalled < 2,
        "two foreground grants without progress across the original observations"
    );
    assert_eq!(previous, required, "one observation monopolized the window");
    assert_eq!(steps.len(), 38);
    assert!(
        steps.iter().all(|s| s.1 == "completed"
            // These native guards run after the first cursor step. Only
            // the isolated root suite can prove complete process visibility.
            || (uid != 0 && s.0 == "revalidate" && s.1 == "failed"
                && s.3 == "process_inventory_incomplete")
            || (s.1 == "running" && s.2 >= 2 && s.3 == "continuing" && s.4 == Some(true))),
        "every admitted observation must make paced progress under load"
    );
    for request in &requests[15..] {
        let checked = service.job(&request.job_id).unwrap();
        if matches!(checked.state, api::JobState::Failed) {
            assert_eq!(checked.receipts.len(), 1);
            let receipt = &checked.receipts[0];
            assert!(receipt.removed_at_ms.is_none());
            assert_eq!(receipt.status, "blocked");
            let record = service.record(&receipt.artifact_id).unwrap();
            assert!(record.artifact.verified_at_ms.is_none());
            assert!(record.artifact.removed_at_ms.is_none());
        }
    }
}
