//! `AgentEvent::PolicyStopped` names the policy and slot that stopped the
//! loop, ahead of `AgentEnd`.

use std::sync::{Arc, Mutex};

use crate::common::{MockStreamFn, default_convert, default_model, text_only_events, user_msg};

use swink_agent::{
    Agent, AgentEvent, AgentOptions, PolicyContext, PolicySlot, PolicyVerdict, PostLoopPolicy,
    PostTurnPolicy, PreTurnPolicy, TurnPolicyContext,
};

struct StopPreTurn;

impl PreTurnPolicy for StopPreTurn {
    fn name(&self) -> &str {
        "stop-pre-turn"
    }

    fn evaluate(&self, _ctx: &PolicyContext<'_>) -> PolicyVerdict {
        PolicyVerdict::Stop("pre-turn says stop".to_string())
    }
}

struct StopPostTurn;

impl PostTurnPolicy for StopPostTurn {
    fn name(&self) -> &str {
        "stop-post-turn"
    }

    fn evaluate(&self, _ctx: &PolicyContext<'_>, _turn: &TurnPolicyContext<'_>) -> PolicyVerdict {
        PolicyVerdict::Stop("post-turn says stop".to_string())
    }
}

struct StopPostLoop;

impl PostLoopPolicy for StopPostLoop {
    fn name(&self) -> &str {
        "stop-post-loop"
    }

    fn evaluate(&self, _ctx: &PolicyContext<'_>) -> PolicyVerdict {
        PolicyVerdict::Stop("post-loop says stop".to_string())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Stopped(PolicySlot, String, String),
    End,
}

async fn run(options: AgentOptions) -> Vec<Seen> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut agent = Agent::new(options);
    let sink = Arc::clone(&seen);
    agent.subscribe(move |event| {
        let item = match event {
            AgentEvent::PolicyStopped {
                slot,
                policy,
                reason,
            } => Seen::Stopped(*slot, policy.clone(), reason.clone()),
            AgentEvent::AgentEnd { .. } => Seen::End,
            _ => return,
        };
        sink.lock().unwrap().push(item);
    });
    let _ = agent.prompt_async(vec![user_msg("hi")]).await;
    std::mem::take(&mut *seen.lock().unwrap())
}

fn options() -> AgentOptions {
    let stream_fn = Arc::new(MockStreamFn::new(vec![text_only_events("hello")]));
    AgentOptions::new("test", default_model(), stream_fn, default_convert)
}

#[tokio::test]
async fn a_pre_turn_stop_names_its_policy_before_agent_end() {
    let seen = run(options().with_pre_turn_policy(StopPreTurn)).await;
    assert_eq!(
        seen,
        vec![
            Seen::Stopped(
                PolicySlot::PreTurn,
                "stop-pre-turn".to_string(),
                "pre-turn says stop".to_string()
            ),
            Seen::End
        ]
    );
}

#[tokio::test]
async fn a_post_turn_stop_names_its_policy_before_agent_end() {
    let seen = run(options().with_post_turn_policy(StopPostTurn)).await;
    assert_eq!(
        seen,
        vec![
            Seen::Stopped(
                PolicySlot::PostTurn,
                "stop-post-turn".to_string(),
                "post-turn says stop".to_string()
            ),
            Seen::End
        ]
    );
}

#[tokio::test]
async fn a_post_loop_stop_names_its_policy_before_agent_end() {
    let seen = run(options().with_post_loop_policy(StopPostLoop)).await;
    assert_eq!(
        seen,
        vec![
            Seen::Stopped(
                PolicySlot::PostLoop,
                "stop-post-loop".to_string(),
                "post-loop says stop".to_string()
            ),
            Seen::End
        ]
    );
}

#[tokio::test]
async fn a_loop_no_policy_stops_emits_no_policy_stopped() {
    let seen = run(options()).await;
    assert_eq!(seen, vec![Seen::End]);
}
