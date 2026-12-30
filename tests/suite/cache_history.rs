//! History cache boundaries and dynamic prompt placement, seen from the
//! provider's side across turns and tool-loop steps (spec 047).

use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures::Stream;
use tokio_util::sync::CancellationToken;

use crate::common::{
    MockTool, default_convert, default_exhausted_fallback, default_model, next_response,
    text_only_events, tool_call_events, user_msg,
};
use swink_agent::{
    Agent, AgentContext, AgentMessage, AgentOptions, AssistantMessageEvent, CacheStrategy,
    ContentBlock, DynamicPromptPlacement, LlmMessage, ModelSpec, SlidingWindowTransformer,
    StreamFn, StreamOptions,
};

struct Call {
    marked: Vec<usize>,
    texts: Vec<String>,
}

struct RecordingStreamFn {
    responses: Mutex<Vec<Vec<AssistantMessageEvent>>>,
    calls: Arc<Mutex<Vec<Call>>>,
}

fn text_of(message: &AgentMessage) -> String {
    match message {
        AgentMessage::Llm(LlmMessage::User(m)) => ContentBlock::extract_text(&m.content),
        AgentMessage::Llm(LlmMessage::Assistant(m)) => {
            format!("assistant:{}", ContentBlock::extract_text(&m.content))
        }
        AgentMessage::Llm(LlmMessage::ToolResult(m)) => format!("tool:{}", m.tool_call_id),
        _ => String::new(),
    }
}

impl StreamFn for RecordingStreamFn {
    fn stream<'a>(
        &'a self,
        _model: &'a ModelSpec,
        context: &'a AgentContext,
        _options: &'a StreamOptions,
        _cancellation_token: CancellationToken,
    ) -> Pin<Box<dyn Stream<Item = AssistantMessageEvent> + Send + 'a>> {
        self.calls.lock().unwrap().push(Call {
            marked: context
                .messages
                .iter()
                .enumerate()
                .filter_map(|(index, message)| message.cache_hint().map(|_| index))
                .collect(),
            texts: context.messages.iter().map(text_of).collect(),
        });
        let events = next_response(&self.responses, default_exhausted_fallback());
        Box::pin(futures::stream::iter(events))
    }
}

fn agent(strategy: CacheStrategy) -> (Agent, Arc<Mutex<Vec<Call>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let stream_fn = Arc::new(RecordingStreamFn {
        responses: Mutex::new(vec![
            text_only_events("one"),
            tool_call_events("call_1", "echo", "{}"),
            text_only_events("two"),
            text_only_events("three"),
        ]),
        calls: Arc::clone(&calls),
    });
    let options = AgentOptions::new("test", default_model(), stream_fn, default_convert)
        .with_tools(vec![Arc::new(MockTool::new("echo"))])
        .with_stream_options(StreamOptions::default().with_cache_strategy(strategy));
    (Agent::new(options), calls)
}

async fn three_turns(agent: &mut Agent) {
    for text in ["first", "second", "third"] {
        agent.prompt_async(vec![user_msg(text)]).await.unwrap();
    }
}

#[tokio::test]
async fn auto_moves_the_boundary_forward_and_keeps_the_previous_one() {
    let (mut agent, calls) = agent(CacheStrategy::Auto);
    three_turns(&mut agent).await;

    let calls = calls.lock().unwrap();
    let marked: Vec<&[usize]> = calls.iter().map(|call| call.marked.as_slice()).collect();
    assert_eq!(marked, [&[0][..], &[0, 2], &[2, 4], &[4, 6]]);
    for pair in calls.windows(2) {
        assert_eq!(pair[1].marked[0], *pair[0].marked.last().unwrap());
        assert_eq!(pair[1].texts[..pair[0].texts.len()], pair[0].texts[..]);
    }
    assert!(
        agent
            .state()
            .messages
            .iter()
            .all(|message| message.cache_hint().is_none())
    );
}

#[tokio::test]
async fn none_marks_nothing() {
    let (mut agent, calls) = agent(CacheStrategy::None);
    three_turns(&mut agent).await;

    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| call.marked.is_empty())
    );
}

#[tokio::test]
async fn end_placement_keeps_history_a_shared_prefix_and_the_dynamic_text_unmarked() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let stream_fn = Arc::new(RecordingStreamFn {
        responses: Mutex::new(vec![
            text_only_events("one"),
            tool_call_events("call_1", "echo", "{}"),
            text_only_events("two"),
        ]),
        calls: Arc::clone(&calls),
    });
    let counter = Arc::new(Mutex::new(0_u32));
    let options = AgentOptions::new("test", default_model(), stream_fn, default_convert)
        .with_tools(vec![Arc::new(MockTool::new("echo"))])
        .with_stream_options(StreamOptions::default().with_cache_strategy(CacheStrategy::Auto))
        .with_dynamic_system_prompt(move || {
            let mut count = counter.lock().unwrap();
            *count += 1;
            format!("tick {count}")
        })
        .with_dynamic_system_prompt_placement(DynamicPromptPlacement::End);
    let mut agent = Agent::new(options);

    agent.prompt_async(vec![user_msg("first")]).await.unwrap();
    agent.prompt_async(vec![user_msg("second")]).await.unwrap();

    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    for (index, call) in calls.iter().enumerate() {
        let last = call.texts.len() - 1;
        assert_eq!(call.texts[last], format!("tick {}", index + 1));
        assert!(!call.marked.contains(&last));
        assert_eq!(*call.marked.last().unwrap(), last - 1);
    }
    for pair in calls.windows(2) {
        let stored = pair[0].texts.len() - 1;
        assert_eq!(pair[1].texts[..stored], pair[0].texts[..stored]);
    }
    assert!(
        agent
            .state()
            .messages
            .iter()
            .all(|message| !text_of(message).starts_with("tick"))
    );
}

#[tokio::test]
async fn the_default_placement_puts_the_dynamic_text_first() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let stream_fn = Arc::new(RecordingStreamFn {
        responses: Mutex::new(vec![text_only_events("one")]),
        calls: Arc::clone(&calls),
    });
    let options = AgentOptions::new("test", default_model(), stream_fn, default_convert)
        .with_dynamic_system_prompt(|| "tick".to_string());
    let mut agent = Agent::new(options);

    agent.prompt_async(vec![user_msg("first")]).await.unwrap();

    assert_eq!(calls.lock().unwrap()[0].texts, ["tick", "first"]);
}

#[tokio::test]
async fn the_sliding_window_still_drops_history_with_caching_on() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let stream_fn = Arc::new(RecordingStreamFn {
        responses: Mutex::new(vec![
            text_only_events("one"),
            text_only_events("two"),
            text_only_events("three"),
            text_only_events("four"),
        ]),
        calls: Arc::clone(&calls),
    });
    let options = AgentOptions::new("test", default_model(), stream_fn, default_convert)
        .with_stream_options(StreamOptions::default().with_cache_strategy(CacheStrategy::Auto))
        .with_transform_context(SlidingWindowTransformer::new(250, 100, 1));
    let mut agent = Agent::new(options);

    for label in ["a", "b", "c", "d"] {
        let text = format!("{label}{}", "x".repeat(400));
        agent.prompt_async(vec![user_msg(&text)]).await.unwrap();
    }

    let calls = calls.lock().unwrap();
    let last = calls.last().unwrap();
    assert!(last.texts.len() < 7, "{} messages sent", last.texts.len());
    assert!(last.texts[0].starts_with('a'));
    assert!(last.texts.last().unwrap().starts_with('d'));
}
