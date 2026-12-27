//! Placement of the dynamic system prompt relative to the conversation
//! history (#1492).

use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::common::{
    MockTool, default_convert, default_exhausted_fallback, default_model, next_response,
    text_only_events, tool_call_events, user_msg,
};
use futures::Stream;
use futures::stream::StreamExt;
use tokio_util::sync::CancellationToken;

use swink_agent::{
    AgentContext, AgentLoopConfig, AgentMessage, AgentTool, AssistantMessageEvent, CacheStrategy,
    ContentBlock, DynamicPromptPlacement, LlmMessage, ModelSpec, StreamFn, StreamOptions,
    agent_loop,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Call {
    kinds: Vec<String>,
    volatile_tail: usize,
}

struct RecordingStreamFn {
    responses: Mutex<Vec<Vec<AssistantMessageEvent>>>,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl StreamFn for RecordingStreamFn {
    fn stream<'a>(
        &'a self,
        _model: &'a ModelSpec,
        context: &'a AgentContext,
        _options: &'a StreamOptions,
        _cancellation_token: CancellationToken,
    ) -> Pin<Box<dyn Stream<Item = AssistantMessageEvent> + Send + 'a>> {
        let kinds = context
            .messages
            .iter()
            .map(|message| match message {
                AgentMessage::Llm(LlmMessage::User(user)) => {
                    format!("user:{}", ContentBlock::extract_text(&user.content))
                }
                AgentMessage::Llm(LlmMessage::Assistant(_)) => "assistant".to_string(),
                AgentMessage::Llm(LlmMessage::ToolResult(_)) => "tool_result".to_string(),
                _ => "other".to_string(),
            })
            .collect();
        self.calls.lock().unwrap().push(Call {
            kinds,
            volatile_tail: context.volatile_tail,
        });
        let events = next_response(&self.responses, default_exhausted_fallback());
        Box::pin(futures::stream::iter(events))
    }
}

async fn run_tool_loop(options: StreamOptions) -> Vec<Call> {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let stream_fn = Arc::new(RecordingStreamFn {
        responses: Mutex::new(vec![
            tool_call_events("call-1", "lookup", "{}"),
            text_only_events("done"),
        ]),
        calls: Arc::clone(&calls),
    });
    let mut config = AgentLoopConfig::new(default_model(), stream_fn, Box::new(default_convert));
    config.tools = vec![Arc::new(MockTool::new("lookup")) as Arc<dyn AgentTool>];
    config.stream_options = options;
    config.dynamic_system_prompt = Some(Arc::new(|| "now".to_string()));

    let _events: Vec<_> = agent_loop(
        vec![user_msg("hello")],
        "system".to_string(),
        config,
        CancellationToken::new(),
    )
    .collect()
    .await;
    calls.lock().unwrap().clone()
}

fn call(kinds: &[&str], volatile_tail: usize) -> Call {
    Call {
        kinds: kinds.iter().map(ToString::to_string).collect(),
        volatile_tail,
    }
}

#[tokio::test]
async fn without_caching_the_dynamic_prompt_stays_ahead_of_the_history() {
    let calls = run_tool_loop(StreamOptions::default()).await;

    assert_eq!(
        calls,
        vec![
            call(&["user:now", "user:hello"], 0),
            call(&["user:now", "user:hello", "assistant", "tool_result"], 0),
        ]
    );
}

#[tokio::test]
async fn with_caching_the_dynamic_prompt_follows_the_history() {
    let calls =
        run_tool_loop(StreamOptions::default().with_cache_strategy(CacheStrategy::Auto)).await;

    assert_eq!(
        calls,
        vec![
            call(&["user:hello", "user:now"], 1),
            call(&["user:hello", "assistant", "tool_result", "user:now"], 1),
        ]
    );
}

#[tokio::test]
async fn caching_users_can_keep_the_dynamic_prompt_ahead_of_the_history() {
    let calls = run_tool_loop(
        StreamOptions::default()
            .with_cache_strategy(CacheStrategy::Auto)
            .with_dynamic_prompt_placement(DynamicPromptPlacement::BeforeHistory),
    )
    .await;

    assert_eq!(
        calls,
        vec![
            call(&["user:now", "user:hello"], 0),
            call(&["user:now", "user:hello", "assistant", "tool_result"], 0),
        ]
    );
}

#[tokio::test]
async fn the_dynamic_prompt_can_follow_the_history_without_caching() {
    let calls = run_tool_loop(
        StreamOptions::default()
            .with_dynamic_prompt_placement(DynamicPromptPlacement::AfterHistory),
    )
    .await;

    assert_eq!(
        calls,
        vec![
            call(&["user:hello", "user:now"], 1),
            call(&["user:hello", "assistant", "tool_result", "user:now"], 1),
        ]
    );
}
