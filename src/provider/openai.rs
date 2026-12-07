use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};

use super::{Provider, ResponseDelta, ResponseStream};
use crate::{
    config::ProviderApi,
    runtime::{CompletionRequest, Message},
};

#[derive(Clone)]
pub struct OpenAiProvider {
    client: Client,
    endpoints: HashMap<String, Endpoint>,
}

#[derive(Clone)]
struct Endpoint {
    base_url: String,
    api_key: String,
    api: ProviderApi,
}

impl OpenAiProvider {
    pub fn new(base_url: String, api_key: String) -> Self {
        Self {
            client: Client::new(),
            endpoints: HashMap::from([(
                "default".into(),
                Endpoint {
                    base_url,
                    api_key,
                    api: ProviderApi::Responses,
                },
            )]),
        }
    }

    pub fn from_config(config: &crate::config::Config) -> Self {
        Self {
            client: Client::new(),
            endpoints: config
                .providers
                .iter()
                .map(|provider| {
                    (
                        provider.name.clone(),
                        Endpoint {
                            base_url: provider.base_url.clone(),
                            api_key: provider.api_key.clone(),
                            api: provider.api,
                        },
                    )
                })
                .collect(),
        }
    }

    pub async fn models(&self) -> Result<Vec<String>> {
        let endpoint = self
            .endpoints
            .get("default")
            .context("default provider is not configured")?;
        let url = format!("{}/models", endpoint.base_url.trim_end_matches('/'));
        let mut builder = self.client.get(url);
        if !endpoint.api_key.is_empty() {
            builder = builder.bearer_auth(&endpoint.api_key);
        }
        let response = builder.send().await.context("query API models")?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            bail!("model endpoint returned {status}: {body}");
        }
        let mut models = response
            .json::<ModelList>()
            .await
            .context("decode API model list")?
            .data
            .into_iter()
            .map(|model| model.id)
            .filter(|id| !id.trim().is_empty())
            .collect::<Vec<_>>();
        models.sort_unstable();
        models.dedup();
        Ok(models)
    }
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<ApiModel>,
}

#[derive(Deserialize)]
struct ApiModel {
    id: String,
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn request_url(&self, request: &CompletionRequest) -> Option<String> {
        let endpoint = self.endpoints.get(&request.provider)?;
        let path = match endpoint.api {
            ProviderApi::Responses => "responses",
            ProviderApi::ChatCompletions => "chat/completions",
        };
        Some(format!(
            "{}/{path}",
            endpoint.base_url.trim_end_matches('/')
        ))
    }

    fn request_body(&self, request: CompletionRequest) -> Result<Option<serde_json::Value>> {
        let endpoint = self
            .endpoints
            .get(&request.provider)
            .context("provider is not configured")?;
        let extra_body = request.extra_body.clone();
        let mut body = if endpoint.api == ProviderApi::Responses {
            super::responses::request_body(request)?
        } else {
            serde_json::to_value(WireRequest::from(request))?
        };
        // A model's configured extra fields are merged last, so an explicit
        // one always wins over a field of the same name that Rope generates.
        if let Some(fields) = body.as_object_mut() {
            for (key, value) in extra_body {
                fields.insert(key, value);
            }
        }
        Ok(Some(body))
    }

    async fn stream(&self, request: CompletionRequest) -> Result<ResponseStream> {
        let endpoint = self
            .endpoints
            .get(&request.provider)
            .with_context(|| format!("provider {} is not configured", request.provider))?;
        let body = self
            .request_body(request)?
            .context("missing request body")?;
        if endpoint.api == ProviderApi::Responses {
            return super::responses::stream(
                &self.client,
                &endpoint.base_url,
                &endpoint.api_key,
                body,
            )
            .await;
        }
        let url = format!(
            "{}/chat/completions",
            endpoint.base_url.trim_end_matches('/')
        );
        let mut builder = self.client.post(url).json(&body);
        if !endpoint.api_key.is_empty() {
            builder = builder.bearer_auth(&endpoint.api_key);
        }
        let response = builder.send().await.context("send completion request")?;
        let status = response.status();
        if !status.is_success() {
            return response_error(status, response).await;
        }

        let events = response
            .bytes_stream()
            .eventsource()
            .filter_map(|event| async move {
                match event {
                    Err(error) => Some(Err(error.into())),
                    Ok(event) if event.data == "[DONE]" => None,
                    Ok(event) => Some(parse_delta(&event.data)),
                }
            })
            .flat_map(|result| match result {
                Ok(deltas) => futures_util::stream::iter(
                    deltas
                        .into_iter()
                        .map(Ok)
                        .collect::<Vec<Result<ResponseDelta>>>(),
                ),
                Err(error) => futures_util::stream::iter(vec![Err(error)]),
            });
        Ok(Box::pin(events))
    }
}

