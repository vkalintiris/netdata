//! The census, tests 65 to 71: engines in one process over loopback TCP, as in
//! the relay tests, each serving the lab service to any neighbour and the
//! census to its parent, with routing tables that list the tree. Every test
//! compares the whole list of entries; every entry that is not answered, and
//! every refusal, is checked against a census in the same test in which that
//! node answers.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::manager::{node, until};
use super::relay::Engine;
use super::services::NOT_A_CHILD;
use super::*;
use crate::census::{CensusService, Version, v2};

// The tree: the top, two children under it, two leaves under each. The
// tables list nodes by machine GUID, so a child's subtree sorts after it.
const TOP: &str = "00000000-0000-4000-8000-000000000010";
const B1: &str = "00000000-0000-4000-8000-000000000020";
const L11: &str = "00000000-0000-4000-8000-000000000021";
const L12: &str = "00000000-0000-4000-8000-000000000022";
const B2: &str = "00000000-0000-4000-8000-000000000030";
const L21: &str = "00000000-0000-4000-8000-000000000031";
const L22: &str = "00000000-0000-4000-8000-000000000032";

// Two parents that stream to each other, and the child of one of them. The
// child sorts after the other parent in the tables.
const X: &str = "00000000-0000-4000-8000-000000000040";
const Y: &str = "00000000-0000-4000-8000-000000000050";
const C: &str = "00000000-0000-4000-8000-000000000060";

const WITHIN: Duration = Duration::from_secs(2);

/// One engine and its census.
struct Member {
    engine: Engine,
    census: CensusService,
}

impl Member {
    /// An engine offering the lab service to any neighbour and the census,
    /// up to `newest`, to its parent, in one `Services`.
    async fn new(guid: &'static str, newest: Version) -> Member {
        let census = CensusService::new(newest);
        let engine = Engine::serving(guid, |lab| census.add_to(lab.services())).await;
        Member { engine, census }
    }

    /// The census of this engine's subtree, as its own code asks for it.
    async fn census(&self, within: Duration) -> Vec<v2::Node> {
        let census = &self.census;
        let subtree = census.subtree(&self.engine.manager, &[], within, census.newest());
        subtree.await.expect("the engine's own manager is there")
    }

    /// The handlers of the census that ran on this engine so far.
    fn ran(&self) -> usize {
        *self.census.ran().borrow()
    }
}

/// A call of version 2 of the census at `to`, from `from`'s engine, as its
/// own code would make it.
async fn call(from: &Member, to: &str) -> Result<Vec<v2::Node>, CallError> {
    let asked = vec![from.engine.guid.to_owned()];
    let manager = &from.engine.manager;

    manager
        .call(to, WITHIN, Repeat::Safe, |channel| {
            let request = v2::CountRequest {
                asked: asked.clone(),
            };
            async move {
                let mut client = v2::census_client::CensusClient::new(channel);
                let reply = client.count(request).await?;
                Ok(reply.into_inner().nodes)
            }
        })
        .await
}

/// The entry of a node that answered in `version`.
fn answered(guid: &str, version: u32) -> v2::Node {
    let hostname = match version {
        2 => node(guid).hostname,
        _ => String::new(),
    };

    v2::Node {
        machine_guid: guid.to_owned(),
        outcome: v2::Outcome::Answered as i32,
        reported_by: guid.to_owned(),
        version,
        hostname,
    }
}

/// The entry of a node that did not answer, as `by` saw it.
fn missed(guid: &str, outcome: v2::Outcome, by: &str) -> v2::Node {
    v2::Node {
        machine_guid: guid.to_owned(),
        outcome: outcome as i32,
        reported_by: by.to_owned(),
        version: 0,
        hostname: String::new(),
    }
}

/// The whole list, in order, and no node twice.
fn assert_entries(got: &[v2::Node], expected: &[v2::Node]) {
    assert_eq!(got, expected);

    let mut seen = HashSet::new();
    for entry in got {
        assert!(
            seen.insert(entry.machine_guid.as_str()),
            "{} appears twice",
            entry.machine_guid
        );
    }
}

