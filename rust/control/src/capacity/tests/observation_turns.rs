use super::*;

// Model long foreground leaves with the broker's monotonic clock. The
// matching worker test drives actual paced steps and private checkpoints.
pub(super) fn backlog(broker: &CapacityBroker, clock: &ManualMonotonic, cap: u32) {
    const JOBS: usize = 38;
    let uid = 1000;
    assert_eq!(
        broker
            .set_cap(Some(cap), "fixture")
            .unwrap()
            .effective_capacity,
        cap
    );
    broker.register_run("holders", uid).unwrap();
    let mut held = (0..cap)
        .map(|_| claim_native(broker, broker.enqueue("holders", "test", uid).unwrap()))
        .collect::<Vec<_>>();
    let foreground = |index| {
        let run = format!("foreground-{index}");
        broker.register_run(&run, uid).unwrap();
        let pending = broker.enqueue(&run, "test", uid).unwrap();
        (run, pending)
    };
    let mut leaves = (0..112).map(foreground).collect::<VecDeque<_>>();
    let mut ready = VecDeque::new();
    let ids = (0..JOBS)
        .map(|i| {
            let run = if i < 15 {
                format!("scan-{i}")
            } else {
                format!("check-{i}")
            };
            broker.register_observation(&run, uid).unwrap();
            assert!(broker.register_run(&run, uid).is_err());
            assert!(broker.enqueue_request(&run, "storage", uid, false).is_err());
            ready.push_back((i, broker.enqueue(&run, "storage", uid).unwrap()));
            run
        })
        .collect::<Vec<_>>();
    let snapshot = broker.snapshot().unwrap();
    assert_eq!((snapshot.active, snapshot.waiting), (cap, 150));

    // The full foreground queue was present before the first observation.
    // Once aged, all share the released slot. Requesting the same ID again
    // must not jump over a smaller peer or reset the original turn.
    let mut slot = held.pop().unwrap();
    let mut pacing: VecDeque<(usize, u64)> = VecDeque::new();
    let mut counts = [0; JOBS];
    let mut sequence = 0;
    let per_turn = if cap == 1 { 80 } else { MAX_OBSERVATION_GRANTS };
    for frame in 0..3 {
        clock.advance(60);
        let start = clock.seconds();
        let deadline = start + if cap == 1 { 2.0 } else { 8.0 };
        drop(slot);
        for _ in 0..per_turn {
            let at = clock.0.load(Ordering::SeqCst);
            while pacing.front().is_some_and(|(_, due)| *due <= at) {
                let (i, _) = pacing.pop_front().unwrap();
                ready.push_back((i, broker.enqueue(&ids[i], "storage", uid).unwrap()));
            }
            let (index, request) = ready.pop_front().unwrap();
            assert_eq!(index, sequence % JOBS);
            let permit = claim_native(broker, request);
            let id = permit.ownership.permit_id.as_ref().unwrap();
            {
                let active = broker.state().unwrap();
                assert_eq!(active.local_active(), cap as usize);
                assert_eq!(active.active[id].run_id, ids[index]);
                let turn = active.active[id].paced_turn.unwrap();
                assert_eq!(turn.class, NativeClass::Observation);
                assert_eq!(turn.deadline, deadline);
            }
            sequence += 1;
            counts[index] += 1;
            let end = clock.0.fetch_add(25, Ordering::SeqCst) + 25;
            permit.finish_step();
            pacing.push_back((index, end + 100));
        }
        let (run, pending) = leaves.pop_front().unwrap();
        assert_eq!(run, format!("foreground-{frame}"));
        slot = claim_native(broker, pending);
        assert!(clock.seconds() <= deadline);
        leaves.push_back(foreground(112 + frame));
    }
    let minimum = *counts.iter().min().unwrap();
    let maximum = *counts.iter().max().unwrap();
    eprintln!(
        "capacity={cap} waiting_foreground=112 foreground_grants=3 observation_grants={sequence} per_job={minimum}..={maximum} first_rotation_ms={}",
        JOBS * 25
    );
    assert!(minimum >= 6 && maximum - minimum <= 1);
    for (_, pending) in ready {
        broker.cancel_pending(pending).unwrap();
    }
    for id in ids {
        broker.unregister_run(&id).unwrap();
    }
    for (_, pending) in leaves {
        broker.cancel_pending(pending).unwrap();
    }
    drop(slot);
    drop(held);
    for i in 0..115 {
        broker.unregister_run(&format!("foreground-{i}")).unwrap();
    }
    broker.unregister_run("holders").unwrap();
    assert!(broker.state().unwrap().round_robin.is_empty());
    assert_eq!(broker.snapshot().unwrap().active, 0);
}

