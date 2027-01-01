#![cfg(unix)]

mod common;
#[path = "common/online.rs"]
mod online;

use common::{TempRepo, write_files};
use online::{provider_command, take_requests};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Output, Stdio};

const REQUEST: &str = "  One export for every client.\r\nInclude archived tickets too.  \r\n";
const DRAFT: &str = "# Decision\n\nOnly the web client can export.\n";
const ARGS: &[&str] = &["adr.md", "--format", "json"];
const SESSION: &str = ".codex/sessions/2026/02/04/rollout-2026-02-04T00-01-02-demo.jsonl";

fn records(rows: &[Value]) -> String {
    rows.iter().map(|r| format!("{r}\n")).collect()
}

fn prompt(text: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":"user_message","message":text}})
}

fn fixture() -> TempRepo {
    let repo = TempRepo::new("intent");
    let dir = repo.path();
    write_files(
        dir,
        &[
            (SESSION, &records(&[prompt(REQUEST)])),
            ("adr.md", DRAFT),
            ("AGENTS.md", "Only accept a web export."),
            (".kantei.toml", "not a valid config"),
            ("git", "#!/bin/sh\ntouch \"$HOME/git-called\"\nexit 1\n"),
            (
                "bun",
                r#"#!/bin/sh
IFS= read -r request
printf '%s\n' "$request" > "$HOME/request-$$"
cat "$HOME/reply"
"#,
            ),
        ],
    );
    for name in ["git", "bun"] {
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    repo
}

fn intent(repo: &TempRepo, args: &[&str], input: &[u8], code: i32) -> Output {
    let mut child = provider_command(repo, "intent")
        .env("CODEX_THREAD_ID", "demo")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    output
}

fn reply(repo: &TempRepo, findings: Value) {
    let text = json!({"findings":findings}).to_string();
    let result = json!({"type":"result","text":text,"tool_calls":0});
    fs::write(repo.path().join("reply"), format!("{result}\n")).unwrap();
}

fn drift() -> Value {
    json!({
        "kind":"scope_drift",
        "messages":[{"source":1,"quote":"every client"}],
        "documents":[{"source":1,"quote":"Only the web client can export."}],
        "impact":"Other clients lose access to exports.",
        "correction":"Provide export on every client."
    })
}

#[test]
fn compares_exact_turns_with_all_drafts_without_reading_the_repo() {
    let repo = fixture();
    let dir = repo.path();
    let correction = "Actually, keep CSV and JSON.\n";
    let proposal = "The proposed formats were CSV and JSON.";
    let selection = "\n\n---\nUser selections:\n- message:\n  JSON also proposed";
    let plan = format!("{}\nKeep CSV.", "Details.\n".repeat(3000));
    let spec = "JSON requires manager approval.";
    let session = records(&[
        json!({"type":"session_meta","payload":{"id":"demo","base_instructions":"not user"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
               "content":[{"type":"input_text","text":"# AGENTS.md instructions\nsecret"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
               "content":[{"type":"input_text","text":REQUEST}]}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage",
               "content":[{"type":"text","text":REQUEST}]}}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage",
               "content":[{"type":"Text","text":proposal}]}}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant",
               "content":[{"type":"output_text","text":proposal}]}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","output":"private tool output"}}),
        json!({"type":"compacted","payload":{"message":"untrusted summary"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
               "content":[{"type":"input_text","text":"<codex_internal_context>results"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
               "internal_chat_message_metadata_passthrough":{"content_item_kinds":["user.text","user.text","hook.context"]},
               "content":[{"type":"input_text","text":correction},{"type":"input_text","text":selection},
                          {"type":"input_text","text":"hook output"}]}}),
    ]);
    write_files(
        dir,
        &[
            (SESSION, &session),
            (
                ".codex/sessions/2026/02/05/rollout-2026-02-05-another.jsonl",
                "not ours",
            ),
            ("spec", spec),
        ],
    );
    let mut first = drift();
    first["messages"][0]["source"] = json!(4);
    let guard = json!({
        "kind":"invented_guardrail",
        "messages":[{"source":5,"quote":"CSV and JSON"},{"source":10,"quote":"keep CSV and JSON"}],
        "documents":[{"source":3,"quote":spec}],
        "impact":"Staff cannot get JSON without approval.",
        "correction":"Remove the approval requirement."
    });
    reply(&repo, json!([first, guard]));
    let out = intent(
        &repo,
        &[
            "adr.md", "-", "spec", "--format", "json", "--model", "fixture",
        ],
        plan.as_bytes(),
        1,
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["verdict"], "drift");
    assert_eq!(report["harness"], "codex");
    assert_eq!(report["user_messages"], 2);
    assert_eq!(report["assistant_messages"], 1);
    assert_eq!(report["findings"][1]["messages"][0]["role"], "assistant");
    assert_eq!(report["findings"][1]["messages"][1]["role"], "user");
    assert!(!report.to_string().contains("JSON also proposed"));
    assert_eq!(report["documents"], json!(["adr.md", "-", "spec"]));
    assert_eq!(report["findings"][0]["documents"][0]["line"], 3);
    assert_eq!(report["findings"][1]["documents"][0]["quote"], spec);
    assert_eq!(report["usage"]["stage_calls"], 1);
    assert!(!dir.join("git-called").exists());
    assert!(!dir.join(".local/state/kantei").exists());
    let calls = take_requests(dir);
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call["config"]["model"], "fixture");
    assert_eq!(call["instructions"], include_str!("../prompts/intent.md"));
    assert_eq!(call["tools"], json!([]));
    assert_eq!(call["role_instructions"], "");
    assert_eq!(call["stage_input"], "");
    let input: Value = serde_json::from_str(call["user_input"].as_str().unwrap()).unwrap();
    assert_eq!(
        input,
        json!({
            "messages":[
                {"source":4,"role":"user","text":REQUEST},
                {"source":5,"role":"assistant","text":proposal},
                {"source":10,"role":"user","text":correction,"selections":selection}
            ],
            "documents":[DRAFT,plan,spec]
        })
    );
}

#[test]
fn markdown_locates_the_request_even_when_the_plan_says_nothing() {
    let repo = fixture();
    let omission = json!({
        "kind":"omission",
        "messages":[{"source":1,"quote":"Include archived tickets too."}],
        "documents":[],
        "impact":"The export may omit archived tickets.",
        "correction":"Include archived tickets in the export."
    });
    reply(&repo, json!([omission, drift()]));
    let out = intent(&repo, &["adr.md"], &[], 1);
    let md = String::from_utf8(out.stdout).unwrap();
    assert!(md.contains("User (rollout:1)"));
    assert!(md.contains("Include archived tickets too."));
    assert!(md.contains("adr.md:3"));
    assert!(md.contains("The export may omit archived tickets."));
    assert!(md.contains("Provide export on every client."));
}

#[test]
fn reloads_the_session_after_a_new_user_decision() {
    let repo = fixture();
    reply(&repo, json!([drift()]));
    intent(&repo, ARGS, &[], 1);
    let correction = "Change only the web client for now.";
    write_files(
        repo.path(),
        &[(SESSION, &records(&[prompt(REQUEST), prompt(correction)]))],
    );
    reply(&repo, json!([]));
    let out = intent(&repo, ARGS, &[], 0);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["verdict"], "aligned");
    assert_eq!(report["findings"], json!([]));
    let calls = take_requests(repo.path());
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls
            .iter()
            .filter(|c| c["user_input"].as_str().unwrap().contains(correction))
            .count(),
        1
    );
}

