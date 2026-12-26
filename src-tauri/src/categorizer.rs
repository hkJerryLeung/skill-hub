use crate::local_scout::{model_client, model_endpoint, model_json};
use crate::settings::AppSettings;
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

const SYSTEM_PROMPT: &str = "You categorize AI agent skills. Return strict JSON with keys category_slug, confidence, and reason. category_slug must be one of: document-processing, development-code-tools, data-analysis, business-marketing, communication-writing, creative-media, productivity-organization, collaboration-project-management, security-systems, uncategorized.";

#[derive(Debug, Clone, PartialEq)]
pub struct ClassificationResult {
    pub category_slug: String,
    pub confidence: Option<f64>,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawClassificationResult {
    category_slug: String,
    confidence: f64,
    reason: Option<String>,
}

fn parse_chat_completion_response(payload: &Value) -> Result<ClassificationResult, String> {
    let content = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .ok_or_else(|| {
            String::from("Chat completion response missing choices[0].message.content")
        })?;

    let text = if let Some(text) = content.as_str() {
        text.to_string()
    } else if let Some(parts) = content.as_array() {
        parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<String>()
    } else {
        return Err(String::from(
            "Unsupported chat completion message content shape",
        ));
    };

    let parsed: RawClassificationResult = serde_json::from_str(&text)
        .map_err(|error| format!("Failed to parse classifier JSON content: {}", error))?;
    if !crate::scanner::is_valid_shared_library_category_slug(&parsed.category_slug) {
        return Err("Classifier returned an unknown category".into());
    }
    if !(0.0..=1.0).contains(&parsed.confidence) {
        return Err("Classifier confidence must be between 0 and 1".into());
    }

    Ok(ClassificationResult {
        category_slug: parsed.category_slug,
        confidence: Some(parsed.confidence),
        reason: parsed.reason,
    })
}

fn read_bounded_file(path: &Path, limit: usize) -> Option<String> {
    // At most four bytes per Unicode scalar, even for a very large README.
    let content = crate::scanner::read_text_prefix(path, limit.saturating_mul(4))?;
    Some(content.chars().take(limit).collect())
}

fn build_skill_prompt(skill_dir: &Path) -> String {
    let skill_md = read_bounded_file(&skill_dir.join("SKILL.md"), 6_000).unwrap_or_default();
    let readme = read_bounded_file(&skill_dir.join("README.md"), 2_000).unwrap_or_default();
    let mut names = fs::read_dir(skill_dir)
        .ok()
        .into_iter()
        .flat_map(|entries| entries.flatten())
        .filter(|entry| {
            entry
                .file_type()
                .is_ok_and(|kind| kind.is_file() || kind.is_dir())
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .take(128)
        .collect::<Vec<_>>();
    names.sort();
    let root_files: String = names.join(", ").chars().take(2000).collect();

    format!(
        "Skill folder: {}\nRoot files: {}\n\nSKILL.md:\n{}\n\nREADME.md:\n{}",
        skill_dir.file_name().unwrap_or_default().to_string_lossy(),
        root_files,
        skill_md,
        readme
    )
}

pub(crate) fn validate_preferences(settings: &AppSettings) -> Result<(), String> {
    if !(0.0..=1.0).contains(&settings.categorization_confidence_threshold) {
        return Err("Confidence threshold must be between 0 and 1".into());
    }
    if !settings.categorization_enabled {
        return Ok(());
    }

    if settings.categorization_base_url.trim().is_empty()
        || settings.categorization_model.trim().is_empty()
    {
        return Err(
            "Enter a provider URL and model in Settings before categorizing skills.".into(),
        );
    }
    model_endpoint(&settings.categorization_base_url)?;
    Ok(())
}

pub(crate) fn validate(settings: &AppSettings) -> Result<(), String> {
    if !settings.categorization_enabled {
        return Err("Categorization is disabled in Settings".into());
    }
    validate_preferences(settings)
}

pub fn categorize_skill_directory(
    skill_dir: &Path,
    settings: &AppSettings,
) -> Result<ClassificationResult, String> {
    validate(settings)?;
    let base = settings
        .categorization_base_url
        .trim()
        .trim_end_matches('/');
    let url = format!("{}/chat/completions", base);
    let user_prompt = build_skill_prompt(skill_dir);
    let client = model_client(base)?;
    let mut request = client.post(url).json(&json!({
        "model": settings.categorization_model.trim(),
        "temperature": 0,
        "messages": [
            { "role": "system", "content": SYSTEM_PROMPT },
            { "role": "user", "content": user_prompt }
        ]
    }));

    if !settings.categorization_api_key.trim().is_empty() {
        request = request.bearer_auth(settings.categorization_api_key.trim());
    }

    let response = request
        .send()
        .map_err(|error| format!("Failed to call categorization provider: {}", error))?
        .error_for_status()
        .map_err(|error| format!("Categorization provider returned an error: {}", error))?;

    let parsed = parse_chat_completion_response(&model_json(response)?)?;
    if parsed.confidence.unwrap_or(0.0) < settings.categorization_confidence_threshold {
        return Ok(ClassificationResult {
            category_slug: String::from("uncategorized"),
            confidence: parsed.confidence,
            reason: parsed.reason,
        });
    }

    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_category_or_missing_score_is_not_a_classification() {
        for result in [
            json!({"category_slug": "not-in-the-library", "confidence": 0.9}),
            json!({"category_slug": "creative-media"}),
            json!({"category_slug": "data-analysis", "confidence": -0.1}),
            json!({"category_slug": "data-analysis", "confidence": 1.01}),
        ] {
            let response = json!({"choices": [{"message": {"content": result.to_string()}}]});
            assert!(
                parse_chat_completion_response(&response).is_err(),
                "{result}"
            );
        }
    }

    #[test]
    fn provider_configuration_must_identify_a_chat_endpoint() {
        let mut settings = AppSettings {
            categorization_enabled: true,
            categorization_model: "sample".into(),
            ..Default::default()
        };
        for invalid in [
            "",
            "no host",
            "file:///tmp/test",
            "http://localhost:1234/v1?test",
            "https://user@example.org",
        ] {
            settings.categorization_base_url = invalid.into();
            assert!(validate(&settings).is_err(), "{invalid}");
        }
        for valid in [
            " http://localhost:1234/v1/ ",
            "https://example.org/ai/api/v1",
        ] {
            settings.categorization_base_url = valid.into();
            validate(&settings).unwrap();
        }
    }

    #[test]
    fn prompt_includes_only_visible_names_and_short_regular_text_excerpts() {
        let root = tempfile::tempdir().unwrap();
        let skill = root.path().join("private-parent").join("captions");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            format!("{}tail-marker", "字".repeat(6000)),
        )
        .unwrap();
        fs::write(skill.join(".private-notes"), "unrelated").unwrap();
        fs::write(skill.join("visible.txt"), "do not include the contents").unwrap();
        #[cfg(unix)]
        {
            let outside = root.path().join("other.md");
            fs::write(&outside, "unrelated external notes").unwrap();
            std::os::unix::fs::symlink(outside, skill.join("README.md")).unwrap();
        }
        let prompt = build_skill_prompt(&skill);
        assert_eq!(prompt.matches('字').count(), 6000);
        assert!(prompt.contains("captions"));
        assert!(prompt.contains("visible.txt"));
        for absent in [
            "private-parent",
            ".private-notes",
            "tail-marker",
            "do not include",
            "unrelated",
        ] {
            assert!(!prompt.contains(absent), "unexpected field {absent}");
        }
    }

    #[test]
    fn unicode_prefix_stops_before_a_partial_character() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("SKILL.md");
        fs::write(&path, "🖥️工具🧰⏳字").unwrap();
        assert_eq!(read_bounded_file(&path, 3).as_deref(), Some("🖥️工"));
        let mut bytes = b"abcd".to_vec();
        bytes.extend_from_slice(&[255; 4096]);
        fs::write(&path, bytes).unwrap();
        assert_eq!(read_bounded_file(&path, 1).as_deref(), Some("a"));
    }

    #[test]
    fn parses_openai_style_chat_completion_content() {
        let response = r#"{
          "choices": [
            {
              "message": {
                "content": "{\"category_slug\":\"data-analysis\",\"confidence\":0.91,\"reason\":\"Focuses on analysis workflows.\"}"
              }
            }
          ]
        }"#;

        let parsed =
            parse_chat_completion_response(&serde_json::from_str(response).unwrap()).unwrap();
        assert_eq!(parsed.category_slug, "data-analysis");
        assert_eq!(parsed.confidence, Some(0.91));
        assert_eq!(
            parsed.reason.as_deref(),
            Some("Focuses on analysis workflows.")
        );
    }
}
