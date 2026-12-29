//! The `analyze` op's keyword source (#121): a vision LLM behind an
//! OpenAI-compatible chat-completions endpoint — llama.cpp's
//! `llama-server` (`POST {LLM_URL}/chat/completions`). Blocking (`ureq`),
//! called from the op's wait step, never holding a CPU permit.
//!
//! Any failure — transport, timeout, an HTTP error, an answer without a
//! usable keyword list — is an `Err` the op turns into "no keywords": the
//! task still completes with its colours (decision 2 of #121).

use std::time::Duration;

use base64::Engine;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};

use crate::api::normalize_keywords;

/// The instruction sent with every image. Precision over recall (#121): no
/// keyword is better than a wrong one, so 5 is only a suggestion, 0 is a
/// valid answer and nothing is to be guessed.
const PROMPT: &str = "List keywords that describe this photo, for searching a photo library. \
Only include keywords you are confident are clearly visible in the image: objects, scene, \
setting (indoor/outdoor), activities, weather or lighting. About 5 is typical, but return \
fewer or none rather than a doubtful one (at most 20). Do not guess and do not invent context \
you cannot see, such as places, names, dates or events. Return ONLY a JSON array of short \
lowercase English keywords (1-3 words each), nothing else; return [] when unsure. \
Example: [\"beach\",\"sunset\",\"waves\",\"person\",\"outdoor\"]";
/// Low temperature: stable keywords for the same image.
const TEMPERATURE: f32 = 0.2;
/// Room for 20 short keywords in JSON, not for an essay.
const MAX_TOKENS: u32 = 300;

/// Where the LLM is (`BYTEBURROW_WORKER__LLM_*`). `Debug` redacts the key.
#[derive(Clone)]
pub struct LlmSettings {
    /// Base URL of the OpenAI-compatible API, e.g. `http://127.0.0.1:8080/v1`.
    pub url: String,
    /// The `model` field; omitted when unset (llama-server serves one).
    pub model: Option<String>,
    /// Sent as `Authorization: Bearer …` when set.
    pub api_key: Option<SecretString>,
    /// Whole-request timeout.
    pub timeout: Duration,
}

impl std::fmt::Debug for LlmSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmSettings")
            .field("url", &self.url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// The chat-completions client.
pub struct Llm {
    agent: ureq::Agent,
    endpoint: String,
    model: Option<String>,
    bearer: Option<SecretString>,
}

impl Llm {
    pub fn new(settings: &LlmSettings) -> Self {
        let agent = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .timeout_global(Some(settings.timeout))
                .build(),
        );
        Self {
            agent,
            endpoint: format!("{}/chat/completions", settings.url.trim_end_matches('/')),
            model: settings.model.clone(),
            bearer: settings
                .api_key
                .as_ref()
                .map(|k| SecretString::from(format!("Bearer {}", k.expose_secret()))),
        }
    }

    /// The keywords the LLM gives the JPEG `image`, normalised
    /// ([`normalize_keywords`]); `Err` says why there are none.
    pub fn keywords(&self, jpeg: &[u8]) -> Result<Vec<String>, String> {
        let mut request = self.agent.post(&self.endpoint);
        if let Some(bearer) = &self.bearer {
            request = request.header("Authorization", bearer.expose_secret());
        }
        let answer: Value = request
            .send_json(self.body(jpeg))
            .map_err(|e| format!("LLM request failed: {e}"))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("unreadable LLM response: {e}"))?;
        let content = answer["choices"][0]["message"]["content"]
            .as_str()
            .ok_or("the LLM response has no message content")?;
        parse_keywords(content).ok_or_else(|| "no keyword list in the LLM answer".to_string())
    }

    fn body(&self, jpeg: &[u8]) -> Value {
        let image = base64::engine::general_purpose::STANDARD.encode(jpeg);
        let mut body = json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": PROMPT},
                    {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{image}")}},
                ],
            }],
            "temperature": TEMPERATURE,
            "max_tokens": MAX_TOKENS,
            "stream": false,
            // Qwen-style reasoning models would spend the token budget
            // thinking; llama-server passes this to the chat template.
            "chat_template_kwargs": {"enable_thinking": false},
        });
        if let Some(model) = &self.model {
            body["model"] = model.as_str().into();
        }
        body
    }
}

/// The normalised keywords of the first JSON array of strings in `text` —
/// alone, in a code fence or amid prose. An empty array is the model's
/// "nothing it is sure of": `Some` of no keywords, stored as such. `None`
/// when there is no array or a non-empty one holds no usable keyword.
pub(crate) fn parse_keywords(text: &str) -> Option<Vec<String>> {
    text.char_indices()
        .filter(|(_, c)| *c == '[')
        .find_map(|(i, _)| {
            let items = serde_json::Deserializer::from_str(&text[i..])
                .into_iter::<Vec<Value>>()
                .next()?
                .ok()?;
            if items.is_empty() {
                return Some(Vec::new());
            }
            let words: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            let keywords = normalize_keywords(&words);
            (!keywords.is_empty()).then_some(keywords)
        })
}

#[cfg(test)]
pub(crate) mod tests;
