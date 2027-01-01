use super::{Answers, Message, Role, message, text_part};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Claude {
    parents: HashMap<String, (usize, Option<String>)>,
    tip: Option<String>,
    turns: Vec<Turn>,
}

struct Turn {
    source: usize,
    role: Role,
    text: String,
    questions: Vec<(String, Vec<Value>)>,
    reply: Option<(String, Value)>,
}

impl Claude {
    pub(super) fn read(&mut self, record: &Value, source: usize) {
        if record["isSidechain"] == true {
            return;
        }
        // Even records without visible text can link two conversation turns.
        if let Some(id) = record["uuid"].as_str()
            && let Some(parent) = record.get("parentUuid")
        {
            let parent = if record["subtype"] == "compact_boundary" {
                // The summary is a new root. Recover the original history
                // through the retained tail, not the summary's paraphrase.
                record["compactMetadata"]["preservedSegment"]["tailUuid"]
                    .as_str()
                    .or_else(|| record["logicalParentUuid"].as_str())
            } else {
                parent.as_str()
            };
            self.parents
                .insert(id.to_owned(), (source, parent.map(str::to_owned)));
            id.clone_into(self.tip.get_or_insert_default());
        }
        if ["isMeta", "isCompactSummary", "isVisibleInTranscriptOnly"]
            .iter()
            .any(|key| record[*key] == true)
        {
            return;
        }
        let role = match record["type"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => return,
        };
        let body = &record["message"]["content"];
        let mut text = body.as_str().unwrap_or_default().to_owned();
        let mut questions = Vec::new();
        let mut reply = None;
        for part in body.as_array().into_iter().flatten() {
            if let Some(chunk) = text_part(part) {
                text.push_str(chunk);
            } else if role == Role::Assistant
                && part["type"] == "tool_use"
                && part["name"] == "AskUserQuestion"
                && let Some(id) = part["id"].as_str()
                && let Some(list) = part["input"]["questions"].as_array()
            {
                questions.push((id.to_owned(), list.clone()));
            } else if role == Role::User
                && part["type"] == "tool_result"
                && part["is_error"] != true
                && let Some(id) = part["tool_use_id"].as_str()
            {
                let result = &record["toolUseResult"];
                if result["answers"].is_object() || result["response"].is_string() {
                    reply = Some((id.to_owned(), result.clone()));
                }
            }
        }
        if !text.is_empty() || !questions.is_empty() || reply.is_some() {
            self.turns.push(Turn {
                source,
                role,
                text,
                questions,
                reply,
            });
        }
    }

    pub(super) fn messages(mut self) -> Result<Vec<Message>> {
        // Select the active branch *before* pairing questions and answers.
        // Otherwise a discarded answer can consume a re-answered question.
        if self.tip.is_some() {
            let mut active = HashSet::new();
            while let Some(id) = self.tip {
                let (source, parent) = self
                    .parents
                    .remove(&id)
                    .context("broken Claude session ancestry")?;
                active.insert(source);
                self.tip = parent;
            }
            self.turns.retain(|turn| active.contains(&turn.source));
        }
        let mut pending = HashMap::new();
        Ok(self
            .turns
            .into_iter()
            .filter_map(|turn| {
                pending.extend(turn.questions);
                if let Some((id, result)) = turn.reply
                    && let Some(list) = pending.remove(&id)
                {
                    return answers(&list, &result, turn.source, turn.text);
                }
                match turn.role {
                    Role::User => user_message(turn.source, turn.text),
                    Role::Assistant => message(turn.source, turn.role, turn.text),
                }
            })
            .collect())
    }
}

fn user_message(source: usize, text: String) -> Option<Message> {
    if text.starts_with("<command-name>") || text.starts_with("<command-message>") {
        let (_, args) = text.split_once("<command-args>")?;
        let (args, _) = args.rsplit_once("</command-args>")?;
        let mut msg = message(source, Role::User, args.to_owned())?;
        if let Some((_, name)) = text.split_once("<command-name>")
            && let Some((name, _)) = name.split_once("</command-name>")
        {
            msg.selections.push_str(name);
        }
        return Some(msg);
    }
    if [
        "<task-notification>",
        "<local-command-",
        "<teammate-message",
        "[Request interrupted by user",
    ]
    .iter()
    .any(|marker| text.starts_with(marker))
    {
        return None;
    }
    message(source, Role::User, text)
}

fn answers(questions: &[Value], result: &Value, source: usize, text: String) -> Option<Message> {
    if !result["afkTimeoutMs"].is_null() {
        return message(source, Role::User, text);
    }
    let mut answers = Answers {
        text,
        ..Default::default()
    };
    for q in questions {
        let key = q["question"].as_str()?;
        let annotation = &result["annotations"][key];
        if matches!(
            annotation["unanswered"].as_str(),
            Some("skipped" | "dismissed" | "replied_in_chat")
        ) {
            continue;
        }
        answers.add(
            q,
            [
                result["answers"][key].as_str(),
                annotation["notes"].as_str(),
            ]
            .into_iter()
            .flatten(),
        );
    }
    if let Some(response) = result["response"].as_str() {
        answers.add(&Value::Array(questions.to_vec()), [response]);
    }
    answers.message(source)
}
