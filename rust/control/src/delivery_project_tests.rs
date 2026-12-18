//! Exercise the actual delivery protocol against a synthetic private project.
use super::*;

#[test]
fn no_existing_kind_can_substitute_an_in_place_open_or_accept_its_claim_inline() {
    // The artifact already has a valid retained tree, completion and release.
    // A project is neither a download nor a distributable executable.
    let mut observation = proof(Kind::Artifact);
    observation.access = "local-project://in-place".into();
    let world = World::new(Kind::Artifact, Some(observation));
    let refused = world
        .service
        .deliver(
            world.params.clone(),
            &world.caller,
            "fixture",
            FINISHED + 500,
        )
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::ParamsInvalid);
    let mut request = serde_json::to_value(&world.params).unwrap();
    request["kind"] = json!("local-project");
    let operation = devcoordinator2_api::operation("release.deliver_evidence").unwrap();
    (operation.validate_params)(&request)
        .expect("a private open needs its own governed evidence kind");
    let private: Deliver = serde_json::from_value(request.clone()).unwrap();
    for (uid, via_edge) in [(0, false), (1000, true)] {
        let caller = Caller {
            uid,
            via_edge,
            ..world.caller.clone()
        };
        assert_eq!(
            world
                .service
                .deliver(private.clone(), &caller, "fixture", FINISHED + 500)
                .unwrap_err()
                .code,
            ErrorCode::PermissionDenied
        );
    }
    assert!(
        world
            .service
            .deliver(private, &world.caller, "fixture", FINISHED + 500)
            .is_err()
    );
    request["opened"] = json!(true);
    assert!((operation.validate_params)(&request).is_err());
    let state: String = world
        .fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT status FROM releases WHERE release_id='release-alpha'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(state, "planned");
}
