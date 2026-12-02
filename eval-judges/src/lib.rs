#![forbid(unsafe_code)]
//! Judge client implementations for `swink-agent-eval`.

pub mod client;
#[cfg(any(
    test,
    feature = "anthropic",
    feature = "azure",
    feature = "bedrock",
    feature = "gemini",
    feature = "mistral",
    feature = "ollama",
    feature = "openai",
    feature = "proxy",
    feature = "xai"
))]
mod util;

#[cfg(feature = "anthropic")]
mod anthropic;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "bedrock")]
mod bedrock;
#[cfg(feature = "gemini")]
mod gemini;
#[cfg(feature = "ollama")]
mod ollama;
#[cfg(feature = "openai")]
mod openai;
#[cfg(feature = "proxy")]
mod proxy;

#[cfg(feature = "anthropic")]
pub use anthropic::{AnthropicJudgeClient, BlockingAnthropicJudgeClient};
#[cfg(feature = "azure")]
pub use azure::{AzureJudgeClient, BlockingAzureJudgeClient};
#[cfg(feature = "bedrock")]
pub use bedrock::{BedrockJudgeClient, BlockingBedrockJudgeClient};
#[cfg(feature = "gemini")]
pub use gemini::{BlockingGeminiJudgeClient, GeminiJudgeClient};
#[cfg(feature = "ollama")]
pub use ollama::{BlockingOllamaJudgeClient, OllamaJudgeClient};
#[cfg(feature = "mistral")]
pub use openai::{
    BlockingOpenAiJudgeClient as BlockingMistralJudgeClient,
    OpenAiJudgeClient as MistralJudgeClient,
};
#[cfg(feature = "openai")]
pub use openai::{BlockingOpenAiJudgeClient, OpenAiJudgeClient};
#[cfg(feature = "xai")]
pub use openai::{
    BlockingOpenAiJudgeClient as BlockingXaiJudgeClient, OpenAiJudgeClient as XaiJudgeClient,
};
#[cfg(feature = "proxy")]
pub use proxy::{BlockingProxyJudgeClient, ProxyJudgeClient};
