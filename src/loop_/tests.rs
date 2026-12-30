//! Tests for `mod`.
#![cfg(test)]

use super::*;

#[allow(deprecated)]
#[test]
fn classify_cache_miss_variants() {
    let cases = [
        "cache miss",
        "Cache Miss detected",
        "provider cache_miss",
        "cache not found",
    ];
    for msg in cases {
        let err = classify_stream_error(msg, StopReason::Error, None);
        assert!(
            matches!(err, AgentError::CacheMiss),
            "expected CacheMiss for \"{msg}\", got {err:?}"
        );
        assert!(!err.is_retryable());
    }
}

#[allow(deprecated)]
#[test]
fn classify_non_cache_miss() {
    let err = classify_stream_error("internal server error", StopReason::Error, None);
    assert!(!matches!(err, AgentError::CacheMiss));
}

#[test]
fn classify_content_filtered_by_kind() {
    let err = classify_stream_error(
        "response blocked",
        StopReason::Error,
        Some(StreamErrorKind::ContentFiltered),
    );
    assert!(matches!(err, AgentError::ContentFiltered));
    assert!(!err.is_retryable());
}

#[test]
fn classify_content_filtered_by_string() {
    let err = classify_stream_error("content filter violation detected", StopReason::Error, None);
    assert!(matches!(err, AgentError::ContentFiltered));
    assert!(!err.is_retryable());
}

#[test]
fn classify_throttled_by_kind() {
    let err = classify_stream_error(
        "some error",
        StopReason::Error,
        Some(StreamErrorKind::Throttled),
    );
    assert!(matches!(err, AgentError::ModelThrottled));
}

#[test]
fn classify_network_by_kind() {
    let err = classify_stream_error(
        "connection reset",
        StopReason::Error,
        Some(StreamErrorKind::Network),
    );
    assert!(matches!(err, AgentError::NetworkError { .. }));
    assert!(err.is_retryable());
}

#[test]
fn classify_auth_by_kind() {
    let err = classify_stream_error(
        "invalid api key",
        StopReason::Error,
        Some(StreamErrorKind::Auth),
    );
    match err {
        AgentError::Auth { ref message } => assert_eq!(message, "invalid api key"),
        ref other => panic!("expected Auth, got {other:?}"),
    }
    assert!(!err.is_retryable());
}

#[test]
fn classify_auth_by_string() {
    for msg in [
        "Unauthorized",
        "invalid API key provided",
        "authentication failed for tenant",
        "403 Forbidden",
    ] {
        let err = classify_stream_error(msg, StopReason::Error, None);
        assert!(
            matches!(err, AgentError::Auth { .. }),
            "expected Auth for \"{msg}\", got {err:?}"
        );
    }
    // Bare 3-digit codes must not trigger auth classification: token
    // counts and ids contain "401"/"403" too easily.
    let err = classify_stream_error(
        "request used 40123 tokens of budget",
        StopReason::Error,
        None,
    );
    assert!(!matches!(err, AgentError::Auth { .. }));
}

#[test]
fn classify_for_model_names_model_in_overflow() {
    // Structural path
    let err = classify_stream_error_for_model(
        "claude-fable-5",
        "too many tokens",
        StopReason::Error,
        Some(StreamErrorKind::ContextWindowExceeded),
    );
    match err {
        AgentError::ContextWindowOverflow { ref model } => assert_eq!(model, "claude-fable-5"),
        ref other => panic!("expected ContextWindowOverflow, got {other:?}"),
    }
    // String-matching fallback path
    let err = classify_stream_error_for_model(
        "claude-fable-5",
        "context_length_exceeded: too long",
        StopReason::Error,
        None,
    );
    match err {
        AgentError::ContextWindowOverflow { ref model } => assert_eq!(model, "claude-fable-5"),
        ref other => panic!("expected ContextWindowOverflow, got {other:?}"),
    }
}

#[test]
fn classify_context_overflow_by_kind() {
    let err = classify_stream_error(
        "too many tokens",
        StopReason::Error,
        Some(StreamErrorKind::ContextWindowExceeded),
    );
    assert!(matches!(err, AgentError::ContextWindowOverflow { .. }));
}

#[test]
fn classify_model_retired_by_kind() {
    let err = classify_stream_error(
        "OpenAI model retired or unavailable (HTTP 404): model_not_found",
        StopReason::Error,
        Some(StreamErrorKind::ModelRetired),
    );
    match err {
        AgentError::ModelRetired { ref message } => {
            assert!(message.contains("model_not_found"));
        }
        ref other => panic!("expected ModelRetired, got {other:?}"),
    }
    assert!(!err.is_retryable());
}

