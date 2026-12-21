use crate::common::{NodeWatch, TwoNodes, noos};

#[test]
fn the_node_of_destructured_two_nodes_is_stopped_once_they_are_dropped() {
    let watch = {
        let TwoNodes {
            run,
            _home,
            inviter,
        } = TwoNodes::start();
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