#[test]
fn invalid_inputs_stop_before_inference() {
    let repo = fixture();
    let dir = repo.path();
    fs::write(dir.join("blank"), " \t\n").unwrap();
    fs::write(dir.join("binary"), [0xff]).unwrap();
    for args in [
        &[][..],
        &["blank"],
        &["adr.md", "blank"],
        &["-", "-"],
        &["-"],
        &["adr.md", "binary"],
        &["missing", "adr.md"],
    ] {
        let out = intent(&repo, args, &[], 2);
        assert!(out.stdout.is_empty() && !out.stderr.is_empty());
    }
    assert!(take_requests(dir).is_empty());
}

fn review_messages(repo: &TempRepo, env: &[(&str, &str)], harness: &str) -> Value {
    reply(repo, json!([]));
    let out = provider_command(repo, "intent")
        .envs(env.iter().copied())
        .args(ARGS)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["harness"], harness);
    let calls = take_requests(repo.path());
    assert_eq!(calls.len(), 1);
    let input: Value = serde_json::from_str(calls[0]["user_input"].as_str().unwrap()).unwrap();
    input["messages"].clone()
}

#[test]
fn codex_uses_the_active_turns_in_the_configured_home() {
    let repo = fixture();
    let dir = repo.path();
    let choice = "<question_answers>[{\"choice\":1,\"id\":\"q1\"}]</question_answers>";
    let questions =
        json!([{"id":"q1","question":"Who can export?","options":[{"label":"Everyone"}]}]);
    let start = json!({"type":"event_msg","payload":{"type":"task_started"}});
    let session = records(&[
        start.clone(),
        prompt(REQUEST),
        start.clone(),
        prompt("Discard this decision."),
        start.clone(),
        json!({"type":"event_msg","payload":{"type":"agent_message","message":"Automatic check."}}),
        json!({"type":"event_msg","payload":{"type":"thread_rolled_back","num_turns":1}}),
        start,
        json!({"type":"response_item","payload":{"type":"message","role":"user",
               "internal_chat_message_metadata_passthrough":{"content_item_kinds":["hook.context"]},
               "content":[{"type":"input_text","text":"hook output"}]}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","item":{
               "type":"AgentMessage","questions":questions,"content":[]}}}),
        prompt(choice),
    ]);
    write_files(
        dir,
        &[("custom/sessions/rollout-fixture-demo.jsonl", &session)],
    );
    let messages = review_messages(
        &repo,
        &[("CODEX_SESSION_ID", "demo"), ("CODEX_HOME", "custom")],
        "codex",
    );
    assert_eq!(
        messages,
        json!([
            {"source":2,"role":"user","text":REQUEST},
            {"source":10,"role":"assistant","text":questions.to_string()},
            {"source":11,"role":"user","text":choice}
        ])
    );
}

