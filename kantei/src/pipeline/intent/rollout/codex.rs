use super::{Answers, Message, Role, content, message, text_part};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Codex {
    questions: HashMap<String, Value>,
    previous: Option<(&'static str, Option<String>)>,
    turn_start: Option<usize>,
    turns: Vec<usize>,
}

impl Codex {
    pub(super) fn read(
        &mut self,
        record: &Value,
        source: usize,
        id: &str,
        messages: &mut Vec<Message>,
    ) -> Result<Option<Message>> {
        let p = &record["payload"];
        let (form, role, item) = match (record["type"].as_str(), p["type"].as_str()) {
            (Some("session_meta"), _) => {
                ensure!(
                    p["id"].as_str().is_none_or(|actual| actual == id),
                    "rollout thread ID mismatch"
                );
                return Ok(None);
            }
            (Some("event_msg"), Some("task_started")) => {
                self.turn_start = Some(messages.len());
                self.previous = None;
                return Ok(None);
            }
            (Some("event_msg"), Some("thread_rolled_back")) => {
                self.turn_start = None;
                self.questions.clear();
                let n = p["num_turns"].as_u64().context("missing rollback count")? as usize;
                for _ in 0..n {
                    let start = self.turns.pop().context("missing rolled-back turn")?;
                    messages.truncate(start);
                }
                self.previous = None;
                return Ok(None);
            }
            (Some("event_msg"), Some("item_completed")) => {
                let item = &p["item"];
                match item["type"].as_str() {
                    Some("UserMessage") => ("item", Role::User, item),
                    Some("AgentMessage") => ("item", Role::Assistant, item),
                    _ => return Ok(None),
                }
            }
            (Some("event_msg"), Some("user_message")) => ("legacy", Role::User, p),
            (Some("event_msg"), Some("agent_message")) => ("legacy", Role::Assistant, p),
            (Some("response_item"), Some("function_call")) if p["name"] == "request_user_input" => {
                if let (Some(id), Some(args)) = (p["call_id"].as_str(), p["arguments"].as_str())
                    && let Ok(input) = serde_json::from_str(args)
                {
                    self.questions.insert(id.to_owned(), input);
                }
                return Ok(None);
            }
            (Some("response_item"), Some("function_call_output")) => {
                return Ok(self.answers(p, source));
            }
            (Some("response_item"), Some("message")) => match p["role"].as_str() {
                Some("user") => ("response", Role::User, p),
                Some("assistant") => ("response", Role::Assistant, p),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        let mut text = match (form, role) {
            ("legacy", _) => content(&item["message"]),
            ("response", Role::User) => user_content(item),
            _ => content(&item["content"]),
        };
        // Option numbers in a later user answer only make sense with the question.
        if role == Role::Assistant
            && let Some(questions) = item["questions"].as_array()
        {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&serde_json::to_string(questions)?);
        }
        let Some(msg) = message(source, role, text) else {
            return Ok(None);
        };
        // A scheduled or standalone task without user input is not a
        // user turn for rollback purposes. A steer stays in its turn.
        if role == Role::User
            && let Some(start) = self.turn_start.take()
        {
            self.turns.push(start);
        }
        // A single visible turn may also have a provider-facing copy. Never
        // collapse two successive user messages just because they read alike.
        let key = item["id"].as_str().map(str::to_owned);
        if let Some((prev_form, prev_key)) = &self.previous
            && *prev_form != form
            && let Some(prev) = messages.last()
            && prev.role == role
            && ((key.is_some() && key == *prev_key)
                || (msg.text == prev.text && msg.selections == prev.selections))
        {
            if *prev_form == "item" || form == "legacy" {
                return Ok(None);
            }
            messages.pop();
        }
        self.previous = Some((form, key));
        Ok(Some(msg))
    }

    fn answers(&mut self, output: &Value, source: usize) -> Option<Message> {
        let input = self.questions.remove(output["call_id"].as_str()?)?;
        let result: Value = serde_json::from_str(output["output"].as_str()?).ok()?;
        let mut answers = Answers::default();
        for q in input["questions"].as_array()? {
            if q["isSecret"] == true {
                continue;
            }
            let choice = &result["answers"][q["id"].as_str()?]["answers"];
            if let Some(words) = choice.as_array() {
                answers.add(q, words.iter().filter_map(Value::as_str));
            }
        }
        answers.message(source)
    }
}

// Provider-facing user messages can include instructions and hook output.
// Take only positively attributed parts. Untagged rollouts use visible events.
fn user_content(item: &Value) -> String {
    let kinds = &item["internal_chat_message_metadata_passthrough"]["content_item_kinds"];
    item["content"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(kinds.as_array().into_iter().flatten())
        .filter(|(_, k)| k.as_str().is_some_and(|s| s.starts_with("user.")))
        .filter_map(|(part, _)| text_part(part))
        .collect()
}