#[derive(Serialize)]
struct WireRequest {
    model: String,
    messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<crate::runtime::ReasoningEffort>,
    #[serde(
        rename = "max_completion_tokens",
        skip_serializing_if = "Option::is_none"
    )]
    max_tokens: Option<u32>,
    stream: bool,
    stream_options: StreamOptions,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<crate::tool::ToolDefinition>,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct WireMessage {
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<WireContent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum WireContent {
    Text(String),
    Parts(Vec<WireContentPart>),
}

#[derive(Serialize)]
struct WireContentPart {
    r#type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_url: Option<WireImageUrl>,
}

#[derive(Serialize)]
struct WireImageUrl {
    url: String,
}

#[derive(Serialize)]
struct WireToolCall {
    id: String,
    r#type: &'static str,
    function: WireFunction,
}

#[derive(Serialize)]
struct WireFunction {
    name: String,
    arguments: String,
}

impl From<CompletionRequest> for WireRequest {
    fn from(request: CompletionRequest) -> Self {
        Self {
            model: request.model,
            messages: request
                .messages
                .into_iter()
                .map(WireMessage::from)
                .collect(),
            temperature: request.temperature,
            reasoning_effort: request.reasoning_effort,
            max_tokens: request.max_tokens,
            stream: request.stream,
            stream_options: StreamOptions {
                include_usage: true,
            },
            tools: request.tools,
        }
    }
}

impl From<Message> for WireMessage {
    fn from(message: Message) -> Self {
        match message {
            Message::System { content, .. } => Self::plain("system", content),
            Message::User { content, images } if images.is_empty() => Self::plain("user", content),
            Message::User { content, images } => Self {
                role: "user",
                content: Some(multimodal_content(content, images)),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            Message::Steer { content, images } if images.is_empty() => Self::plain("user", content),
            Message::Steer { content, images } => Self {
                role: "user",
                content: Some(multimodal_content(content, images)),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            Message::Assistant {
                content,
                model: _,
                reasoning: _,
                tool_calls,
                response_items: _,
                ..
            } => Self {
                role: "assistant",
                content: (!content.is_empty()).then_some(WireContent::Text(content)),
                tool_calls: tool_calls
                    .into_iter()
                    .map(|call| WireToolCall {
                        id: call.id,
                        r#type: "function",
                        function: WireFunction {
                            name: call.name,
                            arguments: call.arguments.to_string(),
                        },
                    })
                    .collect(),
                tool_call_id: None,
            },
            Message::Tool {
                call_id,
                content,
                image,
                ..
            } => Self {
                role: "tool",
                content: Some(match image {
                    Some(image) => multimodal_content(content, vec![image]),
                    None => WireContent::Text(content),
                }),
                tool_calls: Vec::new(),
                tool_call_id: Some(call_id),
            },
        }
    }
}

fn multimodal_content(content: String, images: Vec<crate::runtime::ImageContent>) -> WireContent {
    let mut parts = Vec::with_capacity(images.len() + usize::from(!content.is_empty()));
    if !content.is_empty() {
        parts.push(WireContentPart {
            r#type: "text",
            text: Some(content),
            image_url: None,
        });
    }
    parts.extend(images.into_iter().map(|image| WireContentPart {
        r#type: "image_url",
        text: None,
        image_url: Some(WireImageUrl {
            url: format!("data:{};base64,{}", image.mime_type, image.data),
        }),
    }));
    WireContent::Parts(parts)
}

impl WireMessage {
    fn plain(role: &'static str, content: String) -> Self {
        Self {
            role,
            content: Some(WireContent::Text(content)),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}

pub(super) async fn response_error(
    status: StatusCode,
    response: reqwest::Response,
) -> Result<ResponseStream> {
    let body = response.text().await.unwrap_or_default();
    bail!("server returned {status}: {body}")
}

fn parse_delta(data: &str) -> Result<Vec<ResponseDelta>> {
    #[derive(Deserialize)]
    struct Chunk {
        #[serde(default)]
        choices: Vec<Choice>,
        usage: Option<WireUsage>,
    }
    #[derive(Deserialize)]
    struct Choice {
        delta: Delta,
        #[serde(default)]
        finish_reason: Option<String>,
    }
    #[derive(Deserialize)]
    struct Delta {
        content: Option<String>,
        reasoning: Option<String>,
        reasoning_content: Option<String>,
        #[serde(default)]
        tool_calls: Vec<ToolDelta>,
    }
    #[derive(Deserialize)]
    struct ToolDelta {
        index: usize,
        id: Option<String>,
        function: Option<FunctionDelta>,
    }
    #[derive(Deserialize)]
    struct FunctionDelta {
        name: Option<String>,
        #[serde(default)]
        arguments: String,
    }
    #[derive(Deserialize)]
    struct WireUsage {
        #[serde(default)]
        prompt_tokens: u64,
        total_tokens: u64,
    }

    let chunk: Chunk = serde_json::from_str(data).context("decode response chunk")?;
    let mut output = Vec::new();
    if let Some(choice) = chunk.choices.into_iter().next() {
        match choice.finish_reason.as_deref() {
            Some("length") => output.push(ResponseDelta::Truncated("max_tokens".into())),
            Some(_) => output.push(ResponseDelta::Completed),
            None => {}
        }
        let delta = choice.delta;
        if let Some(reasoning) = delta
            .reasoning
            .or(delta.reasoning_content)
            .filter(|reasoning| !reasoning.is_empty())
        {
            output.push(ResponseDelta::Reasoning(reasoning));
        }
        if let Some(text) = delta.content.filter(|text| !text.is_empty()) {
            output.push(ResponseDelta::Text(text));
        }
        output.extend(delta.tool_calls.into_iter().map(|call| {
            let function = call.function.unwrap_or(FunctionDelta {
                name: None,
                arguments: String::new(),
            });
            ResponseDelta::ToolCall {
                index: call.index,
                id: call.id,
                name: function.name,
                arguments: function.arguments,
            }
        }));
    }
    if let Some(usage) = chunk.usage {
        output.push(ResponseDelta::Usage(crate::provider::Usage {
            prompt_tokens: usage.prompt_tokens,
            total_tokens: usage.total_tokens,
        }));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_routes_for_every_configured_provider() {
        let mut config = crate::config::Config::default();
        config.providers = vec![
            crate::config::ProviderConfig {
                name: "one".into(),
                base_url: "https://one.example/v1".into(),
                api_key: "first".into(),
                api: ProviderApi::Responses,
            },
            crate::config::ProviderConfig {
                name: "two".into(),
                base_url: "https://two.example/v1".into(),
                api_key: "second".into(),
                api: ProviderApi::ChatCompletions,
            },
        ];

        let provider = OpenAiProvider::from_config(&config);

        assert_eq!(provider.endpoints.len(), 2);
        assert_eq!(provider.endpoints["two"].base_url, "https://two.example/v1");
        assert_eq!(provider.endpoints["two"].api, ProviderApi::ChatCompletions);
    }

    /// A model's `extra_body` reaches both wire formats, and wins over a
    /// field of the same name that Rope generates.
    #[test]
    fn extra_body_fields_reach_both_request_bodies() {
        let mut config = crate::config::Config::default();
        config.providers = vec![
            crate::config::ProviderConfig {
                name: "responses".into(),
                base_url: "https://responses.example/v1".into(),
                api_key: String::new(),
                api: ProviderApi::Responses,
            },
            crate::config::ProviderConfig {
                name: "chat".into(),
                base_url: "https://chat.example/v1".into(),
                api_key: String::new(),
                api: ProviderApi::ChatCompletions,
            },
        ];
        let provider = OpenAiProvider::from_config(&config);

        for name in ["responses", "chat"] {
            let body = provider
                .request_body(CompletionRequest {
                    provider: name.into(),
                    model: "model".into(),
                    messages: vec![Message::user_with_images("hello".into(), Vec::new())],
                    temperature: Some(0.5),
                    reasoning_effort: None,
                    max_tokens: None,
                    stream: true,
                    tools: Vec::new(),
                    extra_body: serde_json::Map::from_iter([
                        (
                            "experimental_speed_projection".into(),
                            serde_json::json!(true),
                        ),
                        ("temperature".into(), serde_json::json!(0.1)),
                    ]),
                })
                .unwrap()
                .unwrap();

            assert_eq!(
                body["experimental_speed_projection"],
                serde_json::json!(true),
                "{name}"
            );
            assert_eq!(body["temperature"], serde_json::json!(0.1), "{name}");
        }
    }

    #[test]
    fn extracts_text_and_tool_deltas() {
        let text = r#"{"choices":[{"delta":{"content":"hello"}}]}"#;
        assert_eq!(
            parse_delta(text).unwrap(),
            vec![ResponseDelta::Text("hello".into())]
        );
        let tool = r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read","arguments":"{}"}}]}}]}"#;
        assert!(matches!(
            parse_delta(tool).unwrap()[0],
            ResponseDelta::ToolCall { index: 0, .. }
        ));

        let reasoning = r#"{"choices":[{"delta":{"reasoning":"think"}}]}"#;
        assert_eq!(
            parse_delta(reasoning).unwrap(),
            vec![ResponseDelta::Reasoning("think".into())]
        );

        let usage = r#"{"choices":[],"usage":{"prompt_tokens":200,"total_tokens":321}}"#;
        assert_eq!(
            parse_delta(usage).unwrap(),
            vec![ResponseDelta::Usage(crate::provider::Usage {
                prompt_tokens: 200,
                total_tokens: 321,
            })]
        );
        let legacy = r#"{"choices":[{"delta":{"reasoning_content":"legacy"}}]}"#;
        assert_eq!(
            parse_delta(legacy).unwrap(),
            vec![ResponseDelta::Reasoning("legacy".into())]
        );

        let truncated = r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":200,"total_tokens":4098}}"#;
        assert_eq!(
            parse_delta(truncated).unwrap(),
            vec![
                ResponseDelta::Truncated("max_tokens".into()),
                ResponseDelta::Usage(crate::provider::Usage {
                    prompt_tokens: 200,
                    total_tokens: 4098,
                })
            ]
        );

        let stopped = r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":200,"total_tokens":321}}"#;
        assert_eq!(
            parse_delta(stopped).unwrap(),
            vec![
                ResponseDelta::Completed,
                ResponseDelta::Usage(crate::provider::Usage {
                    prompt_tokens: 200,
                    total_tokens: 321,
                })
            ]
        );
    }

    #[test]
    fn image_tool_results_use_multimodal_content_parts() {
        let message = WireMessage::from(Message::tool(
            "call_1".into(),
            "viewed image.png".into(),
            Some(crate::runtime::ImageContent {
                mime_type: "image/png".into(),
                data: "aW1hZ2U=".into(),
                path: None,
                width: 1,
                height: 1,
            }),
            None,
        ));
        let value = serde_json::to_value(message).unwrap();

        assert_eq!(value["content"][1]["type"], "image_url");
        assert_eq!(
            value["content"][1]["image_url"]["url"],
            "data:image/png;base64,aW1hZ2U="
        );
    }

    #[test]
    fn user_images_use_multimodal_content_parts() {
        let message = WireMessage::from(Message::user_with_images(
            "describe this".into(),
            vec![crate::runtime::ImageContent {
                mime_type: "image/png".into(),
                data: "aW1hZ2U=".into(),
                path: None,
                width: 1,
                height: 1,
            }],
        ));
        let value = serde_json::to_value(message).unwrap();

        assert_eq!(value["content"][0]["text"], "describe this");
        assert_eq!(value["content"][1]["type"], "image_url");
        assert_eq!(
            value["content"][1]["image_url"]["url"],
            "data:image/png;base64,aW1hZ2U="
        );
    }
}