#[test]
fn classify_model_retired_by_string() {
    for msg in [
        "error code model_not_found for gpt-4-32k",
        "the model claude-1 has been decommissioned",
        "model gemini-1.0 has been retired",
    ] {
        let err = classify_stream_error(msg, StopReason::Error, None);
        assert!(
            matches!(err, AgentError::ModelRetired { .. }),
            "expected ModelRetired for \"{msg}\", got {err:?}"
        );
    }
    // Plain mention of "model" must not trigger retirement.
    let err = classify_stream_error("model produced invalid output", StopReason::Error, None);
    assert!(!matches!(err, AgentError::ModelRetired { .. }));
}

#[test]
fn structured_kind_takes_priority_over_string() {
    // Message says "rate limit" but kind says Network — kind wins
    let err = classify_stream_error(
        "rate limit exceeded",
        StopReason::Error,
        Some(StreamErrorKind::Network),
    );
    assert!(
        matches!(err, AgentError::NetworkError { .. }),
        "structured kind should override string matching, got {err:?}"
    );
}

#[test]
fn string_fallback_for_unclassified_errors() {
    // No error_kind — string matching should still work for external adapters
    let err = classify_stream_error("rate limit (429)", StopReason::Error, None);
    assert!(matches!(err, AgentError::ModelThrottled));
}

#[test]
fn string_fallback_context_overflow() {
    let err = classify_stream_error("context_length_exceeded: too long", StopReason::Error, None);
    assert!(matches!(err, AgentError::ContextWindowOverflow { .. }));
}

#[test]
fn aborted_stop_reason_without_kind() {
    let err = classify_stream_error("operation cancelled", StopReason::Aborted, None);
    assert!(matches!(err, AgentError::Aborted));
}

#[cfg(feature = "testkit")]
mod history_cache {
    use std::sync::Arc;
    use std::time::Duration;

    use super::super::turn::{build_dynamic_system_prompt_message, build_llm_messages};
    use super::super::{AgentLoopConfig, DynamicPromptPlacement};
    use crate::context_cache::CacheHint;
    use crate::stream::{CacheLifetime, CacheStrategy, StreamOptions};
    use crate::testing::{
        MockStreamFn, assistant_msg, default_convert, default_model, tool_result_msg, user_msg,
    };
    use crate::types::{AgentMessage, LlmMessage};

    fn config(strategy: CacheStrategy) -> AgentLoopConfig {
        let mut config = AgentLoopConfig::new(
            default_model(),
            Arc::new(MockStreamFn::new(vec![])),
            Box::new(default_convert),
        );
        config.stream_options.cache_strategy = strategy;
        config
    }

    fn hint(message: &LlmMessage) -> Option<&CacheHint> {
        match message {
            LlmMessage::User(m) => m.cache_hint.as_ref(),
            LlmMessage::Assistant(m) => m.cache_hint.as_ref(),
            LlmMessage::ToolResult(m) => m.cache_hint.as_ref(),
        }
    }

    fn json(messages: &[LlmMessage]) -> serde_json::Value {
        serde_json::to_value(messages).unwrap()
    }

