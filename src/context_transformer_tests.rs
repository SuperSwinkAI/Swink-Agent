//! Tests for `context_transformer`.
#![cfg(test)]

use super::*;
use crate::types::{ContentBlock, LlmMessage, UserMessage};

fn text_message(text: &str) -> AgentMessage {
    AgentMessage::Llm(LlmMessage::User(UserMessage {
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        timestamp: 0,
        cache_hint: None,
    }))
}

#[test]
fn sliding_window_transformer_reports_dropped_messages() {
    let transformer = SlidingWindowTransformer::new(250, 100, 1);
    // Each message: 400 chars / 4 = 100 tokens
    let body = "x".repeat(400);
    let mut messages = vec![
        text_message(&body),
        text_message(&body),
        text_message(&body),
        text_message(&body),
    ];

    let report = transformer.transform(&mut messages, false);
    assert!(report.is_some(), "should report compaction");
    let report = report.unwrap();
    assert_eq!(report.dropped_count, 2);
    assert_eq!(report.tokens_before, 400);
    assert!(report.tokens_after < report.tokens_before);
    assert!(!report.overflow);
    assert_eq!(messages.len(), 2);
}

#[test]
fn sliding_window_transformer_no_report_under_budget() {
    let transformer = SlidingWindowTransformer::new(10_000, 5_000, 1);
    let mut messages = vec![text_message("hello"), text_message("world")];

    let report = transformer.transform(&mut messages, false);
    assert!(report.is_none(), "should not report when under budget");
    assert_eq!(messages.len(), 2);
}

#[test]
fn closure_blanket_impl_works() {
    let closure = |msgs: &mut Vec<AgentMessage>, _overflow: bool| {
        if msgs.len() > 2 {
            msgs.truncate(2);
        }
    };

    let mut messages = vec![
        text_message("a"),
        text_message("b"),
        text_message("c"),
        text_message("d"),
    ];

    let report = closure.transform(&mut messages, false);
    assert!(report.is_some());
    let report = report.unwrap();
    assert_eq!(report.dropped_count, 2);
    // Bare closures can't report token counts
    assert_eq!(report.tokens_before, 0);
    assert_eq!(report.tokens_after, 0);
    assert_eq!(messages.len(), 2);
}

#[test]
fn overflow_uses_smaller_budget() {
    let transformer = SlidingWindowTransformer::new(1000, 150, 1);
    let body = "x".repeat(400);
    let mut messages = vec![
        text_message(&body),
        text_message(&body),
        text_message(&body),
        text_message(&body),
    ];

    // Under normal budget (1000), total is 400 tokens -- no trim.
    let report = transformer.transform(&mut messages, false);
    assert!(report.is_none());
    assert_eq!(messages.len(), 4);

    // Under overflow budget (150), should trim.
    let report = transformer.transform(&mut messages, true);
    assert!(report.is_some());
    let report = report.unwrap();
    assert!(report.overflow);
    assert!(messages.len() < 4);
}

#[test]
fn sliding_window_transformer_with_custom_counter() {
    use crate::context::TokenCounter;

    /// Counts every character as one token (4x the default heuristic).
    struct CharCounter;

    impl TokenCounter for CharCounter {
        fn count_tokens(&self, message: &AgentMessage) -> usize {
            match message {
                AgentMessage::Llm(llm) => {
                    let blocks = match llm {
                        LlmMessage::User(m) => &m.content,
                        _ => return 0,
                    };
                    blocks
                        .iter()
                        .map(|b| match b {
                            ContentBlock::Text { text } => text.len(),
                            _ => 0,
                        })
                        .sum()
                }
                AgentMessage::Custom(_) => 50,
            }
        }
    }

    // Each message: 400 chars.
    // Default counter: 400/4 = 100 tokens each.
    // CharCounter: 400 tokens each.
    let body = "x".repeat(400);

    // With default counter, 4 * 100 = 400 tokens. Budget 500 => no trim.
    let default_transformer = SlidingWindowTransformer::new(500, 250, 1);
    let mut messages = vec![
        text_message(&body),
        text_message(&body),
        text_message(&body),
        text_message(&body),
    ];
    let report = default_transformer.transform(&mut messages, false);
    assert!(
        report.is_none(),
        "default counter should not trim at budget 500"
    );
    assert_eq!(messages.len(), 4);

    // With CharCounter, 4 * 400 = 1600 tokens. Budget 500 => trims.
    let custom_transformer =
        SlidingWindowTransformer::new(500, 250, 1).with_token_counter(Arc::new(CharCounter));
    let mut messages = vec![
        text_message(&body),
        text_message(&body),
        text_message(&body),
        text_message(&body),
    ];
    let report = custom_transformer.transform(&mut messages, false);
    assert!(report.is_some(), "char counter should trim at budget 500");
    assert!(messages.len() < 4);
}

fn tool_exchange(id: &str, body: &str) -> [AgentMessage; 2] {
    [
        AgentMessage::Llm(LlmMessage::Assistant(crate::types::AssistantMessage::new(
            vec![ContentBlock::ToolCall {
                id: id.to_owned(),
                name: "tool".to_owned(),
                arguments: serde_json::json!({}),
                partial_json: None,
            }],
            "test",
            "test-model",
        ))),
        AgentMessage::Llm(LlmMessage::ToolResult(
            crate::types::ToolResultMessage::new(
                id,
                vec![ContentBlock::Text {
                    text: body.to_owned(),
                }],
            ),
        )),
    ]
}

fn total_tokens(messages: &[AgentMessage]) -> usize {
    messages.iter().map(crate::context::estimate_tokens).sum()
}