/// The seven engines of the tree, each linked to its parent, with tables
/// that list the tree.
struct Tree {
    members: Vec<Member>,
}

impl Tree {
    /// The tree; the engines in `v1_only` have version 1 only, the others
    /// both versions.
    async fn new(v1_only: &[&str]) -> Tree {
        let mut members = Vec::new();
        for guid in [TOP, B1, L11, L12, B2, L21, L22] {
            let newest = match v1_only.contains(&guid) {
                true => Version::V1,
                false => Version::V2,
            };
            members.push(Member::new(guid, newest).await);
        }
        let mut tree = Tree { members };

        for (child, parent) in [
            (B1, TOP),
            (B2, TOP),
            (L11, B1),
            (L12, B1),
            (L21, B2),
            (L22, B2),
        ] {
            tree.dial(child, parent).await;
        }
        for (at, target, next) in [
            (TOP, B1, B1),
            (TOP, B2, B2),
            (TOP, L11, B1),
            (TOP, L12, B1),
            (TOP, L21, B2),
            (TOP, L22, B2),
            (B1, L11, L11),
            (B1, L12, L12),
            (B2, L21, L21),
            (B2, L22, L22),
        ] {
            tree.get(at).engine.route(target, next);
        }
        tree
    }

    fn place(&self, guid: &str) -> usize {
        let place = self.members.iter().position(|m| m.engine.guid == guid);
        place.unwrap_or_else(|| panic!("{guid} is not in the tree"))
    }

    fn get(&self, guid: &str) -> &Member {
        &self.members[self.place(guid)]
    }

    async fn dial(&mut self, child: &str, parent: &str) {
        let mut member = self.members.remove(self.place(child));
        member.engine.dial(&self.get(parent).engine).await;
        self.members.push(member);
    }

    /// Stops the engine `guid`: its links close and the tables still list
    /// it. Returns when `parent` no longer holds a link with it.
    async fn down(&mut self, guid: &'static str, parent: &str) {
        let member = self.members.remove(self.place(guid));
        member.engine.stop().await;

        until(&self.get(parent).engine.manager, WITHIN, |links| {
            links.iter().all(|l| l.peer.machine_guid != guid)
        })
        .await;
    }

    async fn stop(self) {
        for member in self.members {
            member.engine.stop().await;
        }
    }
}

// Test 65. The top's own census of the tree: seven answered entries, each
// reported by itself, each once, with host names; the handler of every
// engine below the top ran once.
#[tokio::test]
async fn the_census_of_a_tree_has_every_node_once() {
    let tree = Tree::new(&[]).await;

    let entries = tree.get(TOP).census(WITHIN).await;
    let expected = [
        answered(TOP, 2),
        answered(B1, 2),
        answered(L11, 2),
        answered(L12, 2),
        answered(B2, 2),
        answered(L21, 2),
        answered(L22, 2),
    ];
    assert_entries(&entries, &expected);

    for member in &tree.members {
        let runs = match member.engine.guid {
            TOP => 0,
            _ => 1,
        };
        assert_eq!(member.ran(), runs, "{}", member.engine.guid);
    }
    tree.stop().await;
}

// Test 66. Every node answers first. Then a leaf's engine is down but still
// in the tables: six answered, the leaf unreachable, reported by its parent.
// Then a middle engine is down too: it and the two leaves behind it are
// unreachable, reported by the top.
#[tokio::test]
async fn a_node_that_is_down_is_named_by_the_engine_above_it() {
    let mut tree = Tree::new(&[]).await;

    let entries = tree.get(TOP).census(WITHIN).await;
    let expected = [
        answered(TOP, 2),
        answered(B1, 2),
        answered(L11, 2),
        answered(L12, 2),
        answered(B2, 2),
        answered(L21, 2),
        answered(L22, 2),
    ];
    assert_entries(&entries, &expected);

    tree.down(L12, B1).await;
    let entries = tree.get(TOP).census(WITHIN).await;
    let expected = [
        answered(TOP, 2),
        answered(B1, 2),
        answered(L11, 2),
        missed(L12, v2::Outcome::Unreachable, B1),
        answered(B2, 2),
        answered(L21, 2),
        answered(L22, 2),
    ];
    assert_entries(&entries, &expected);

    tree.down(B2, TOP).await;
    let entries = tree.get(TOP).census(WITHIN).await;
    let expected = [
        answered(TOP, 2),
        answered(B1, 2),
        answered(L11, 2),
        missed(L12, v2::Outcome::Unreachable, B1),
        missed(B2, v2::Outcome::Unreachable, TOP),
        missed(L21, v2::Outcome::Unreachable, TOP),
        missed(L22, v2::Outcome::Unreachable, TOP),
    ];
    assert_entries(&entries, &expected);

    tree.stop().await;
}

