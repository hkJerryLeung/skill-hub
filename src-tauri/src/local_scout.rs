use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;
use std::time::Duration;

const MODEL_RESPONSE_LIMIT: u64 = 4 * 1024 * 1024;

pub(crate) fn model_json<T: serde::de::DeserializeOwned>(reader: impl Read) -> Result<T, String> {
    let mut bytes = Vec::new();
    reader
        .take(MODEL_RESPONSE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Cannot read the model response: {error}"))?;
    if bytes.len() as u64 > MODEL_RESPONSE_LIMIT {
        return Err("The model response exceeded 4 MiB".into());
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("Invalid model response: {error}"))
}

const SCOUT_SYSTEM_PROMPT: &str = "You are AI Install inside Skill Gate. Help the user find existing GitHub-hosted AI agent skills. Return strict JSON only. The JSON shape is {\"message\":\"short answer\",\"recommendations\":[{\"title\":\"skill title\",\"github_url\":\"https://github.com/owner/repo or tree URL\",\"skill_name\":\"optional folder or skill id\",\"reason\":\"why this fits\",\"confidence\":0.0}]}. Recommend only GitHub URLs. If you are unsure, say so in message and return fewer recommendations.";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalSkillModel {
    pub id: String,
    pub provider: String,
    pub provider_label: String,
    pub base_url: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillScoutRequest {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SkillScoutResponse {
    pub message: String,
    pub recommendations: Vec<SkillScoutRecommendation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SkillScoutRecommendation {
    pub title: String,
    pub github_url: String,
    #[serde(default)]
    pub skill_name: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub confidence: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaModel>,
}

#[derive(Debug, Deserialize)]
struct OllamaModel {
    name: String,
}

#[derive(Debug, Deserialize)]
struct OpenAiModelsResponse {
    #[serde(default)]
    data: Vec<OpenAiModel>,
}

#[derive(Debug, Deserialize)]
struct OpenAiModel {
    id: String,
}

#[derive(Debug, Deserialize)]
struct OpenAiChatResponse {
    choices: Vec<OpenAiChoice>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoice {
    message: OpenAiMessage,
}

#[derive(Debug, Deserialize)]
struct OpenAiMessage {
    content: Value,
}

#[derive(Debug, Deserialize)]
struct OllamaChatResponse {
    message: OllamaChatMessage,
}

#[derive(Debug, Deserialize)]
struct OllamaChatMessage {
    content: String,
}

pub fn detect_local_skill_models() -> Vec<LocalSkillModel> {
    let Ok(client) = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(700))
        .build()
    else {
        return Vec::new();
    };

    probe_models(
        &client,
        "http://localhost:11434",
        "http://localhost:1234/v1",
        "http://localhost:8080/v1",
    )
}

fn probe_models(
    client: &Client,
    ollama: &str,
    studio: &str,
    compatible: &str,
) -> Vec<LocalSkillModel> {
    // Fixed fan-out of three independent local probes. One unavailable
    // runtime must not delay the others or discard their answers.
    let mut models = std::thread::scope(|scope| {
        let first = scope.spawn(|| detect_ollama_models(client, ollama).unwrap_or_default());
        let second =
            scope.spawn(|| detect_openai_models(client, studio, "LM Studio").unwrap_or_default());
        let mut results =
            detect_openai_models(client, compatible, "OpenAI-compatible").unwrap_or_default();
        results.extend(first.join().unwrap_or_default());
        results.extend(second.join().unwrap_or_default());
        results
    });

    models.sort_by(|left, right| {
        left.provider_label
            .cmp(&right.provider_label)
            .then(left.model.cmp(&right.model))
    });
    models.dedup_by(|left, right| left.id == right.id);
    models
}

pub(crate) fn model_endpoint(base_url: &str) -> Result<reqwest::Url, String> {
    let base = reqwest::Url::parse(base_url.trim()).map_err(|_| "Enter a valid model base URL")?;
    if !matches!(base.scheme(), "http" | "https")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(
            "Use an HTTP or HTTPS model base URL without credentials, query or fragment.".into(),
        );
    }
    Ok(base)
}

pub(crate) fn model_client(base_url: &str) -> Result<Client, String> {
    let base = model_endpoint(base_url)?;
    // Do not forward the user's prompt or skill excerpts to another endpoint.
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::none());
    if matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|error| format!("Failed to create model client: {error}"))
}

pub fn chat_with_local_skill_scout(
    request: SkillScoutRequest,
) -> Result<SkillScoutResponse, String> {
    let prompt = request.prompt.trim();
    if prompt.is_empty() {
        return Err(String::from("Ask AI Install what kind of skill you need"));
    }
    if request.model.trim().is_empty() {
        return Err(String::from("Choose or enter a local model first"));
    }
    if request.base_url.trim().is_empty() {
        return Err(String::from("Local model base URL cannot be empty"));
    }

    let client = model_client(&request.base_url)?;

    let content = match request.provider.as_str() {
        "ollama" => chat_with_ollama(&client, &request, prompt),
        "openai_compatible" => chat_with_openai_compatible(&client, &request, prompt),
        other => Err(format!("Unsupported local model provider: {}", other)),
    }?;

    parse_skill_scout_response(&content)
}

pub fn parse_skill_scout_response(raw: &str) -> Result<SkillScoutResponse, String> {
    let json_payload = extract_json_payload(raw)?;
    let mut parsed: SkillScoutResponse = serde_json::from_str(json_payload)
        .map_err(|error| format!("Failed to parse skill scout JSON: {}", error))?;

    parsed.message = parsed.message.trim().to_string();
    parsed.recommendations = parsed
        .recommendations
        .into_iter()
        .map(normalize_recommendation)
        .filter(|recommendation| recommendation.github_url.starts_with("https://github.com/"))
        .collect();

    Ok(parsed)
}

fn detect_ollama_models(client: &Client, base_url: &str) -> Result<Vec<LocalSkillModel>, String> {
    let response = client
        .get(format!("{}/api/tags", base_url.trim_end_matches('/')))
        .send()
        .map_err(|error| format!("Failed to contact Ollama: {}", error))?
        .error_for_status()
        .map_err(|error| format!("Ollama returned an error: {}", error))?;
    let response: OllamaTagsResponse = model_json(response)?;

    Ok(response
        .models
        .into_iter()
        .filter(|model| !model.name.trim().is_empty())
        .map(|model| LocalSkillModel {
            id: format!("ollama:{}:{}", base_url, model.name),
            provider: String::from("ollama"),
            provider_label: String::from("Ollama"),
            base_url: base_url.to_string(),
            model: model.name,
        })
        .collect())
}

fn detect_openai_models(
    client: &Client,
    base_url: &str,
    provider_label: &str,
) -> Result<Vec<LocalSkillModel>, String> {
    let response = client
        .get(format!("{}/models", base_url.trim_end_matches('/')))
        .send()
        .map_err(|error| format!("Failed to contact {}: {}", provider_label, error))?
        .error_for_status()
        .map_err(|error| format!("{} returned an error: {}", provider_label, error))?;
    let response: OpenAiModelsResponse = model_json(response)?;

    Ok(response
        .data
        .into_iter()
        .filter(|model| !model.id.trim().is_empty())
        .map(|model| LocalSkillModel {
            id: format!("openai_compatible:{}:{}", base_url, model.id),
            provider: String::from("openai_compatible"),
            provider_label: provider_label.to_string(),
            base_url: base_url.to_string(),
            model: model.id,
        })
        .collect())
}

fn chat_with_openai_compatible(
    client: &Client,
    request: &SkillScoutRequest,
    prompt: &str,
) -> Result<String, String> {
    let response = client
        .post(format!(
            "{}/chat/completions",
            request.base_url.trim_end_matches('/')
        ))
        .json(&json!({
            "model": request.model.trim(),
            "temperature": 0.2,
            "messages": [
                { "role": "system", "content": SCOUT_SYSTEM_PROMPT },
                { "role": "user", "content": prompt }
            ]
        }))
        .send()
        .map_err(|error| format!("Failed to call local model: {}", error))?
        .error_for_status()
        .map_err(|error| format!("Local model returned an error: {}", error))?;
    let response: OpenAiChatResponse = model_json(response)?;

    let message = response
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| String::from("Local model response had no choices"))?
        .message
        .content;

    extract_message_content(message)
}

