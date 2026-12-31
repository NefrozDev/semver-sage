use futures::TryStreamExt;
use semver_sage_core::{
    llm::{ChatMessage, LlmProvider, Role},
    types::Citation,
};
use serde::Deserialize;

#[derive(Debug, PartialEq, Deserialize)]
pub struct Verdict {
    supported: u32,
    total: u32,
}

/// LLM-as-judge faithfulness: the share of the answer's claims that the sources support (0..1).
/// `None` when the judge's reply can't be parsed. A small local model is a noisy judge; point
/// LLM_* at a stronger model for numbers worth quoting.
pub async fn judge_faithfulness(
    llm: &dyn LlmProvider,
    citations: &[Citation],
    question: &str,
    answer: &str,
) -> anyhow::Result<Option<f64>> {
    let sources: Vec<String> = citations.iter().map(|c| format!("[{}] {}", c.n, c.snippet)).collect();
    let system = "You grade answers for faithfulness to sources. List the factual claims in the ANSWER, \
        decide for each whether the SOURCES support it, then reply with ONLY a JSON object: \
        {\"supported\": <number of supported claims>, \"total\": <number of claims>}";
    let user = format!("SOURCES:\n{}\n\nQUESTION: {question}\n\nANSWER:\n{answer}", sources.join("\n\n"));
    let messages = vec![
        ChatMessage { role: Role::System, content: system.to_owned() },
        ChatMessage { role: Role::User, content: user },
    ];
    let reply: String = llm.stream(messages).try_collect().await?;
    Ok(parse_verdict(&reply)
        .filter(|verdict| verdict.total > 0)
        .map(|verdict| (f64::from(verdict.supported) / f64::from(verdict.total)).min(1.0)))
}

/// The first `{"supported": n, "total": n}` object in a reply that may wrap it in prose.
pub fn parse_verdict(reply: &str) -> Option<Verdict> {
    reply.split('}').find_map(|part| serde_json::from_str(&format!("{}}}", &part[part.rfind('{')?..])).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_verdict_wrapped_in_prose_or_a_code_fence() {
        let reply = "Claims: 1 ok, 2 not.\n```json\n{\"supported\": 1, \"total\": 2}\n```";
        assert_eq!(parse_verdict(reply), Some(Verdict { supported: 1, total: 2 }));
    }

    #[test]
    fn accepts_any_key_order_and_skips_objects_that_are_not_the_verdict() {
        let reply = "{claim one} then {\"total\": 4, \"supported\": 3}";
        assert_eq!(parse_verdict(reply), Some(Verdict { supported: 3, total: 4 }));
    }

    #[test]
    fn finds_nothing_without_a_usable_verdict() {
        assert_eq!(parse_verdict("I cannot grade this."), None);
        assert_eq!(parse_verdict("{\"supported\": \"many\", \"total\": 2}"), None);
        assert_eq!(parse_verdict(&format!("{{{}", " ".repeat(50_000))), None);
    }
}
