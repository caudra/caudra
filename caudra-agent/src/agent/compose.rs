//! A change request's title and description, written by the session's model from the commits
//! and the diff it proposes. The request runs beside the conversation and never enters it.

use std::time::Duration;

use caudra_config::spaces::SpaceContext;
use caudra_providers::provider::Provider;
use caudra_providers::{AgentError, Message, Model, RequestOptions};
use caudra_storage::usage_ledger::LedgerPurpose;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use super::budget::RequestSpend;
use super::streaming::{StreamError, stream_silent_with_retry};
use super::title::{clamp, response_text, strip_thinking};
use crate::cancel::CancelToken;
use crate::prompt::CHANGE_REQUEST_SYSTEM;

pub const MAX_COMMITS_BYTES: usize = 20 * 1024;
pub const MAX_STAT_BYTES: usize = 20 * 1024;
pub const MAX_PATCH_BYTES: usize = 60 * 1024;
pub const MAX_TEMPLATE_BYTES: usize = 8 * 1024;
const COMPOSE_TIMEOUT: Duration = Duration::from_secs(120);
/// A description runs to a few hundred words, and a reasoning model draws its thinking from
/// the same pool.
const COMPOSE_OUTPUT_TOKENS: u32 = 8_192;
const CUT_SHORT: &str = "\n[cut short]";
const COMMENT_OPEN: &str = "<!--";
const COMMENT_CLOSE: &str = "-->";

