//! One explicit model-service configuration for a headless host.
use crate::RuntimeError;
use cayw_ai::{
    AssistantStream, CancellationToken, Model, ModelRequest, Provider, ProviderCapacity,
    providers::OpenAiProvider,
};
use cayw_providers::{AnthropicProvider, GeminiMode, GeminiProvider, ResponsesProvider};
use reqwest::{Url, header::HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderService {
    Openai,
    Anthropic,
    Gemini,
    Magpie,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderApi {
    ChatCompletions,
    Responses,
    Messages,
    StreamGenerateContent,
    GenerateContent,
}

/// One model-service configuration. An optional credential is stored directly in
/// the same private local file. Absence explicitly selects a service with no authentication.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    service: ProviderService,
    api: ProviderApi,
    id: String,
    base_url: String,
    api_version: String,
    /// No CAYW-imposed per-request output limit when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u64>,
    /// Model context window in tokens. Absent values stay absent; a later
    /// context budget may apply its own conservative default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_window: Option<u64>,
    /// Optional tokenizer id. This stores the name only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tokenizer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
}

/// Host-selected adapter and model, ready for the existing `Runtime::open` interface.
#[derive(Clone)]
pub struct ConfiguredProvider {
    pub provider: Arc<dyn Provider>,
    pub model: Model,
}

#[derive(PartialEq, Eq, Hash)]
struct ModelRoute {
    base_url: String,
    credential: Option<[u8; 32]>,
    model: String,
}

// Configured providers are built independently by each workspace and can be
// rebuilt during model selection. Identical routes in this process share the
// same capacity state for as long as any of their adapters is alive.
static MODEL_CAPACITY: LazyLock<Mutex<HashMap<ModelRoute, Weak<ProviderCapacity>>>> =
    LazyLock::new(Mutex::default);

struct QueuedProvider {
    provider: Arc<dyn Provider>,
    capacity: Arc<ProviderCapacity>,
}

impl Provider for QueuedProvider {
    fn stream(&self, request: ModelRequest, cancel: CancellationToken) -> AssistantStream {
        self.provider.stream(request, cancel)
    }

    fn capacity(&self) -> Option<Arc<ProviderCapacity>> {
        Some(self.capacity.clone())
    }
}

fn invalid(reason: &str) -> RuntimeError {
    RuntimeError::InvalidInput(format!("model configuration {reason}"))
}

impl ProviderConfig {
    /// Reject unsupported and contradictory settings before loading a key or making requests.
    ///
    /// `service` selects the wire protocol adapter. `base_url` is an explicit
    /// host choice: any deployment prefix, hostname and port are accepted so a
    /// host can select a gateway or a local fixture. Adapting the path does not
    /// mark that deployment as verified; see the provider README.
    pub fn validate(&self) -> Result<(), RuntimeError> {
        self.validated_base_url().map(drop)
    }

    fn validated_base_url(&self) -> Result<Url, RuntimeError> {
        let expected_version = match (self.service, self.api) {
            (ProviderService::Openai, ProviderApi::ChatCompletions | ProviderApi::Responses) => {
                "v1"
            }
            (ProviderService::Magpie, ProviderApi::ChatCompletions | ProviderApi::Responses) => {
                "v1"
            }
            (ProviderService::Magpie, ProviderApi::Messages) => "2023-06-01",
            (
                ProviderService::Magpie,
                ProviderApi::StreamGenerateContent | ProviderApi::GenerateContent,
            ) => "v1beta",
            (ProviderService::Anthropic, ProviderApi::Messages) => "2023-06-01",
            (
                ProviderService::Gemini,
                ProviderApi::StreamGenerateContent | ProviderApi::GenerateContent,
            ) => "v1beta",
            _ => return Err(invalid("service and API do not match")),
        };
        if self.api_version != expected_version {
            return Err(invalid(
                "API version is unsupported for the selected adapter",
            ));
        }
        if self.max_output_tokens == Some(0) {
            return Err(invalid("max_output_tokens must be positive when set"));
        }
        if self.api == ProviderApi::Messages && self.max_output_tokens.is_none() {
            return Err(invalid("max_output_tokens is required by the Messages API"));
        }
        if let Some(window) = self.context_window
            && !(1..=cayw_context::MAX_CONTEXT_WINDOW).contains(&window)
        {
            return Err(invalid(&format!(
                "context_window must be from 1 to {} tokens when set",
                cayw_context::MAX_CONTEXT_WINDOW
            )));
        }
        if let Some(tokenizer) = &self.tokenizer
            && (tokenizer.is_empty()
                || tokenizer.len() > 80
                || !tokenizer.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/')
                }))
        {
            return Err(invalid(
                "tokenizer must contain 1..80 letters, digits, '.', '_', '-' or '/'",
            ));
        }
        if self.id.is_empty()
            || self.id.len() > 256
            || !self.id.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/' | b':')
            })
        {
            return Err(invalid("model id must be an explicit model name"));
        }
        if matches!(
            self.api,
            ProviderApi::StreamGenerateContent | ProviderApi::GenerateContent
        ) {
            let id = self.id.strip_prefix("models/").unwrap_or(&self.id);
            let segments: Vec<_> = id.split('/').collect();
            let max_segments = if self.service == ProviderService::Magpie {
                2
            } else {
                1
            };
            if segments.len() > max_segments
                || segments.iter().any(|segment| {
                    segment.is_empty()
                        || matches!(*segment, "." | "..")
                        || !segment.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
                        })
                })
            {
                return Err(invalid("Gemini model id has unsupported path segments"));
            }
        }
        if let Some(key) = &self.api_key
            && (key.trim().is_empty() || HeaderValue::from_str(key).is_err())
        {
            return Err(invalid("api_key must be a nonempty HTTP header value"));
        }
        let base = Url::parse(&self.base_url).map_err(|_| invalid("base_url is invalid"))?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(invalid(
                "base_url must be an absolute HTTP(S) URL without credentials, query or fragment",
            ));
        }
        // The host explicitly selected this deployment. The adapter appends its
        // protocol suffix to the existing base path. Acceptance is not verification.
        Ok(base)
    }

    /// The explicit model name selected by the host.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether the private configuration contains a credential value.
    pub fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }

    /// Recommended minimum context window for the main session (`128K` tokens).
    pub const RECOMMENDED_MAIN_SESSION_WINDOW: u64 = 128 * 1024;

    /// Whether an explicit `context_window` was configured for this model.
    pub fn has_context_window(&self) -> bool {
        self.context_window.is_some()
    }

    /// User-facing advisory when `context_window` is omitted or below the
    /// recommended main-session size. Never blocks execution.
    pub fn context_window_warning(&self, main_session: bool) -> Option<String> {
        match self.context_window {
            None => Some(format!(
                "提示：模型 `{}` 未配置 context_window，补充前按默认窗口运行；建议在 `cayw conf` 中补充真实窗口。",
                self.id
            )),
            Some(window) if main_session && window < Self::RECOMMENDED_MAIN_SESSION_WINDOW => {
                Some(format!(
                    "提示：主 session 当前模型 `{}` 的 context_window 为 {window}，低于推荐的 {}（128K）；仍可继续运行。",
                    self.id,
                    Self::RECOMMENDED_MAIN_SESSION_WINDOW
                ))
            }
            Some(_) => None,
        }
    }

    /// Apply an explicit settings update without exposing a stored credential to the caller.
    /// Omitting a key preserves it only while the credential destination is unchanged.
    pub fn merge_saved_api_key(
        &mut self,
        previous: Option<&Self>,
        clear_api_key: bool,
    ) -> Result<(), RuntimeError> {
        if clear_api_key {
            if self.api_key.is_some() {
                return Err(invalid("cannot set and clear api_key in the same update"));
            }
            return Ok(());
        }
        if self.api_key.is_some() {
            return Ok(());
        }
        let Some(previous) = previous.filter(|config| config.api_key.is_some()) else {
            return Ok(());
        };
        if self.service != previous.service
            || self.api != previous.api
            || self.base_url != previous.base_url
            || self.api_version != previous.api_version
        {
            return Err(invalid(
                "changed the credential destination; provide a new api_key or explicitly clear the saved key",
            ));
        }
        self.api_key.clone_from(&previous.api_key);
        Ok(())
    }

    /// A diagnostic/settings view that never returns the stored credential.
    pub fn public_view(&self) -> Value {
        let mut view = json!({
            "service": self.service,
            "api": self.api,
            "id": self.id,
            "base_url": self.base_url,
            "api_version": self.api_version,
            "authentication": if self.api_key.is_some() { "plain_file" } else { "none" },
        });
        if let Some(limit) = self.max_output_tokens {
            view["max_output_tokens"] = json!(limit);
        }
        if let Some(window) = self.context_window {
            view["context_window"] = json!(window);
        }
        if let Some(tokenizer) = &self.tokenizer {
            view["tokenizer"] = json!(tokenizer);
        }
        view
    }

    /// Construct a lazy adapter without making a model request. A missing key means
    /// this configured local service explicitly uses no authentication.
    pub fn build(&self) -> Result<ConfiguredProvider, RuntimeError> {
        let base_url = self.validated_base_url()?;
        let mut provider: Arc<dyn Provider> = match self.api {
            ProviderApi::ChatCompletions => {
                // Keep redirects and automatic retries off. Environment proxy
                // discovery and TLS certificate verification stay at the reqwest default.
                let client = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .build()
                    .map_err(|_| invalid("cannot create the HTTP client"))?;
                let adapter = match &self.api_key {
                    Some(key) => OpenAiProvider::new(&self.base_url, key.clone()),
                    None => OpenAiProvider::without_auth(&self.base_url),
                }
                .map_err(|_| invalid("cannot construct the selected adapter"))?;
                let adapter = if self.service == ProviderService::Magpie
                    && self.id == "opencode-go/glm-5.3"
                {
                    // This route uses Zhipu's request fields. Omitting the
                    // thinking field does not implement ThinkingLevel::Off.
                    adapter.with_zhipu_chat()
                } else {
                    adapter
                };
                Arc::new(adapter.with_client(client))
            }
            ProviderApi::Responses => Arc::new(
                match &self.api_key {
                    Some(key) => ResponsesProvider::new(&self.base_url, key.clone()),
                    None => ResponsesProvider::without_auth(&self.base_url),
                }
                .map_err(|_| invalid("cannot construct the selected adapter"))?,
            ),
            ProviderApi::Messages => Arc::new(
                match &self.api_key {
                    Some(key) => AnthropicProvider::new(&self.base_url, key.clone()),
                    None => AnthropicProvider::without_auth(&self.base_url),
                }
                .map_err(|_| invalid("cannot construct the selected adapter"))?,
            ),
            ProviderApi::StreamGenerateContent | ProviderApi::GenerateContent => {
                let mut adapter = match &self.api_key {
                    Some(key) => GeminiProvider::new(&self.base_url, key.clone()),
                    None => GeminiProvider::without_auth(&self.base_url),
                }
                .map_err(|_| invalid("cannot construct the selected adapter"))?
                .with_mode(if self.api == ProviderApi::GenerateContent {
                    GeminiMode::GenerateContent
                } else {
                    GeminiMode::StreamGenerateContent
                });
                if self.service == ProviderService::Magpie {
                    adapter = adapter.with_gateway_routes();
                }
                Arc::new(adapter)
            }
        };
        let name = match self.service {
            ProviderService::Openai => "openai",
            ProviderService::Anthropic => "anthropic",
            ProviderService::Gemini => "gemini",
            ProviderService::Magpie => {
                let route = ModelRoute {
                    base_url: base_url.as_str().trim_end_matches('/').to_owned(),
                    credential: self.api_key.as_ref().map(|key| Sha256::digest(key).into()),
                    model: self.id.clone(),
                };
                let mut routes = crate::lock(&MODEL_CAPACITY);
                routes.retain(|_, gate| gate.strong_count() > 0);
                let capacity = match routes.get(&route).and_then(Weak::upgrade) {
                    Some(capacity) => capacity,
                    None => {
                        let capacity = Arc::new(ProviderCapacity::default());
                        routes.insert(route, Arc::downgrade(&capacity));
                        capacity
                    }
                };
                provider = Arc::new(QueuedProvider { provider, capacity });
                "magpie"
            }
        };
        let mut model = Model::new(name, &self.id);
        model.max_output_tokens = self.max_output_tokens;
        model.context_window = self.context_window;
        Ok(ConfiguredProvider { provider, model })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(base_url: &str, api_key: Option<&str>) -> ProviderConfig {
        ProviderConfig {
            service: ProviderService::Openai,
            api: ProviderApi::ChatCompletions,
            id: "example-model".into(),
            base_url: base_url.into(),
            api_version: "v1".into(),
            max_output_tokens: Some(4096),
            context_window: None,
            tokenizer: None,
            api_key: api_key.map(str::to_owned),
        }
    }

    #[test]
    fn build_carries_the_configured_context_window_into_the_model() {
        let mut configured = profile("https://api.example/v1", None);
        configured.context_window = Some(65_536);
        configured.max_output_tokens = Some(8_192);
        let built = configured.build().unwrap();
        assert_eq!(built.model.context_window, Some(65_536));
        assert_eq!(built.model.max_output_tokens, Some(8_192));
    }

    #[test]
    fn omitted_api_key_preserves_the_same_credential_destination() {
        let previous = profile("https://api.example/v1", Some("saved-secret"));
        let mut update = profile("https://api.example/v1", None);
        update.merge_saved_api_key(Some(&previous), false).unwrap();
        assert!(update.has_api_key());
        assert_eq!(update.public_view()["authentication"], "plain_file");
    }

    #[test]
    fn clearing_api_key_is_explicit_and_cannot_set_a_replacement() {
        let previous = profile("https://api.example/v1", Some("saved-secret"));
        let mut cleared = profile("https://api.example/v1", None);
        cleared.merge_saved_api_key(Some(&previous), true).unwrap();
        assert!(!cleared.has_api_key());

        let mut contradictory = profile("https://api.example/v1", Some("replacement"));
        assert!(
            contradictory
                .merge_saved_api_key(Some(&previous), true)
                .is_err()
        );
    }

    #[test]
    fn omitted_api_key_cannot_cross_adapter_or_version_boundaries() {
        let previous = profile("https://api.example/v1", Some("saved-secret"));
        let mut changed_api = profile("https://api.example/v1", None);
        changed_api.api = ProviderApi::Responses;
        assert!(
            changed_api
                .merge_saved_api_key(Some(&previous), false)
                .is_err()
        );
        assert!(!changed_api.has_api_key());
        let mut changed_version = profile("https://api.example/v1", None);
        changed_version.api_version = "v2".into();
        assert!(
            changed_version
                .merge_saved_api_key(Some(&previous), false)
                .is_err()
        );
        assert!(!changed_version.has_api_key());
    }

    #[test]
    fn omitted_api_key_cannot_move_a_saved_secret_to_another_endpoint() {
        let previous = profile("https://api.example/v1", Some("saved-secret"));
        let mut update = profile("https://other.example/v1", None);
        let error = update
            .merge_saved_api_key(Some(&previous), false)
            .unwrap_err();
        assert!(error.to_string().contains("credential destination"));
        assert!(!update.has_api_key());
    }
}