fn chat_with_ollama(
    client: &Client,
    request: &SkillScoutRequest,
    prompt: &str,
) -> Result<String, String> {
    let response = client
        .post(format!(
            "{}/api/chat",
            request.base_url.trim_end_matches('/')
        ))
        .json(&json!({
            "model": request.model.trim(),
            "stream": false,
            "messages": [
                { "role": "system", "content": SCOUT_SYSTEM_PROMPT },
                { "role": "user", "content": prompt }
            ]
        }))
        .send()
        .map_err(|error| format!("Failed to call Ollama: {}", error))?
        .error_for_status()
        .map_err(|error| format!("Ollama returned an error: {}", error))?;
    let response: OllamaChatResponse = model_json(response)?;

    Ok(response.message.content)
}

fn extract_message_content(content: Value) -> Result<String, String> {
    if let Some(text) = content.as_str() {
        return Ok(text.to_string());
    }

    if let Some(parts) = content.as_array() {
        let text = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("");
        if !text.trim().is_empty() {
            return Ok(text);
        }
    }

    Err(String::from(
        "Unsupported local model message content shape",
    ))
}

fn extract_json_payload(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    let without_fence = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|value| value.trim().strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);

    if without_fence.starts_with('{') && without_fence.ends_with('}') {
        return Ok(without_fence);
    }

    let start = without_fence
        .find('{')
        .ok_or_else(|| String::from("AI Install response did not include JSON"))?;
    let end = without_fence
        .rfind('}')
        .ok_or_else(|| String::from("AI Install response did not include complete JSON"))?;

    without_fence
        .get(start..=end)
        .ok_or_else(|| "AI Install returned incomplete JSON".into())
}

