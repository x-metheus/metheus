use super::*;
use frames::Frames;
use rig_core::message::Reasoning;

fn fixture() -> Frames {
    let mut rig = Frames::new();
    rig.app
        .add_observer(super::super::unpublished_drafts::project);
    rig
}

fn request_history(rig: &mut Frames) -> &rig_core::conversation::Conversation {
    let root = rig.root;
    let world = rig.world();
    world
        .query_filtered::<(&ForAgent, &ModelRequest), Without<Outcome>>()
        .iter(world)
        .find(|(target, _)| target.0 == root)
        .and_then(|(_, request)| request.history.as_ref())
        .expect("held continuation request")
}

#[tokio::test(start_paused = true)]
async fn same_pass_steer_marks_the_unpublished_answer_only_in_the_next_request() {
    let mut rig = fixture();
    let root = rig.root;
    rig.start(root, "Read the label.");
    let turn = rig.world().get::<ActiveTurn>(root).unwrap().turn();
    rig.answer(root, vec![AssistantContent::text("Green")]);
    let steer = rig.steer(root, "The blue one.");
    rig.pass();
    assert!(rig.world().get::<Started>(steer).is_some());
    assert!(rig.world().get::<TurnOutcome>(turn).is_none());
    rig.app.update();

    let live = rig.world().get::<Conversation>(root).unwrap();
    let draft = live.id(1).unwrap();
    assert!(matches!(&*live.messages()[1], Message::Assistant(reply) if reply.text() == "Green"));
    let history = request_history(&mut rig);
    assert_eq!(history.id(1), Some(draft));
    let Message::Assistant(reply) = &*history.messages()[1] else {
        panic!("draft must keep its role");
    };
    assert_eq!(
        reply.text(),
        "[Unsent draft. The user never saw this reply.]\nGreen"
    );
}

#[tokio::test(start_paused = true)]
async fn already_accepted_input_carries_each_draft_once_with_native_reasoning() {
    let mut rig = fixture();
    let root = rig.root;
    rig.start(root, "What color was the last label?");
    rig.answer(root, vec![AssistantContent::text("Green")]);
    rig.app.update();
    rig.start(root, "Read the next label.");
    let thinking = AssistantContent::Reasoning(Reasoning::new("checking"))
        .with_native(json!({"type":"thinking", "thinking":"checking", "signature":"signed"}));
    for (answer, correction) in [("Green", "Check again."), ("Blue", "Which shade?")] {
        let steer = rig.steer(root, correction);
        rig.pass();
        assert!(rig.world().get::<Started>(steer).is_some());
        assert!(rig.world().get::<DeliveredIn>(steer).is_none());
        rig.answer(root, vec![thinking.clone(), AssistantContent::text(answer)]);
        rig.app.update();
    }
    let history = request_history(&mut rig);
    let replies = history
        .messages()
        .iter()
        .filter_map(|message| match &**message {
            Message::Assistant(reply) => Some(reply),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0].text(), "Green");
    for (reply, answer) in replies[1..].iter().zip(["Green", "Blue"]) {
        assert_eq!(
            reply.text(),
            format!("[Unsent draft. The user never saw this reply.]\n{answer}")
        );
        assert_eq!(reply.content[0].native_item(), thinking.native_item());
        assert_eq!(reply.origin.as_ref().unwrap().model, "test-reviewer");
    }
}