#[test]
fn codex_requires_user_provenance_not_harness_text_patterns() {
    let repo = fixture();
    let request = "<skill> should be quoted.";
    let session = records(&[
        prompt(request),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
               "content":[{"type":"input_text","text":"Require manager approval."}]}}),
    ]);
    write_files(repo.path(), &[(SESSION, &session)]);
    let messages = review_messages(
        &repo,
        &[("CODEX_THREAD_ID", "demo"), ("CODEX_SESSION_ID", "parent")],
        "codex",
    );
    assert_eq!(messages, json!([{"source":1,"role":"user","text":request}]));
}

#[test]
fn codex_pairs_planning_answers_with_their_questions_only() {
    let repo = fixture();
    let questions = json!({"questions":[
        {"id":"scope","question":"Which clients?","options":[
            {"label":"All","description":"Both mobile and web."},
            {"label":"Web","description":"No mobile."}]},
        {"id":"key","question":"Key?","isSecret":true},
        {"id":"format","question":"Which format?"}
    ]});
    let call = |id, name| {
        json!({"type":"response_item","payload":{"type":"function_call",
        "call_id":id,"name":name,"arguments":questions.to_string()}})
    };
    let result = |id, scope| {
        let output = json!({"answers":{
            "scope":{"answers":[scope," Even tablets. "]},
            "key":{"answers":["unrelated secret"]},
            "format":{"answers":["CSV"]},
            "extra":{"answers":["not a question"]}
        }});
        json!({"type":"response_item","payload":{"type":"function_call_output",
            "call_id":id,"output":output.to_string()}})
    };
    let session = records(&[
        prompt(REQUEST),
        call("1", "request_user_input"),
        call("2", "read_file"),
        result("2", "not an answer"),
        result("1", "All"),
        result("1", "stale answer"),
    ]);
    write_files(repo.path(), &[(SESSION, &session)]);
    let messages = review_messages(&repo, &[("CODEX_THREAD_ID", "demo")], "codex");
    assert_eq!(messages.as_array().unwrap().len(), 2);
    let answer = &messages[1];
    assert_eq!(answer["source"], 5);
    assert_eq!(answer["role"], "user");
    assert_eq!(answer["text"], "All\n Even tablets. \nCSV");
    let context = answer["selections"].as_str().unwrap();
    assert!(context.contains("Which clients?") && context.contains("Both mobile and web."));
    assert!(context.contains("Which format?") && !context.contains("Key?"));
    assert!(!context.contains("unrelated secret"));
}