/// What the model writes from: the change request's kind (`pull request`), its branches, and
/// what `git` said of the changes between them.
#[derive(Debug)]
pub struct ComposeInput {
    pub noun: String,
    pub base: String,
    pub head: String,
    pub commits: String,
    pub stat: String,
    pub patch: String,
    pub template: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Composed {
    pub title: String,
    pub body: String,
}

/// `composed` is `None` when the answer held no title and description. The spend stands either
/// way: an unusable answer was still billed.
pub struct ComposeOutcome {
    pub composed: Option<Composed>,
    pub spend: RequestSpend,
    /// The model the request ran on, with its output capped, which prices the spend.
    pub model: Model,
}

/// Errors only when the request itself failed, stalled or was cancelled.
///
/// No cache key: the request has its own system prompt, so it shares no prefix with the session
/// and must not claim the session's cache slot.
pub async fn compose(
    provider: &dyn Provider,
    model: &Model,
    space: &SpaceContext,
    input: &ComposeInput,
    cancel: &CancelToken,
) -> Result<ComposeOutcome, AgentError> {
    let mut model = model.clone();
    model.max_output_tokens = Some(
        model
            .max_output_tokens
            .map_or(COMPOSE_OUTPUT_TOKENS, |tokens| {
                tokens.min(COMPOSE_OUTPUT_TOKENS)
            }),
    );
    let messages = [Message::user(prompt(input))];
    let tools = json!([]);
    let request = stream_silent_with_retry(
        provider,
        &model,
        &messages,
        CHANGE_REQUEST_SYSTEM,
        &tools,
        None,
        cancel,
        None,
        RequestOptions::for_purpose(LedgerPurpose::ChangeRequest.storage_name(), space)
            .clamped(&model),
        None,
    );
    let response = futures_lite::future::race(request, async {
        smol::Timer::after(COMPOSE_TIMEOUT).await;
        Err(StreamError::Other(AgentError::Timeout {
            secs: COMPOSE_TIMEOUT.as_secs(),
        }))
    })
    .await
    .map_err(AgentError::from);
    match response {
        Ok(response) => Ok(ComposeOutcome {
            composed: parsed(&response_text(&response.message)),
            spend: RequestSpend::of(&model, &response, false),
            model,
        }),
        Err(error) => {
            warn!(%error, model = %model.id, "change request text generation failed");
            Err(error)
        }
    }
}

fn prompt(input: &ComposeInput) -> String {
    let template = input
        .template
        .as_deref()
        .map(without_comments)
        .unwrap_or_default();
    format!(
        "Write the title and description of a {noun} that merges {head} into {base}.\n\n\
         <commits>\n{commits}\n</commits>\n\n<stat>\n{stat}\n</stat>\n\n\
         <patch>\n{patch}\n</patch>\n\n<template>\n{template}\n</template>\n",
        noun = input.noun,
        head = input.head,
        base = input.base,
        commits = section(&input.commits, MAX_COMMITS_BYTES),
        stat = section(&input.stat, MAX_STAT_BYTES),
        patch = section(&input.patch, MAX_PATCH_BYTES),
        template = section(template.trim(), MAX_TEMPLATE_BYTES),
    )
}

fn section(text: &str, max_bytes: usize) -> String {
    let kept = clamp(text, max_bytes);
    if kept.len() < text.len() {
        format!("{kept}{CUT_SHORT}")
    } else {
        kept.to_owned()
    }
}

/// `text` without its HTML comments, where a template tells its author what to write. An
/// unterminated comment runs to the end. Blank lines a comment leaves behind fold into one, and
/// none leads.
fn without_comments(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(COMMENT_OPEN) {
        kept.push_str(&rest[..open]);
        let after = &rest[open + COMMENT_OPEN.len()..];
        rest = after
            .find(COMMENT_CLOSE)
            .map_or("", |close| &after[close + COMMENT_CLOSE.len()..]);
    }
    kept.push_str(rest);
    let mut folded = String::with_capacity(kept.len());
    let mut blank = true;
    for line in kept.lines() {
        let is_blank = line.trim().is_empty();
        if !(is_blank && blank) {
            folded.push_str(line.trim_end());
            folded.push('\n');
        }
        blank = is_blank;
    }
    folded
}

/// The JSON object in the answer, past any reasoning, fence or preamble the model added.
fn parsed(raw: &str) -> Option<Composed> {
    let answer = strip_thinking(raw);
    let start = answer.find('{')?;
    let end = answer.rfind('}')?;
    let Composed { title, body } = serde_json::from_str(answer.get(start..=end)?).ok()?;
    let title = title.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(Composed {
        title: title.to_owned(),
        body: body.trim().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use caudra_providers::provider::BoxFuture;
    use caudra_providers::{
        CacheKey, ContentBlock, ModelInfo, ProviderEvent, Role, StreamResponse, TokenUsage,
    };
    use flume::Sender;
    use serde_json::Value;
    use test_case::test_case;

    use super::*;

    const TITLE: &str = "Add retry backoff to the uploader";
    const BODY: &str = "## Summary\n- Backs off from one second to thirty";
    const NOUN: &str = "pull request";
    const BASE: &str = "main";
    const HEAD: &str = "feature/backoff";
    const COMMITS: &str = "Add retry backoff\n\nThe uploader gave up after one try.";
    const STAT: &str = " src/upload.rs | 12 ++++++++++--";
    const PATCH: &str = "+    let delay = backoff.next();";
    const TEMPLATE_HEADING: &str = "## What changed";
    const TEMPLATE_HINT: &str = "Describe your change";
    const INPUT_TOKENS: u64 = 900;
    const OUTPUT_TOKENS: u64 = 80;

    fn answer() -> String {
        json!({"title": TITLE, "body": BODY}).to_string()
    }

    fn composed() -> Composed {
        Composed {
            title: TITLE.into(),
            body: BODY.into(),
        }
    }

    fn input(template: Option<&str>) -> ComposeInput {
        ComposeInput {
            noun: NOUN.into(),
            base: BASE.into(),
            head: HEAD.into(),
            commits: COMMITS.into(),
            stat: STAT.into(),
            patch: PATCH.into(),
            template: template.map(Into::into),
        }
    }

    #[test_case(answer(), Some(composed()) ; "plain_object")]
    #[test_case(format!("```json\n{}\n```", answer()), Some(composed()) ; "fenced")]
    #[test_case(format!("<think>reading the diff</think>Here it is:\n{}", answer()), Some(composed()) ; "after_thinking_and_preamble")]
    #[test_case(json!({"title": format!("\n  {TITLE}  \nsecond line"), "body": format!("\n{BODY}\n")}).to_string(), Some(composed()) ; "first_title_line_and_trimmed_body")]
    #[test_case(json!({"title": "  ", "body": BODY}).to_string(), None ; "blank_title")]
    #[test_case(json!({"title": TITLE}).to_string(), None ; "no_body")]
    #[test_case(TITLE.to_owned(), None ; "no_object")]
    #[test_case("} {".to_owned(), None ; "braces_out_of_order")]
    fn the_answer_is_read_past_what_the_model_wrapped_it_in(
        raw: String,
        expected: Option<Composed>,
    ) {
        assert_eq!(parsed(&raw), expected);
    }

    #[test_case("<!-- Describe your change -->\n## What changed\n", "## What changed\n" ; "own_line")]
    #[test_case("## What changed <!-- a hint -->\n", "## What changed\n" ; "inline")]
    #[test_case("## A\n<!--\nmany\nlines\n-->\n\n\n## B\n", "## A\n\n## B\n" ; "multi_line_folds_blank_lines")]
    #[test_case("## A\n<!-- never closed\n## B\n", "## A\n" ; "unterminated_runs_to_the_end")]
    fn a_template_loses_its_comments(template: &str, expected: &str) {
        assert_eq!(without_comments(template), expected);
    }

    #[test]
    fn each_section_is_cut_to_its_limit_and_marked() {
        let patch = "x".repeat(MAX_PATCH_BYTES + 1);
        let template = format!("{TEMPLATE_HEADING}\n{}", "y".repeat(MAX_TEMPLATE_BYTES));
        let prompt = prompt(&ComposeInput {
            patch: patch.clone(),
            ..input(Some(&template))
        });

        assert!(prompt.contains(&format!("{}{CUT_SHORT}", &patch[..MAX_PATCH_BYTES])));
        assert!(!prompt.contains(&patch));
        assert!(prompt.contains(&format!("{}{CUT_SHORT}", &template[..MAX_TEMPLATE_BYTES])));
        assert_eq!(prompt.matches(CUT_SHORT).count(), 2);
    }

    #[test]
    fn the_prompt_names_the_change_request_and_drops_template_comments() {
        let template = format!("<!-- {TEMPLATE_HINT} -->\n{TEMPLATE_HEADING}\n");
        let prompt = prompt(&input(Some(&template)));

        for expected in [NOUN, BASE, HEAD, COMMITS, STAT, PATCH, TEMPLATE_HEADING] {
            assert!(
                prompt.contains(expected),
                "{expected} missing from {prompt}"
            );
        }
        assert!(!prompt.contains(TEMPLATE_HINT));
    }

    struct Sent {
        system: String,
        messages: Vec<Message>,
        max_output_tokens: Option<u32>,
    }

    /// Answers every request with `answer` and keeps what it was sent.
    struct Answering {
        answer: String,
        sent: Mutex<Vec<Sent>>,
    }

    impl Provider for Answering {
        fn stream_message<'a>(
            &'a self,
            model: &'a Model,
            messages: &'a [Message],
            system: &'a str,
            _: &'a Value,
            _: &'a Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                self.sent.lock().unwrap().push(Sent {
                    system: system.to_owned(),
                    messages: messages.to_vec(),
                    max_output_tokens: model.max_output_tokens,
                });
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: self.answer.clone(),
                        }],
                        ..Default::default()
                    },
                    usage: TokenUsage {
                        input: INPUT_TOKENS,
                        output: OUTPUT_TOKENS,
                        ..Default::default()
                    },
                    ..Default::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    fn composed_with(answer: String) -> (ComposeOutcome, Answering) {
        let provider = Answering {
            answer,
            sent: Mutex::default(),
        };
        let model = Model::from_spec("anthropic/claude-haiku-4-5").unwrap();
        let outcome = smol::block_on(compose(
            &provider,
            &model,
            &SpaceContext::detached(),
            &input(None),
            &CancelToken::none(),
        ))
        .unwrap();
        (outcome, provider)
    }

    #[test]
    fn one_side_request_writes_the_title_and_description() {
        let (outcome, provider) = composed_with(answer());

        assert_eq!(outcome.composed, Some(composed()));
        assert_eq!(
            (outcome.spend.usage.input, outcome.spend.usage.output),
            (INPUT_TOKENS, OUTPUT_TOKENS)
        );
        let sent = provider.sent.into_inner().unwrap();
        let [
            Sent {
                system,
                messages,
                max_output_tokens,
            },
        ] = sent.as_slice()
        else {
            panic!("one request, not {}", sent.len());
        };
        assert_eq!(system, CHANGE_REQUEST_SYSTEM);
        assert_eq!(messages.len(), 1);
        assert!(max_output_tokens.is_some_and(|tokens| tokens <= COMPOSE_OUTPUT_TOKENS));
    }

    #[test]
    fn an_unreadable_answer_still_reports_its_spend() {
        let (outcome, _) = composed_with(TITLE.into());

        assert_eq!(outcome.composed, None);
        assert_eq!(outcome.spend.usage.input, INPUT_TOKENS);
    }
}