#[test]
fn compaction_target_drops_down_to_the_target() {
    let transformer = SlidingWindowTransformer::new(1000, 100, 1).with_compaction_target(500);
    let body = "x".repeat(400);
    let mut messages: Vec<AgentMessage> = (0..11).map(|_| text_message(&body)).collect();

    let report = transformer.transform(&mut messages, false).unwrap();

    assert_eq!(report.tokens_before, 1100);
    assert_eq!(report.tokens_after, 500);
    assert_eq!(report.dropped_count, 6);
    assert_eq!(report.dropped_messages.len(), 6);
    assert_eq!(messages.len(), 5);
}

#[test]
fn compaction_target_leaves_history_between_target_and_budget_alone() {
    let transformer = SlidingWindowTransformer::new(1000, 100, 1).with_compaction_target(500);
    let body = "x".repeat(400);
    let mut messages: Vec<AgentMessage> = (0..9).map(|_| text_message(&body)).collect();

    assert!(transformer.transform(&mut messages, false).is_none());
    assert_eq!(messages.len(), 9);
}

#[test]
fn without_a_target_or_with_one_at_the_budget_the_minimum_is_dropped() {
    let body = "x".repeat(400);
    for transformer in [
        SlidingWindowTransformer::new(1000, 100, 1),
        SlidingWindowTransformer::new(1000, 100, 1).with_compaction_target(1000),
        SlidingWindowTransformer::new(1000, 100, 1).with_compaction_target(5000),
    ] {
        let mut messages: Vec<AgentMessage> = (0..11).map(|_| text_message(&body)).collect();
        let report = transformer.transform(&mut messages, false).unwrap();
        assert_eq!(report.dropped_count, 1);
        assert_eq!(messages.len(), 10);
    }
}

#[test]
fn compaction_target_is_ignored_on_an_overflow_pass() {
    let transformer = SlidingWindowTransformer::new(1000, 300, 1).with_compaction_target(500);
    let body = "x".repeat(400);
    let mut messages: Vec<AgentMessage> = (0..6).map(|_| text_message(&body)).collect();

    let report = transformer.transform(&mut messages, true).unwrap();

    assert!(report.overflow);
    assert_eq!(messages.len(), 3);
}

#[test]
fn a_chunked_drop_keeps_anchors_and_tool_pairs() {
    let transformer = SlidingWindowTransformer::new(1000, 100, 2).with_compaction_target(450);
    let body = "x".repeat(400);
    let mut messages = vec![text_message("anchor one"), text_message("anchor two")];
    for index in 0..12 {
        messages.extend(tool_exchange(&format!("tc_{index}"), &body));
    }

    transformer.transform(&mut messages, false).unwrap();

    for (message, expected) in messages[..2].iter().zip(["anchor one", "anchor two"]) {
        let AgentMessage::Llm(LlmMessage::User(user)) = message else {
            panic!("anchor was dropped");
        };
        assert_eq!(ContentBlock::extract_text(&user.content), expected);
    }
    assert!(matches!(
        messages[2],
        AgentMessage::Llm(LlmMessage::Assistant(_))
    ));
    assert_eq!((messages.len() - 2) % 2, 0);
}

#[test]
fn a_growing_conversation_is_compacted_on_few_turns() {
    let transformer = SlidingWindowTransformer::new(2000, 100, 1).with_compaction_target(1000);
    let body = "x".repeat(400);
    let mut messages: Vec<AgentMessage> = Vec::new();
    let mut drops_after_first = 0;
    let mut turns_after_first = 0;
    let mut seen_first = false;

    for _ in 0..200 {
        let before = messages.len();
        messages.push(text_message(&body));
        let dropped = transformer.transform(&mut messages, false).is_some();
        if seen_first {
            turns_after_first += 1;
            drops_after_first += usize::from(dropped);
        }
        if !dropped {
            assert_eq!(messages.len(), before + 1);
        }
        seen_first |= dropped;
        assert!(total_tokens(&messages) <= 2000);
    }

    assert!(seen_first);
    assert!(drops_after_first * 10 <= turns_after_first);
}

#[test]
fn compaction_target_uses_the_custom_token_counter() {
    struct Flat;
    impl TokenCounter for Flat {
        fn count_tokens(&self, _message: &AgentMessage) -> usize {
            10
        }
    }
    let transformer = SlidingWindowTransformer::new(50, 10, 1)
        .with_token_counter(Arc::new(Flat))
        .with_compaction_target(30);
    let mut messages: Vec<AgentMessage> = (0..6).map(|_| text_message("short")).collect();

    let report = transformer.transform(&mut messages, false).unwrap();

    assert_eq!(report.tokens_before, 60);
    assert_eq!(report.tokens_after, 30);
    assert_eq!(messages.len(), 3);
}

#[test]
fn a_chunked_drop_keeps_the_newest_turn_the_plain_budget_keeps() {
    let body = "x".repeat(400);
    let history = || {
        let mut messages = vec![text_message("anchor")];
        messages.extend((0..4).map(|_| text_message(&body)));
        messages.extend(tool_exchange("tc_big", &"y".repeat(2400)));
        messages
    };

    let mut plain = history();
    let plain_report = SlidingWindowTransformer::new(1000, 100, 1)
        .transform(&mut plain, false)
        .unwrap();

    let mut chunked = history();
    let report = SlidingWindowTransformer::new(1000, 100, 1)
        .with_compaction_target(500)
        .transform(&mut chunked, false)
        .unwrap();

    assert_eq!(report.dropped_count, plain_report.dropped_count);
    assert_eq!(chunked.len(), plain.len());
    let [.., call, result] = chunked.as_slice() else {
        panic!("the newest turn was dropped");
    };
    assert!(matches!(call, AgentMessage::Llm(LlmMessage::Assistant(_))));
    assert!(matches!(
        result,
        AgentMessage::Llm(LlmMessage::ToolResult(_))
    ));
}
