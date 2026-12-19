//! Git cannot reliably emit deliberately torn records. Exercise those byte
//! boundaries here in addition to the complete Git and PostgreSQL journeys.
use super::*;

#[test]
fn incomplete_or_conflicting_listings_cannot_establish_absence() {
    let head = "a".repeat(40);
    let branch = format!("refs/heads/main\0{head}\0\0\n");
    let row = format!("worktree /fixture\0HEAD {head}\0branch refs/heads/main\0\0");
    let refs = parse_refs(branch.as_bytes()).unwrap();
    let worktrees = parse_worktrees(row.as_bytes()).unwrap();
    assert!(matching_heads(&refs, &worktrees).unwrap());
    assert!(!matching_heads(&[], &worktrees).unwrap());
    let advanced = parse_refs(branch.replace(&head, &"b".repeat(40)).as_bytes()).unwrap();
    assert!(!matching_heads(&advanced, &worktrees).unwrap());
    for tail in ["", "\0", "\0\0"] {
        let broken = format!("worktree /fixture\0HEAD {head}{tail}");
        assert!(parse_worktrees(broken.as_bytes()).is_err());
    }
    for broken in [
        row.replace("HEAD ", "other "),
        row.replace("branch ", "detached\0branch "),
        row.replace("branch ", "branch refs/heads/main\0branch "),
        row.repeat(2),
        row[..row.len() - 1].to_owned(),
    ] {
        assert!(parse_worktrees(broken.as_bytes()).is_err());
    }
    assert!(parse_refs(branch.trim_end().as_bytes()).is_err());
    assert!(parse_refs(format!("{branch}refs/heads/next\0{head}\0\n").as_bytes()).is_err());
    let duplicates = parse_refs(branch.repeat(2).as_bytes()).unwrap();
    assert!(matching_heads(&duplicates, &worktrees).is_err());
    let unborn = parse_worktrees(row.replace(&head, &"0".repeat(40)).as_bytes()).unwrap();
    assert!(matching_heads(&[], &unborn).unwrap());
    assert!(!matching_heads(&refs, &unborn).unwrap());
    let detached = row.replace(
        "branch refs/heads/main",
        "detached\0locked\0prunable missing",
    );
    let old = parse_worktrees(detached.as_bytes()).unwrap();
    assert!(matching_heads(&[], &old).unwrap());
    assert!(old[0].locked && old[0].prunable);
    let bare = parse_worktrees(b"worktree /fixture\0bare\0\0").unwrap();
    assert!(bare[0].bare);
}

#[test]
fn local_ref_and_worktree_limits_are_independent() {
    use std::fmt::Write;
    let head = "a".repeat(40);
    let mut list = String::new();
    for index in 0..4096 {
        write!(list, "worktree /fixture/{index}\0HEAD {head}\0detached\0\0").unwrap();
    }
    assert_eq!(parse_worktrees(list.as_bytes()).unwrap().len(), 4096);
    write!(list, "worktree /fixture/last\0HEAD {head}\0detached\0\0").unwrap();
    assert_eq!(parse_worktrees(list.as_bytes()).unwrap().len(), 4097);
    assert_eq!(
        parse_worktrees(&vec![0; crate::repository::WORKTREE_LIST_OUTPUT_LIMIT + 1])
            .unwrap_err()
            .message,
        WORKTREE_BYTES_LIMIT
    );
    list.clear();
    for index in 0..16_384 {
        writeln!(list, "refs/heads/branch-{index}\0{head}\0\0").unwrap();
    }
    assert_eq!(parse_refs(list.as_bytes()).unwrap().len(), 16_384);
    writeln!(list, "refs/heads/last\0{head}\0\0").unwrap();
    assert_eq!(parse_refs(list.as_bytes()).unwrap().len(), 16_385);
    assert_eq!(
        parse_refs(&vec![0; GIT_AUDIT_OUTPUT_LIMIT + 1])
            .unwrap_err()
            .message,
        REF_BYTES_LIMIT
    );
}