fn normalize_recommendation(
    mut recommendation: SkillScoutRecommendation,
) -> SkillScoutRecommendation {
    recommendation.title = recommendation.title.trim().to_string();
    recommendation.github_url = recommendation
        .github_url
        .trim()
        .trim_end_matches('/')
        .to_string();
    recommendation.reason = recommendation.reason.trim().to_string();
    recommendation.skill_name = recommendation.skill_name.and_then(|value| {
        let trimmed = value.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    });
    recommendation
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_or_reversed_fragments_return_an_error_without_panicking() {
        for raw in [
            "",
            "No answer",
            "{",
            "}",
            "} text {",
            "Answer }\n\n{incomplete",
        ] {
            assert!(parse_skill_scout_response(raw).is_err());
        }
        let answer = parse_skill_scout_response(
            r#"Here is the result. {"message":"  Done  ","recommendations":[]} End."#,
        )
        .unwrap();
        assert_eq!(answer.message, "Done");
    }

    #[test]
    fn response_boundary_accepts_a_complete_document_but_not_a_truncated_prefix() {
        let mut bytes = br#"{"models":[{"name":"local"}]}"#.to_vec();
        bytes.resize(MODEL_RESPONSE_LIMIT as usize, b' ');
        let parsed: OllamaTagsResponse = model_json(&bytes[..]).unwrap();
        assert_eq!(parsed.models[0].name, "local");
        bytes.push(b' ');
        assert!(model_json::<OllamaTagsResponse>(&bytes[..])
            .unwrap_err()
            .contains("4 MiB"));
    }

    #[test]
    fn parses_plain_json_skill_scout_response() {
        let parsed = parse_skill_scout_response(
            r#"{
              "message": "I found two good candidates.",
              "recommendations": [
                {
                  "title": "PDF Toolkit",
                  "github_url": "https://github.com/example/skills/tree/main/pdf-toolkit",
                  "skill_name": "pdf-toolkit",
                  "reason": "Focused on PDF extraction and summarisation.",
                  "confidence": 0.86
                }
              ]
            }"#,
        )
        .unwrap();

        assert_eq!(parsed.message, "I found two good candidates.");
        assert_eq!(parsed.recommendations[0].title, "PDF Toolkit");
        assert_eq!(
            parsed.recommendations[0].github_url,
            "https://github.com/example/skills/tree/main/pdf-toolkit",
        );
    }

    #[test]
    fn parses_json_inside_markdown_fence() {
        let parsed = parse_skill_scout_response(
            r#"```json
            {
              "message": "Use this one.",
              "recommendations": [
                {
                  "title": "Research Helper",
                  "github_url": "https://github.com/example/research-helper",
                  "reason": "Good match for research workflows."
                }
              ]
            }
            ```"#,
        )
        .unwrap();

        assert_eq!(parsed.recommendations[0].title, "Research Helper");
        assert_eq!(parsed.recommendations[0].skill_name, None);
        assert_eq!(parsed.recommendations[0].confidence, None);
    }
}