// Test 67. A leaf whose handler waits ten seconds costs its own entry, a
// passed deadline reported by its parent, and the rest answers: the census
// ends when the parent's time for its children is used, well before the
// caller's. Without the wait the leaf answers.
#[tokio::test]
async fn a_slow_leaf_costs_its_own_entry() {
    let tree = Tree::new(&[]).await;
    tree.get(L12).census.set_wait(Duration::from_secs(10));

    let started = Instant::now();
    let entries = tree.get(TOP).census(WITHIN).await;
    let elapsed = started.elapsed();

    let expected = [
        answered(TOP, 2),
        answered(B1, 2),
        answered(L11, 2),
        missed(L12, v2::Outcome::Deadline, B1),
        answered(B2, 2),
        answered(L21, 2),
        answered(L22, 2),
    ];
    assert_entries(&entries, &expected);
    assert_eq!(tree.get(L12).ran(), 1);

    // B1 has about four fifths of the top's time and gives its leaves four
    // fifths of that: about 1.28 s of the caller's 2 s.
    assert!(
        elapsed >= Duration::from_millis(1200) && elapsed < WITHIN * 4 / 5,
        "{elapsed:?}"
    );

    tree.get(L12).census.set_wait(Duration::ZERO);
    let entries = tree.get(TOP).census(WITHIN).await;
    let expected = [
        answered(TOP, 2),
        answered(B1, 2),
        answered(L11, 2),
        answered(L12, 2),
        answered(B2, 2),
        answered(L21, 2),
        answered(L22, 2),
    ];
    assert_entries(&entries, &expected);

    tree.stop().await;
}

// Test 68. In a chain of three engines, A (the top's GUID), B (B1's) and C
// (L11's), the child C calls the census of its parent B: refused, and B's
// handler does not run. B's call to C is served, and so is A's call to B,
// which runs B's handler and C's.
#[tokio::test]
async fn a_child_cannot_call_the_census_of_its_parent() {
    let a = Member::new(TOP, Version::V2).await;
    let mut b = Member::new(B1, Version::V2).await;
    let mut c = Member::new(L11, Version::V2).await;
    b.engine.dial(&a.engine).await;
    c.engine.dial(&b.engine).await;
    a.engine.route(B1, B1);
    a.engine.route(L11, B1);
    b.engine.route(L11, L11);

    let err = call(&c, B1).await.unwrap_err();
    assert!(
        matches!(&err, CallError::Refused(m) if m == NOT_A_CHILD),
        "{err:?}"
    );
    assert_eq!(b.ran(), 0, "B's handler ran for its child");

    let entries = call(&b, L11).await.unwrap();
    assert_entries(&entries, &[answered(L11, 2)]);
    assert_eq!((b.ran(), c.ran()), (0, 1));

    let entries = call(&a, B1).await.unwrap();
    assert_entries(&entries, &[answered(B1, 2), answered(L11, 2)]);
    assert_eq!((b.ran(), c.ran()), (1, 2));

    for member in [a, b, c] {
        member.engine.stop().await;
    }
}