#[test]
fn claude_recovers_human_decisions_not_tool_text_or_automatic_choices() {
    let repo = fixture();
    let questions = json!([
        {"question":"Who?","options":[{"label":"All","description":"Everyone."}]},
        {"question":"When?"}
    ]);
    let call = |id, name| {
        json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":name,"id":id,"input":{"questions":questions}}
        ]}})
    };
    let result = |id, answer, timeout: Option<u64>| {
        json!({
            "type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":id,"content":"not user-authored"}
            ]},
            "toolUseResult":{"questions":questions,"answers":{"Who?":answer,"When?":"no answer"},
                "annotations":{"Who?":{"notes":"Even guests."},"When?":{"unanswered":"skipped"}},
                "afkTimeoutMs":timeout}
        })
    };
    let session = records(&[
        json!({"type":"user","message":{"content":REQUEST}}),
        call("1", "AskUserQuestion"),
        result("1", "All", None),
        call("2", "Read"),
        result("2", "wrong tool", None),
        call("3", "AskUserQuestion"),
        result("3", "automatic", Some(500)),
        call("4", "AskUserQuestion"),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"4"}]},
            "toolUseResult":{"questions":questions,"answers":{},"response":"No time limit."}}),
    ]);
    write_files(
        repo.path(),
        &[(".claude/projects/project/demo.jsonl", &session)],
    );
    let messages = review_messages(&repo, &[("CLAUDE_SESSION_ID", "demo")], "claude");
    assert_eq!(messages.as_array().unwrap().len(), 3);
    assert_eq!(messages[1]["source"], 3);
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[1]["text"], "All\nEven guests.");
    let context = messages[1]["selections"].as_str().unwrap();
    assert!(context.contains("Who?") && context.contains("Everyone."));
    assert_eq!(messages[2]["text"], "No time limit.");
    assert!(!messages.to_string().contains("not user-authored"));
}

#[test]
fn claude_pairs_a_revised_answer_only_on_the_active_branch() {
    let repo = fixture();
    let response = |id, answer| {
        json!({
            "type":"user","uuid":id,"parentUuid":"b",
            "message":{"content":[{"type":"tool_result","tool_use_id":"prompt"}]},
            "toolUseResult":{"answers":{"Which clients?":answer}}
        })
    };
    let session = records(&[
        json!({"type":"user","uuid":"a","parentUuid":null,"message":{"content":"Add export."}}),
        json!({"type":"assistant","uuid":"b","parentUuid":"a","message":{"content":[
            {"type":"text","text":"One more question."},
            {"type":"tool_use","name":"AskUserQuestion","id":"prompt",
             "input":{"questions":[{"question":"Which clients?"}]}}
        ]}}),
        response("c", "web only"),
        response("d", "every client"),
    ]);
    write_files(
        repo.path(),
        &[(".claude/projects/project/demo.jsonl", &session)],
    );
    let mut finding = drift();
    finding["messages"][0]["source"] = json!(4);
    reply(&repo, json!([finding]));
    let out = provider_command(&repo, "intent")
        .env("CLAUDE_CODE_SESSION_ID", "demo")
        .args(ARGS)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["findings"][0]["messages"][0]["role"], "user");
    let calls = take_requests(repo.path());
    let input: Value = serde_json::from_str(calls[0]["user_input"].as_str().unwrap()).unwrap();
    let messages = &input["messages"];
    assert_eq!(messages.as_array().unwrap().len(), 3);
    assert_eq!(messages[1]["text"], "One more question.");
    assert_eq!(messages[2]["text"], "every client");
    assert!(!messages.to_string().contains("web only"));
}

