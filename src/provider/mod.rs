#[cfg(test)]
pub mod mock;
pub mod openai;
mod responses;

use std::pin::Pin;

use anyhow::Result;
use async_trait::async_trait;
use futures_util::Stream;

use crate::runtime::CompletionRequest;

pub type ResponseStream = Pin<Box<dyn Stream<Item = Result<ResponseDelta>> + Send>>;

#[derive(Clone, Debug, PartialEq)]
pub enum ResponseDelta {
    Reasoning(String),
    Text(String),
    /// The response finished normally (final chunk / completed event).
    Completed,
    /// The response ran out of its output budget (e.g. the model's
    /// reasoning consumed the shared `max_output_tokens` cap).
    Truncated(String),
    Usage(Usage),
    OutputItem(serde_json::Value),
    ToolCall {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub total_tokens: u64,
}

#[async_trait]
pub trait Provider: Send + Sync + 'static {
    async fn stream(&self, request: CompletionRequest) -> Result<ResponseStream>;

    fn request_body(&self, _request: CompletionRequest) -> Result<Option<serde_json::Value>> {
        Ok(None)
    }

    fn request_url(&self, _request: &CompletionRequest) -> Option<String> {
        None
    }

    async fn record_request(&self, _request: &CompletionRequest) -> Result<Option<String>> {
        Ok(None)
    }
}