// Test 69. A leaf with version 1 only under engines with both: its entry
// says version 1 with no host name, the rest version 2, and its handler ran
// once (the fallback is in the same attempt). Below a middle engine with
// version 1 only, every entry comes back as version 1.
#[tokio::test]
async fn a_version_1_engine_answers_in_version_1() {
    let tree = Tree::new(&[L11, B2]).await;

    let entries = tree.get(TOP).census(WITHIN).await;
    let expected = [
        answered(TOP, 2),
        answered(B1, 2),
        answered(L11, 1),
        answered(L12, 2),
        answered(B2, 1),
        answered(L21, 1),
        answered(L22, 1),
    ];
    assert_entries(&entries, &expected);
    for guid in [L11, B2] {
        assert_eq!(tree.get(guid).ran(), 1, "{guid}");
    }

    tree.stop().await;
}

// Test 70. X and Y are each other's parent; C is Y's child. As with real
// agents, each table lists the other parent as a direct child, and X's also
// lists C behind Y. The census of either has three answered entries, each
// once; each engine's handler ran at most once for each census. With C down,
// Y names it, and X, which lists it behind Y, does not.
#[tokio::test]
async fn two_parents_that_stream_to_each_other_ask_each_other_once() {
    let mut x = Member::new(X, Version::V2).await;
    let mut y = Member::new(Y, Version::V2).await;
    let mut c = Member::new(C, Version::V2).await;
    x.engine.dial(&y.engine).await;
    y.engine.dial(&x.engine).await;
    c.engine.dial(&y.engine).await;
    until(&x.engine.manager, WITHIN, |links| links.len() == 2).await;
    until(&y.engine.manager, WITHIN, |links| links.len() == 3).await;

    x.engine.route(Y, Y);
    x.engine.route(C, Y);
    y.engine.route(X, X);
    y.engine.route(C, C);

    let entries = x.census(WITHIN).await;
    assert_entries(&entries, &[answered(X, 2), answered(Y, 2), answered(C, 2)]);
    assert_eq!((x.ran(), y.ran(), c.ran()), (0, 1, 1));

    let entries = y.census(WITHIN).await;
    assert_entries(&entries, &[answered(Y, 2), answered(X, 2), answered(C, 2)]);
    assert_eq!((x.ran(), y.ran(), c.ran()), (1, 1, 2));

    // C is down and still in the tables. X lists it behind Y, which already
    // asked, so X leaves it to Y: the entry is Y's, not X's.
    c.engine.stop().await;
    until(&y.engine.manager, WITHIN, |links| {
        links.iter().all(|l| l.peer.machine_guid != C)
    })
    .await;

    let entries = y.census(WITHIN).await;
    let expected = [
        answered(Y, 2),
        answered(X, 2),
        missed(C, v2::Outcome::Unreachable, Y),
    ];
    assert_entries(&entries, &expected);
    assert_eq!((x.ran(), y.ran()), (2, 1));

    for member in [x, y] {
        member.engine.stop().await;
    }
}

// Test 71. Two tables disagree for a moment: B1's still lists L21 as its
// child, and L21 is B2's child now. B1 reports that L21 did not answer, B2
// passes on L21's answer, and the top keeps the answer, once.
#[tokio::test]
async fn an_answer_is_kept_over_a_report_that_the_node_did_not_answer() {
    let top = Member::new(TOP, Version::V2).await;
    let mut b1 = Member::new(B1, Version::V2).await;
    let mut b2 = Member::new(B2, Version::V2).await;
    let mut l21 = Member::new(L21, Version::V2).await;
    b1.engine.dial(&top.engine).await;
    b2.engine.dial(&top.engine).await;
    l21.engine.dial(&b2.engine).await;

    top.engine.route(B1, B1);
    top.engine.route(B2, B2);
    top.engine.route(L21, B2);
    b1.engine.route(L21, L21);
    b2.engine.route(L21, L21);

    let entries = top.census(WITHIN).await;
    let expected = [
        answered(TOP, 2),
        answered(B1, 2),
        answered(L21, 2),
        answered(B2, 2),
    ];
    assert_entries(&entries, &expected);
    assert_eq!(l21.ran(), 1);

    for member in [top, b1, b2, l21] {
        member.engine.stop().await;
    }
}