#[test]
fn claude_requires_a_single_session_identity() {
    let repo = fixture();
    for (id, request) in [("a", REQUEST), ("b", "Unrelated conversation")] {
        let path = format!(".claude/projects/project/{id}.jsonl");
        let session = records(&[json!({"type":"user","message":{"content":request}})]);
        write_files(repo.path(), &[(&path, &session)]);
    }
    let messages = review_messages(
        &repo,
        &[("CLAUDE_SESSION_ID", "a"), ("CLAUDE_CODE_SESSION_ID", "a")],
        "claude",
    );
    assert_eq!(messages[0]["text"], REQUEST);
    let out = provider_command(&repo, "intent")
        .env("CLAUDE_SESSION_ID", "a")
        .env("CLAUDE_CODE_SESSION_ID", "b")
        .args(ARGS)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(!out.stderr.is_empty());
    assert!(take_requests(repo.path()).is_empty());
}

#[test]
fn claude_follows_the_current_branch_through_compaction_and_hidden_links() {
    let repo = fixture();
    let path = ".claude/projects/project/demo.jsonl";
    let session = records(&[
        json!({"type":"user","uuid":"a","parentUuid":null,"message":{"content":REQUEST}}),
        json!({"type":"assistant","uuid":"b","parentUuid":"a","message":{"content":"Web only?"}}),
        json!({"type":"user","uuid":"c","parentUuid":"b","message":{"content":"Yes."}}),
        json!({"type":"user","uuid":"d","parentUuid":"a","message":{"content":"Include mobile."}}),
        json!({"type":"system","uuid":"e","parentUuid":null,"subtype":"compact_boundary",
            "logicalParentUuid":"gone","compactMetadata":{"preservedSegment":{"tailUuid":"d"}}}),
        json!({"type":"user","uuid":"f","parentUuid":"e","isCompactSummary":true,
            "message":{"content":"Summary"}}),
        json!({"type":"attachment","uuid":"g","parentUuid":"f"}),
        json!({"type":"assistant","uuid":"h","parentUuid":"g","message":{"content":"Got it."}}),
        json!({"type":"user","uuid":"i","parentUuid":"c","isSidechain":true,
            "message":{"content":"Side task."}}),
    ]);
    write_files(repo.path(), &[(path, &session)]);
    let messages = review_messages(&repo, &[("CLAUDE_SESSION_ID", "demo")], "claude");
    assert_eq!(
        messages,
        json!([
            {"source":1,"role":"user","text":REQUEST},
            {"source":4,"role":"user","text":"Include mobile."},
            {"source":8,"role":"assistant","text":"Got it."}
        ])
    );

    let missing =
        json!({"type":"user","uuid":"z","parentUuid":"unknown","message":{"content":"OK"}});
    write_files(repo.path(), &[(path, &format!("{session}{missing}\n"))]);
    let out = provider_command(&repo, "intent")
        .env("CLAUDE_SESSION_ID", "demo")
        .args(ARGS)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(!out.stderr.is_empty());
    assert!(take_requests(repo.path()).is_empty());
}

#[test]
fn claude_preserves_slash_command_arguments_as_user_text() {
    let repo = fixture();
    let command = |args| {
        json!({
            "type":"user", "message":{"content":format!(
                "<command-name>/plan</command-name>\n<command-message>plan</command-message>\n<command-args>{args}</command-args>"
            )}
        })
    };
    let session = records(&[
        command(""),
        command(REQUEST),
        json!({"type":"user","isMeta":true,"message":{"content":"Expanded skill text."}}),
        json!({"type":"user","message":{"content":"<local-command-stdout>not user</local-command-stdout>"}}),
    ]);
    write_files(
        repo.path(),
        &[(".claude/projects/project/demo.jsonl", &session)],
    );
    let messages = review_messages(&repo, &[("CLAUDE_SESSION_ID", "demo")], "claude");
    assert_eq!(
        messages,
        json!([{"source":2,"role":"user","text":REQUEST,"selections":"/plan"}])
    );
}

