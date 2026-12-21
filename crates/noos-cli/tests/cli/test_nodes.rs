use crate::common::{TwoNodes, noos};
use crate::node_process::NodeWatch;

#[test]
fn the_node_of_destructured_two_nodes_is_stopped_once_they_are_dropped() {
    let watch = {
        let TwoNodes { run, inviter } = TwoNodes::start();
        let watch = NodeWatch::of(run.config());
        assert!(watch.running(), "the joined node runs during the test");
        drop(inviter);
        watch
    };

    assert!(
        !watch.running(),
        "the joined node still runs after its test"
    );
}

#[test]
fn the_node_a_command_started_has_exited_once_its_noos_is_dropped() {
    let watch = {
        let mut run = noos();
        run.arg("start").assert().success();
        let watch = NodeWatch::of(run.config());
        assert!(watch.running(), "`noos start` left a node running");
        watch
    };

    assert!(
        !watch.running(),
        "the started node still runs after its test"
    );
}

#[test]
fn the_node_of_a_failing_test_is_stopped_once_it_unwinds() {
    let mut watch = None;
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let TwoNodes { run, inviter } = TwoNodes::start();
        watch = Some(NodeWatch::of(run.config()));
        drop(inviter);
        panic!("the test fails while its node runs");
    }));

    assert!(failed.is_err(), "the test failed");
    let watch = watch.expect("the node ran during the test");
    assert!(
        !watch.running(),
        "the node of the failed test still runs after it"
    );
}

#[cfg(unix)]
#[test]
fn a_node_whose_socket_is_gone_is_ended_once_its_noos_is_dropped() {
    let watch = {
        let mut run = noos();
        run.arg("start").assert().success();
        let watch = NodeWatch::of(run.config());
        std::fs::remove_file(&run.config().socket_path).expect("remove the node's socket");
        watch
    };

    assert!(
        !watch.running(),
        "the node that missed its shutdown still runs after its test"
    );
}