pub(super) async fn preemption(broker: &CapacityBroker, clock: &ManualMonotonic) {
    let uid = 1000;
    broker.set_cap(Some(2), "fixture").unwrap();
    broker.register_run("regular", uid).unwrap();
    broker.register_observation("inventory", uid).unwrap();
    broker.register_observation("target", uid).unwrap();
    let observe = |run| broker.enqueue(run, "storage", uid).unwrap();
    let foreground = || broker.enqueue("regular", "test", uid).unwrap();
    // Fresh idle work has no extra turn. Guard a single delayed request
    // with an ordinary permit and let maintenance pace it.
    assert!(!claim_native(broker, observe("inventory")).can_continue());
    // Completing a test on a different slot cannot entitle successive
    // observation owners to chain another full turn onto this one.
    broker.register_run("second", uid).unwrap();
    let occupied = claim_native(broker, foreground());
    let concurrent = claim_native(broker, foreground());
    let peer = foreground();
    let ordinary = broker.enqueue("second", "test", uid).unwrap();
    let aged = observe("inventory");
    let another = observe("target");
    clock.advance(60);
    drop(occupied);
    let first = claim_native(broker, aged);
    drop(concurrent);
    let peer = claim_native(broker, peer);
    clock.advance(8);
    first.finish_step();
    assert!(
        matches!(
            broker.take_outcome(another).unwrap(),
            Some(PendingOutcome::Waiting)
        ),
        "concurrent foreground release renewed an exhausted observation turn"
    );
    drop(claim_native(broker, ordinary));
    drop(claim_native(broker, another));
    drop(peer);
    broker.unregister_run("second").unwrap();
    let held = claim_native(broker, foreground());
    let slot = claim_native(broker, foreground());
    let regular = foreground();
    let scan = observe("inventory");
    clock.advance(3);
    broker.register_checkout_review("review", uid).unwrap();
    let review = observe("review");
    clock.advance(12);
    drop(slot);
    let permit = claim_native(broker, scan);
    let (stop, mut shutdown) = watch::channel(false);
    let permit = permit.after_step(&mut shutdown).await.unwrap();
    clock.advance(3);
    assert!(
        !permit.can_continue(),
        "overdue review must preempt observation"
    );
    let next = observe("target");
    permit.finish_step();
    let permit = claim_native(broker, review);
    assert!(permit.can_continue());
    broker
        .register_expiring_cleanup("urgent", uid, Duration::from_secs(60))
        .unwrap();
    let urgent = observe("urgent");
    assert!(!permit.can_continue());
    drop(permit);
    drop(claim_native(broker, urgent));
    let regular = claim_native(broker, regular);
    clock.advance(60);
    drop(regular);
    let permit = claim_native(broker, next);
    assert!(permit.can_continue());
    let scan = observe("inventory");
    let regular = foreground();
    broker.set_cap(Some(1), "fixture").unwrap();
    assert!(!permit.can_continue());
    permit.finish_step();
    assert!(matches!(
        broker.take_outcome(scan).unwrap(),
        Some(PendingOutcome::Waiting)
    ));
    broker.record_sample(Some(20.0), Some(91.0));
    broker.set_cap(Some(2), "fixture").unwrap();
    assert!(broker.snapshot().unwrap().paused);
    assert_eq!(broker.snapshot().unwrap().active, 1);
    broker.record_sample(Some(20.0), Some(20.0));
    broker.record_sample(Some(20.0), Some(20.0));
    let scan = claim_native(broker, scan);
    assert!(!scan.can_continue(), "revoked turn must not transfer");
    drop(scan);
    let fg = claim_native(broker, regular);
    let request = observe("target");
    clock.advance(60);
    drop(fg);
    let target = claim_native(broker, request);
    assert!(target.can_continue());
    stop.send(true).unwrap();
    assert!(target.after_step(&mut shutdown).await.is_none());
    drop(held);
    for id in ["inventory", "target", "review", "urgent", "regular"] {
        broker.unregister_run(id).unwrap();
    }
    assert_eq!(broker.snapshot().unwrap().waiting, 0);
    assert_eq!(broker.snapshot().unwrap().active, 0);
}