    fn marked(messages: &[LlmMessage]) -> Vec<usize> {
        messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| hint(message).map(|_| index))
            .collect()
    }

    fn tool_loop_history() -> Vec<AgentMessage> {
        vec![
            user_msg("first"),
            assistant_msg("answer"),
            user_msg("second"),
            assistant_msg("calling"),
            tool_result_msg("tc_1", "result"),
        ]
    }

    fn with_dynamic(config: AgentLoopConfig, text: &'static str) -> Arc<AgentLoopConfig> {
        let mut config = config;
        config.dynamic_system_prompt = Some(Arc::new(move || text.to_string()));
        Arc::new(config)
    }

    #[test]
    fn auto_marks_the_last_stored_message_and_the_previous_boundary() {
        let config = config(CacheStrategy::Auto);
        let messages = build_llm_messages(&config, &tool_loop_history(), None);

        assert_eq!(marked(&messages), vec![2, 4]);
    }

    #[test]
    fn auto_marks_one_message_when_there_is_no_earlier_boundary() {
        let config = config(CacheStrategy::Auto);

        let single = build_llm_messages(&config, &[user_msg("only")], None);
        assert_eq!(marked(&single), vec![0]);

        let assistant_first =
            build_llm_messages(&config, &[assistant_msg("a"), user_msg("b")], None);
        assert_eq!(marked(&assistant_first), vec![1]);
    }

    #[test]
    fn auto_replaces_hints_left_on_stored_messages() {
        let config = config(CacheStrategy::Auto);
        let mut history = tool_loop_history();
        for message in &mut history {
            message.set_cache_hint(CacheHint::Write {
                ttl: Duration::from_secs(1),
            });
        }

        let messages = build_llm_messages(&config, &history, None);

        assert_eq!(marked(&messages), vec![2, 4]);
        assert!(history.iter().all(|m| m.cache_hint().is_some()));
    }

    #[test]
    fn none_leaves_messages_as_stored() {
        let config = config(CacheStrategy::None);
        let mut history = tool_loop_history();
        history[0].set_cache_hint(CacheHint::Write {
            ttl: Duration::from_secs(1),
        });

        let messages = build_llm_messages(&config, &history, None);

        assert_eq!(marked(&messages), vec![0]);
        assert_eq!(messages.len(), history.len());
    }

    #[test]
    fn the_dynamic_message_is_never_marked_and_nothing_after_it_is() {
        for (placement, expected) in [
            (DynamicPromptPlacement::Start, vec![]),
            (DynamicPromptPlacement::End, vec![2, 4]),
        ] {
            let mut config = config(CacheStrategy::Auto);
            config.dynamic_prompt_placement = placement;
            let config = with_dynamic(config, "now");
            let dynamic = build_dynamic_system_prompt_message(&config).unwrap();

            let messages = build_llm_messages(&config, &tool_loop_history(), Some(&dynamic));

            assert_eq!(messages.len(), 6);
            assert_eq!(marked(&messages), expected, "{placement:?}");
        }
    }

    #[test]
    fn start_placement_without_a_dynamic_message_still_marks_history() {
        let config = config(CacheStrategy::Auto);
        assert_eq!(
            config.dynamic_prompt_placement,
            DynamicPromptPlacement::Start
        );

        let messages = build_llm_messages(&config, &tool_loop_history(), None);

        assert_eq!(marked(&messages), vec![2, 4]);
    }

    #[test]
    #[allow(deprecated)]
    fn a_cache_config_keeps_its_own_hints_and_stops_history_marking() {
        let mut config = config(CacheStrategy::Auto);
        config.cache_config = Some(crate::context_cache::CacheConfig::new(
            Duration::from_secs(60),
            10,
            3,
        ));
        let mut history = tool_loop_history();
        for message in &mut history[..2] {
            message.set_cache_hint(CacheHint::Read);
        }

        let messages = build_llm_messages(&config, &history, None);

        assert_eq!(marked(&messages), vec![0, 1]);
        assert_eq!(hint(&messages[0]), Some(&CacheHint::Read));
    }

    #[test]
    fn the_dynamic_message_goes_first_by_default_and_last_with_end() {
        let default_config = with_dynamic(config(CacheStrategy::None), "now");
        let dynamic = build_dynamic_system_prompt_message(&default_config).unwrap();
        let history = [user_msg("first"), assistant_msg("answer")];

        let at_start = build_llm_messages(&default_config, &history, Some(&dynamic));
        assert_eq!(json(&at_start[..1]), json(std::slice::from_ref(&dynamic)));

        let mut end_config = config(CacheStrategy::None);
        end_config.dynamic_prompt_placement = DynamicPromptPlacement::End;
        let at_end = build_llm_messages(&end_config, &history, Some(&dynamic));
        assert_eq!(json(&at_end[2..]), json(std::slice::from_ref(&dynamic)));
        assert_eq!(at_end.len(), 3);
    }

    #[test]
    fn end_placement_keeps_stored_history_as_a_shared_prefix() {
        let mut base = config(CacheStrategy::None);
        base.dynamic_prompt_placement = DynamicPromptPlacement::End;
        let first_config = with_dynamic(base, "tick 1");
        let first_dynamic = build_dynamic_system_prompt_message(&first_config).unwrap();
        let mut history = vec![user_msg("first")];
        let first = build_llm_messages(&first_config, &history, Some(&first_dynamic));

        let mut base = config(CacheStrategy::None);
        base.dynamic_prompt_placement = DynamicPromptPlacement::End;
        let second_config = with_dynamic(base, "tick 2");
        let second_dynamic = build_dynamic_system_prompt_message(&second_config).unwrap();
        history.push(assistant_msg("answer"));
        history.push(user_msg("second"));
        let second = build_llm_messages(&second_config, &history, Some(&second_dynamic));

        assert_eq!(first.len(), 2);
        assert_eq!(json(&first[..1]), json(&second[..1]));
        assert_ne!(json(&first[1..]), json(&second[3..]));
        assert_eq!(
            json(&second[3..]),
            json(std::slice::from_ref(&second_dynamic))
        );
    }

    #[test]
    fn an_empty_dynamic_prompt_adds_no_message() {
        let config = with_dynamic(config(CacheStrategy::None), "");
        assert!(build_dynamic_system_prompt_message(&config).is_none());
    }

    #[test]
    fn the_boundary_ttl_follows_the_cache_lifetime() {
        assert_eq!(
            StreamOptions::default().cache_lifetime,
            CacheLifetime::Default
        );
        for (lifetime, seconds) in [
            (CacheLifetime::Default, 300),
            (CacheLifetime::Extended, 3600),
        ] {
            let mut config = config(CacheStrategy::Auto);
            config.stream_options.cache_lifetime = lifetime;
            let messages = build_llm_messages(&config, &[user_msg("only")], None);
            assert_eq!(
                hint(&messages[0]),
                Some(&CacheHint::Write {
                    ttl: Duration::from_secs(seconds)
                })
            );
        }
    }
}