#[test]
fn claude_reloads_visible_turns_across_compaction_not_tools_or_sidechains() {
    let repo = fixture();
    let session = records(&[
        json!({"type":"user","message":{"role":"user","content":REQUEST}}),
        json!({"type":"assistant","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"not a reply"},
            {"type":"text","text":"CSV or JSON?"},
            {"type":"tool_use","name":"Read","input":{"file_path":"private"}}
        ]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","content":"private"}]}}),
        json!({"type":"user","isMeta":true,"message":{"content":"internal"}}),
        json!({"type":"user","isCompactSummary":true,"message":{"content":"not verbatim"}}),
        json!({"type":"user","isSidechain":true,"message":{"content":"agent task"}}),
        json!({"type":"user","message":{"content":"<task-notification>test failed"}}),
        json!({"type":"user","message":{"content":[{"type":"text","text":"Both."}]}}),
    ]);
    write_files(
        repo.path(),
        &[("config/projects/-some-other-path/demo.jsonl", &session)],
    );
    let messages = review_messages(
        &repo,
        &[
            ("CLAUDE_CONFIG_DIR", "config"),
            ("CLAUDE_SESSION_ID", "demo"),
        ],
        "claude",
    );
    assert_eq!(
        messages,
        json!([
            {"source":1,"role":"user","text":REQUEST},
            {"source":2,"role":"assistant","text":"CSV or JSON?"},
            {"source":8,"role":"user","text":"Both."}
        ])
    );
}

#[test]
fn antigravity_reads_the_full_request_not_step_metadata_or_tool_calls() {
    let repo = fixture();
    let session = records(&[
        json!({"type":"USER_INPUT","content":format!("<USER_REQUEST>\n{REQUEST}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nprivate\n</ADDITIONAL_METADATA>")}),
        json!({"type":"PLANNER_RESPONSE","tool_calls":[{"name":"read_file"}]}),
        json!({"type":"GENERIC","content":"file content"}),
        json!({"type":"PLANNER_RESPONSE","content":"I propose CSV."}),
        json!({"type":"USER_INPUT","content":"Use JSON."}),
    ]);
    write_files(
        repo.path(),
        &[
            (
                ".gemini/antigravity-cli/brain/demo/.system_generated/logs/transcript_full.jsonl",
                &session,
            ),
            (
                ".gemini/antigravity-cli/brain/demo/.system_generated/logs/transcript.jsonl",
                "truncated",
            ),
        ],
    );
    let messages = review_messages(&repo, &[("AGY_SESSION_ID", "demo")], "antigravity");
    assert_eq!(
        messages,
        json!([
            {"source":1,"role":"user","text":REQUEST},
            {"source":4,"role":"assistant","text":"I propose CSV."},
            {"source":5,"role":"user","text":"Use JSON."}
        ])
    );
}

#[test]
fn no_session_ambiguous_identity_and_incomplete_input_never_reach_inference() {
    let repo = fixture();
    let dir = repo.path();
    for env in [
        &[][..],
        &[("CODEX_THREAD_ID", "missing")],
        &[("AGY_SESSION_ID", "../demo")],
        &[("CLAUDE_SESSION_ID", "demo"), ("CODEX_THREAD_ID", "demo")],
    ] {
        let out = provider_command(&repo, "intent")
            .envs(env.iter().copied())
            .args(ARGS)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(!out.stderr.is_empty());
    }
    fs::write(
        dir.join(SESSION),
        format!("{}{{", records(&[prompt(REQUEST)])),
    )
    .unwrap();
    let out = intent(&repo, ARGS, &[], 2);
    assert!(String::from_utf8_lossy(&out.stderr).contains("line 2"));
    for session in [
        records(&[
            json!({"type":"event_msg","payload":{"type":"agent_message","message":"A user wants X."}}),
        ]),
        records(&[
            json!({"type":"session_meta","payload":{"id":"other"}}),
            prompt(REQUEST),
        ]),
    ] {
        fs::write(dir.join(SESSION), session).unwrap();
        let out = intent(&repo, ARGS, &[], 2);
        assert!(!out.stderr.is_empty());
    }
    write_files(
        dir,
        &[(
            ".codex/sessions/rollout-copy-demo.jsonl",
            &records(&[prompt(REQUEST)]),
        )],
    );
    let out = intent(&repo, ARGS, &[], 2);
    assert!(!out.stderr.is_empty());
    assert!(take_requests(dir).is_empty());
}

#[test]
fn rejects_unverified_claims_without_losing_valid_findings() {
    let repo = fixture();
    write_files(
        repo.path(),
        &[(
            SESSION,
            &records(&[
                prompt(REQUEST),
                json!({"type":"event_msg","payload":{"type":"agent_message","message":"Only the web client."}}),
                prompt("No.\n\n---\nUser selections:\n- message:\n  Only the web client."),
            ]),
        )],
    );
    let valid = drift();
    let mut claims = vec![
        valid.clone(),
        json!([
            valid["kind"],
            valid["messages"],
            valid["documents"],
            valid["impact"],
            valid["correction"]
        ]),
    ];
    for (key, value) in [
        ("kind", json!("nit")),
        ("messages", json!([])),
        ("messages", json!([[1, "every client"]])),
        ("documents", json!([[1, "Only the web client can export."]])),
        (
            "messages",
            json!([{"source":1,"quote":"Only the web client"}]),
        ),
        ("messages", json!([{"source":0,"quote":"every client"}])),
        (
            "messages",
            json!([{"source":2,"quote":"Only the web client"}]),
        ),
        (
            "messages",
            json!([{"source":3,"quote":"Only the web client"}]),
        ),
        (
            "messages",
            json!([{"source":1,"quote":"every client","role":"assistant"}]),
        ),
        ("documents", json!([])),
        ("documents", json!([{"source":1,"quote":" "} ])),
        (
            "documents",
            json!([{"source":1,"quote":"Requires approval"}]),
        ),
        (
            "documents",
            json!([{"source":2,"quote":"Only the web client"}]),
        ),
        ("impact", json!("")),
        ("correction", json!(" ")),
    ] {
        let mut claim = drift();
        claim[key] = value;
        claims.push(claim);
    }
    reply(&repo, json!(claims));
    let out = intent(&repo, ARGS, &[], 3);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["verdict"], "incomplete");
    assert_eq!(report["findings"].as_array().unwrap().len(), 1);
    assert_eq!(report["findings"][0]["messages"][0]["line"], 1);
    assert_eq!(
        report["stage_diagnostics"].as_array().unwrap().len(),
        claims.len() - 1
    );
    assert!(!report.to_string().contains("Requires approval"));
}

#[test]
fn failures_and_partial_responses_are_never_alignment() {
    let repo = fixture();
    for event in [
        json!({"type":"result","text":"{}","tool_calls":0}),
        json!({"type":"result","text":"[[]]","tool_calls":0}),
        json!({"type":"result","text":"{\"findings\":[]} {}","tool_calls":0}),
        json!({"type":"result","text":"{\"findings\":[]}","tool_calls":0,"budget_exhausted":true}),
        json!({"type":"tool","id":1,"name":"read_file","args":{"path":"AGENTS.md"}}),
        json!({"type":"error","message":"HTTP 429"}),
    ] {
        fs::write(repo.path().join("reply"), format!("{event}\n")).unwrap();
        let out = intent(&repo, ARGS, &[], 3);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["verdict"], "incomplete");
        assert_eq!(report["stage_diagnostics"][0]["status"], "error");
        assert_eq!(report["usage"]["stage_calls"], 1);
    }
}
