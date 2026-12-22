//! Two independently authenticated peers drive the actual resident, including
//! a lost local caller, competing wrapper sessions and a worker restart.
use super::*;
use devcoordinator2_worker::{TicketKey, TicketStep as Step, TransportClaim, fresh_id};

#[test]
fn verified_graphics_return_keeps_one_ticket_through_collection_and_cleanup() {
    for code in [0, 7] {
        let (temp, mut job, bytes) = fixture("nonzero");
        let root = temp.path();
        let (server, mut owner) = start(root);
        let mut wrapper = Session::open(root);
        let health = owner.call(Request::Health).health.unwrap();
        assert!(health.verified_transport_return);
        let controller = TicketKey(fresh_id().unwrap());
        let peer = TicketKey(fresh_id().unwrap());
        let claim = TransportClaim {
            id: format!("transport-{}", fresh_id().unwrap()),
            origin: job.origin.clone(),
            project: job.project.clone(),
            title: "graphics fixture".into(),
            demand: Demand {
                exclusive: vec!["gpu".into()],
                ..Default::default()
            },
        };
        let request = |key: &TicketKey, step| Request::Ticket {
            id: claim.id.clone(),
            origin: claim.origin.clone(),
            worker_id: health.worker_id.clone(),
            key: key.clone(),
            step,
        };
        let reserve = Request::ReserveTicket {
            claim: claim.clone(),
            worker_id: health.worker_id.clone(),
            controller_sha256: controller.verifier(),
            wrapper_sha256: peer.verifier(),
        };
        let visible = |reply: &Reply| {
            let text = serde_json::to_string(reply).unwrap();
            assert!(!text.contains(&controller.0) && !text.contains(&peer.0));
            assert!(!text.contains(&controller.verifier()) && !text.contains(&peer.verifier()));
        };
        let cancelled = format!("transport-{}", fresh_id().unwrap());
        let mut pending = reserve.clone();
        if let Request::ReserveTicket { claim, .. } = &mut pending {
            claim.id.clone_from(&cancelled);
        }
        assert_eq!(owner.call(pending.clone()).phase, "reserved");
        let before_handoff = |step| Request::Ticket {
            id: cancelled.clone(),
            origin: claim.origin.clone(),
            worker_id: health.worker_id.clone(),
            key: controller.clone(),
            step,
        };
        assert_eq!(
            owner.call(before_handoff(Step::CancelUnstarted)).phase,
            "cancelled"
        );
        assert!(owner.send(before_handoff(Step::Activate)).error.is_some());
        assert!(owner.send(pending).error.is_some());
        assert_eq!(owner.call(reserve.clone()).phase, "reserved");
        let state = fs::read_to_string(root.join("worker-data/transport-claims.json")).unwrap();
        assert!(!state.contains(&controller.0) && !state.contains(&peer.0));
        assert!(
            wrapper
                .send(request(&peer, Step::Preflight))
                .error
                .is_some()
        );
        assert_eq!(
            owner.call(request(&controller, Step::Activate)).phase,
            "running"
        );
        assert!(
            owner
                .send(Request::ReleaseTransport {
                    id: claim.id.clone(),
                    origin: claim.origin.clone()
                })
                .error
                .is_some()
        );
        assert!(
            wrapper
                .send(request(&controller, Step::Preflight))
                .error
                .is_some()
        );
        assert!(
            wrapper
                .send(request(&TicketKey(fresh_id().unwrap()), Step::Inspect))
                .error
                .is_some()
        );
        assert!(!format!("{:?}", request(&peer, Step::Inspect)).contains(&peer.0));
        for change_worker in [true, false] {
            let mut other = request(&peer, Step::Inspect);
            if let Request::Ticket {
                origin, worker_id, ..
            } = &mut other
            {
                if change_worker {
                    worker_id.push('x');
                } else {
                    origin.push('x');
                }
            }
            assert!(wrapper.send(other).error.is_some());
        }
        job.demand.exclusive.push("gpu".into());
        owner.submit(&job, &bytes);
        let held = |session: &mut Session| {
            let public = session.call(Request::Health);
            visible(&public);
            let queue = public.health.unwrap().queue;
            let item = queue.iter().find(|row| row.id == claim.id).unwrap();
            assert_eq!(item.phase, "running");
            assert_eq!(item.demand, claim.demand);
            assert_eq!(
                queue.iter().find(|row| row.id == job.id).unwrap().reason,
                "resource"
            );
            assert!(!root.join("starts").exists());
        };
        let preflight = wrapper.call(request(&peer, Step::Preflight));
        visible(&preflight);
        assert_eq!(preflight.ticket.unwrap(), claim);
        let others = preflight.health.unwrap().queue;
        assert_eq!(others.len(), 1);
        assert_eq!(others[0].id, job.id);
        held(&mut owner);
        assert!(
            wrapper
                .send(request(
                    &peer,
                    Step::Take {
                        demand: Demand::default()
                    }
                ))
                .error
                .is_some()
        );
        let launch = request(
            &peer,
            Step::Take {
                demand: claim.demand.clone(),
            },
        );
        let mut second = Session::open(root);
        let launches = std::thread::scope(|scope| {
            let competing = scope.spawn(|| second.call(launch.clone()).launch);
            usize::from(wrapper.call(launch.clone()).launch)
                + usize::from(competing.join().unwrap())
        });
        assert_eq!(launches, 1);
        drop(second);
        assert!(
            owner
                .send(request(&controller, Step::CancelUnstarted))
                .error
                .is_some()
        );
        let workspace = root.join("worker-data").join(&claim.id);
        fs::create_dir(&workspace).unwrap();
        let result = workspace.join("result");
        let output = format!("original evidence with exit {code}");
        fs::write(&result, &output).unwrap();
        let sha256 = digest_file(&result).unwrap();
        let publish = request(
            &peer,
            Step::Result {
                sha256: sha256.clone(),
                bytes: output.len() as u64,
                exit_code: code,
            },
        );
        let alias = root.join("other-result");
        fs::hard_link(&result, &alias).unwrap();
        assert!(wrapper.send(publish.clone()).error.is_some());
        fs::remove_file(alias).unwrap();
        wrapper.call(publish.clone());
        let received = request(
            &controller,
            Step::Received {
                sha256: sha256.clone(),
            },
        );
        let cleaned = request(
            &peer,
            Step::Cleaned {
                sha256: sha256.clone(),
            },
        );
        let release = request(&controller, Step::Release);
        assert!(wrapper.send(request(&peer, Step::Release)).error.is_some());
        assert!(owner.send(release.clone()).error.is_some());
        assert!(wrapper.send(cleaned.clone()).error.is_some());
        let local = root.join("durable-local-result");
        fs::write(&local, &output[..4]).unwrap();
        let truncated = digest_file(&local).unwrap();
        assert!(
            owner
                .send(request(&controller, Step::Received { sha256: truncated }))
                .error
                .is_some()
        );
        drop(owner);
        drop(wrapper);
        drop(server);

        let (server, mut owner) = start(root);
        let mut wrapper = Session::open(root);
        held(&mut owner);
        let state = owner.call(request(&controller, Step::Inspect));
        assert_eq!(state.phase, "result");
        assert_eq!(state.exit_code, Some(code));
        assert_eq!(state.result_sha256, sha256);
        assert!(!wrapper.call(launch.clone()).launch);
        assert_eq!(wrapper.call(publish).phase, "result");
        assert!(
            wrapper
                .send(request(
                    &peer,
                    Step::Result {
                        sha256: sha256.clone(),
                        bytes: output.len() as u64,
                        exit_code: 42
                    }
                ))
                .error
                .is_some()
        );
        fs::copy(&result, &local).unwrap();
        fs::File::open(&local).unwrap().sync_all().unwrap();
        assert_eq!(digest_file(&local).unwrap(), sha256);
        for _ in 0..2 {
            assert_eq!(owner.call(received.clone()).phase, "received");
        }
        held(&mut owner);
        assert!(owner.send(release.clone()).error.is_some());
        fs::remove_file(&result).unwrap();
        assert_eq!(wrapper.call(cleaned.clone()).phase, "cleaned");
        assert!(owner.send(release.clone()).error.is_some());
        held(&mut owner);
        fs::remove_dir(&workspace).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("absent"), &workspace).unwrap();
            assert!(owner.send(release.clone()).error.is_some());
            fs::remove_file(&workspace).unwrap();
        }
        assert_eq!(owner.call(release.clone()).phase, "released");
        let done = owner.await_phase(&job, "complete");
        assert_eq!(
            fs::read_to_string(root.join("starts")).unwrap(),
            "started\n"
        );
        owner.call(Request::Ack {
            id: job.id.clone(),
            sha256: done.result_sha256,
        });
        drop(wrapper);
        drop(owner);
        drop(server);

        let (_server, mut owner) = start(root);
        for retry in [release, received, cleaned, launch] {
            let reply = owner.call(retry);
            assert_eq!(reply.phase, "released");
            assert_eq!(reply.exit_code, Some(code));
            assert!(!reply.launch);
        }
        assert!(owner.send(reserve).error.is_some());
        let mut reused = job.clone();
        reused.id = claim.id.clone();
        assert!(owner.send(Request::Begin { job: reused }).error.is_some());
        assert!(
            owner
                .send(Request::Transport {
                    claim: claim.clone()
                })
                .error
                .is_some()
        );
        assert!(owner.call(Request::Health).health.unwrap().queue.is_empty());
        assert_eq!(fs::read_to_string(local).unwrap(), output);
    }
}
