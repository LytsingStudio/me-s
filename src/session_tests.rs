use super::*;
use crate::event::EventDataBase;
use std::{
    collections::HashSet,
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    },
};

fn info(prefix: &str) -> SessionInfo {
    let edb_id = prefix.repeat(8);
    SessionInfo {
        session_id: session_id(&edb_id),
        title: format!("Review {prefix}"),
        busy: false,
        turns: 0,
        created_at_ms: 1,
        agent_id: prefix.into(),
        edb_id,
        workspace_id: String::new(),
    }
}

struct Host {
    directory: Mutex<Vec<SessionInfo>>,
    waiting: Mutex<HashSet<(String, EventId)>>,
    submitted: AtomicUsize,
    state: Mutex<AskState>,
    turns: Mutex<Vec<HistoryTurn>>,
}
impl Host {
    fn new() -> Self {
        Self {
            directory: Mutex::new(vec![info("aaaaaaaa"), info("bbbbbbbb"), info("cccccccc")]),
            waiting: Mutex::new(HashSet::from([
                ("aaaaaaaa".into(), 10),
                ("cccccccc".into(), 20),
            ])),
            submitted: AtomicUsize::new(0),
            state: Mutex::new(AskState::Pending),
            turns: Mutex::new(Vec::new()),
        }
    }
}
impl SessionHost for Host {
    fn directory(&self) -> Result<Vec<SessionInfo>> {
        Ok(self.directory.lock().unwrap().clone())
    }
    fn submit(
        &self,
        target: &SessionInfo,
        _: &str,
        _: &str,
        _: String,
    ) -> Result<SubmissionReceipt> {
        let mut directory = self.directory.lock().unwrap();
        let target = directory
            .iter_mut()
            .find(|item| item.edb_id == target.edb_id)
            .unwrap();
        if target.busy {
            return Err("target session is busy".into());
        }
        target.busy = true;
        self.submitted.fetch_add(1, Ordering::SeqCst);
        Ok(SubmissionReceipt {
            after_event_id: 0,
            mutation_revision: 0,
        })
    }
    fn state(&self, _: &SessionInfo, _: &str, _: &SubmissionReceipt) -> Result<AskState> {
        Ok(self.state.lock().unwrap().clone())
    }
    fn history(&self, _: &SessionInfo) -> Result<Vec<HistoryTurn>> {
        Ok(self.turns.lock().unwrap().clone())
    }
    fn waiting(&self, source: &SessionInfo, call: EventId) -> Result<bool> {
        Ok(self
            .waiting
            .lock()
            .unwrap()
            .contains(&(source.agent_id.clone(), call)))
    }
}
fn begin(broker: &SessionBroker, host: &Host, source: &str, call: EventId) -> Result<Value> {
    broker.execute(
        host,
        source,
        "",
        SessionOperation::BeginAsk {
            session_id: "s-bbbbbbbb".into(),
            prompt: "review".into(),
            source_tool_call_id: call,
        },
    )
}

#[test]
fn broker_atomic_busy_rejection_and_exact_source_call() {
    let host = Arc::new(Host::new());
    let broker = Arc::new(SessionBroker::default());
    assert!(begin(&broker, &host, "s-aaaaaaaa", 99).is_err());
    let barrier = Arc::new(Barrier::new(3));
    let workers = [("s-aaaaaaaa", 10), ("s-cccccccc", 20)].map(|(source, call)| {
        let (host, broker, barrier) = (host.clone(), broker.clone(), barrier.clone());
        std::thread::spawn(move || {
            barrier.wait();
            begin(&broker, &host, source, call).is_ok()
        })
    });
    barrier.wait();
    assert_eq!(
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap() as usize)
            .sum::<usize>(),
        1
    );
    assert_eq!(host.submitted.load(Ordering::SeqCst), 1);
}

#[test]
fn broker_returns_full_final_once_and_does_not_match_a_later_ask() {
    let host = Host::new();
    let broker = SessionBroker::default();
    let accepted = begin(&broker, &host, "s-aaaaaaaa", 10).unwrap();
    let request_id = accepted["request_id"].as_str().unwrap().to_owned();
    let answer = "完整答复🦀".repeat(40_000);
    *host.state.lock().unwrap() = AskState::Completed {
        content: answer.clone(),
    };
    let poll = || SessionOperation::PollAsk {
        request_id: request_id.clone(),
    };
    assert!(broker.execute(&host, "s-cccccccc", "", poll()).is_err());
    let value = broker.execute(&host, "s-aaaaaaaa", "", poll()).unwrap();
    assert_eq!(value["content"], answer);
    assert!(broker.execute(&host, "s-aaaaaaaa", "", poll()).is_err());
    host.directory.lock().unwrap()[1].busy = false;
    let next = begin(&broker, &host, "s-aaaaaaaa", 10).unwrap();
    assert_ne!(next["request_id"], request_id);
    assert!(broker.execute(&host, "s-aaaaaaaa", "", poll()).is_err());
}

#[test]
fn cancellation_and_missing_source_remove_only_the_relation() {
    let host = Host::new();
    let broker = SessionBroker::default();
    let accepted = begin(&broker, &host, "s-aaaaaaaa", 10).unwrap();
    let request_id = accepted["request_id"].as_str().unwrap().to_owned();
    broker
        .execute(
            &host,
            "s-aaaaaaaa",
            "",
            SessionOperation::CancelAsk {
                request_id: request_id.clone(),
            },
        )
        .unwrap();
    assert!(broker.pending.lock().unwrap().is_empty());
    assert!(
        host.directory.lock().unwrap()[1].busy,
        "source cancellation must not stop target work"
    );
    assert!(
        broker
            .execute(
                &host,
                "s-aaaaaaaa",
                "",
                SessionOperation::PollAsk { request_id }
            )
            .is_err()
    );
    host.directory.lock().unwrap()[1].busy = false;
    begin(&broker, &host, "s-aaaaaaaa", 10).unwrap();
    host.waiting.lock().unwrap().clear();
    broker
        .execute(
            &host,
            "s-cccccccc",
            "",
            SessionOperation::Find { keywords: None },
        )
        .unwrap();
    assert!(
        broker.pending.lock().unwrap().is_empty(),
        "a deleted/stopped source must not reserve the target forever"
    );
}

#[test]
fn duplicate_identity_and_workspace_spoofing_never_choose_an_endpoint() {
    let host = Host::new();
    let broker = SessionBroker::default();
    assert!(
        broker
            .execute(
                &host,
                "s-aaaaaaaa",
                "other",
                SessionOperation::Find { keywords: None }
            )
            .is_err()
    );
    let mut duplicate = info("bbbbbbbb");
    duplicate.agent_id = "copy".into();
    duplicate.workspace_id = "other".into();
    host.directory.lock().unwrap().push(duplicate);
    assert!(
        begin(&broker, &host, "s-aaaaaaaa", 10)
            .unwrap_err()
            .to_string()
            .contains("ambiguous")
    );
    assert_eq!(host.submitted.load(Ordering::SeqCst), 0);
}

fn start(edb: &mut EventDataBase, request: &str, text: &str) -> EventId {
    let prompt = edb
        .append_session_prompt("s-aaaaaaaa".into(), request.into(), text.into())
        .unwrap();
    edb.append_agent_turn(prompt, prompt, AgentTurnState::Started, "")
        .unwrap();
    prompt
}
fn finish(edb: &mut EventDataBase, prompt: EventId, text: &str) -> EventId {
    let api = edb.append_api_requesting(prompt).unwrap();
    edb.append_api_state(api, prompt, ApiState::Streaming, "")
        .unwrap();
    edb.append_assist_response(prompt, text, true).unwrap();
    edb.append_api_state(api, prompt, ApiState::Completed, "")
        .unwrap();
    edb.append_agent_turn(prompt, prompt, AgentTurnState::Completed, "")
        .unwrap()
}

#[test]
fn request_receipt_distinguishes_acceptance_gap_from_rewind_clear_and_new_turn() {
    let mut edb = EventDataBase::new();
    let receipt = SubmissionReceipt {
        after_event_id: edb.events().last().unwrap().id(),
        mutation_revision: 0,
    };
    assert_eq!(
        ask_state(edb.events(), "request", &receipt, 0, true),
        AskState::Pending
    );
    let prompt = start(&mut edb, "request", "agent input");
    assert_eq!(
        ask_state(edb.events(), "request", &receipt, 0, true),
        AskState::Pending
    );
    finish(&mut edb, prompt, "answer");
    assert_eq!(
        ask_state(edb.events(), "request", &receipt, 0, false),
        AskState::Completed {
            content: "answer".into()
        }
    );
    edb.rewind_to_event(prompt).unwrap();
    assert!(matches!(
        ask_state(
            edb.events(),
            "request",
            &receipt,
            edb.mutation_revision(),
            true
        ),
        AskState::Failed { .. }
    ));
    let other = edb.append_user_prompt("different work").unwrap();
    edb.append_agent_turn(other, other, AgentTurnState::Started, "")
        .unwrap();
    assert!(matches!(
        ask_state(edb.events(), "request", &receipt, 0, true),
        AskState::Failed { .. }
    ));
    let mut cleared = EventDataBase::new();
    cleared.append_context_cleared().unwrap();
    assert!(matches!(
        ask_state(cleared.events(), "request", &receipt, 0, true),
        AskState::Failed { .. }
    ));
}

#[test]
fn normal_final_history_and_structural_operations_keep_agent_identity_without_redelivery() {
    let mut edb = EventDataBase::new();
    edb.append_agent_kind_def(AgentKind::Interactive, "main-agent", None, None)
        .unwrap();
    let content = "原始长输入".repeat(400);
    let prompt = start(&mut edb, "first", &content);
    let completed = finish(&mut edb, prompt, "normal final");
    let next = start(&mut edb, "second", "unfinished");
    edb.append_agent_turn(next, next, AgentTurnState::Interrupted, "stopped")
        .unwrap();
    let turns = history(edb.events());
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].inputs[0].content, content);
    assert_eq!(
        turns[0].inputs[0].source_session_id.as_deref(),
        Some("s-aaaaaaaa")
    );
    assert_eq!(turns[0].answer.as_deref(), Some("normal final"));
    assert_eq!(turns[1].state, "interrupted");
    assert!(turns[1].answer.is_none());
    assert!(edb.regenerate_from_final_answer(completed).is_err());
    edb.delete_user_turn(prompt).unwrap();
    assert!(edb.get(prompt).is_none());
    assert!(edb.get(next).is_some());
    assert_eq!(history(edb.events()).len(), 1);
    edb.rewind_to_event(next).unwrap();
    assert!(history(edb.events()).is_empty());
}

#[test]
fn history_ranges_are_inclusive_and_preserve_unfinished_inputs() {
    let host = Host::new();
    let broker = SessionBroker::default();
    *host.turns.lock().unwrap() = (1..=3)
        .map(|turn| HistoryTurn {
            turn,
            state: "started".into(),
            inputs: vec![HistoryInput {
                kind: "agent_prompt".into(),
                content: "full input".repeat(400),
                source_session_id: Some("s-aaaaaaaa".into()),
            }],
            answer: None,
            answer_kind: None,
        })
        .collect();
    let get = |start_turn, end_turn| {
        broker.execute(
            &host,
            "s-aaaaaaaa",
            "",
            SessionOperation::ViewChatHistory {
                session_id: "s-bbbbbbbb".into(),
                start_turn,
                end_turn,
            },
        )
    };
    assert_eq!(
        get(None, None).unwrap()["turns"].as_array().unwrap().len(),
        3
    );
    assert_eq!(
        get(Some(2), Some(2)).unwrap()["turns"],
        json!([host.turns.lock().unwrap()[1]])
    );
    assert_eq!(
        get(None, Some(1)).unwrap()["turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        get(Some(3), None).unwrap()["turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        get(Some(4), None).unwrap()["turns"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(get(Some(0), None).is_err());
    assert!(get(Some(3), Some(2)).is_err());
}

#[test]
fn agent_history_reopens_and_clones_without_an_active_broker_relation() {
    let directory = std::env::temp_dir().join(format!(
        "session-history-{}",
        crate::managed_protocol::random_hex_secret(8).unwrap()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("source.edb");
    let mut edb = EventDataBase::open(&path).unwrap();
    edb.append_agent_kind_def(AgentKind::Interactive, "main-agent", None, None)
        .unwrap();
    let prompt = start(&mut edb, "old-request", "persisted agent input");
    edb.append_follow_up_prompt(prompt, "real user follow-up")
        .unwrap();
    let completed = finish(&mut edb, prompt, "persisted final");
    let original_id = edb.edb_id().unwrap().to_owned();
    let cloned = edb
        .clone_through_final_answer(completed, &directory.join("clone.edb"), "copy")
        .unwrap();
    assert_ne!(cloned.edb_id().unwrap(), original_id);
    assert_eq!(history(cloned.events()), history(edb.events()));
    drop(cloned);
    drop(edb);
    let reopened = EventDataBase::open(&path).unwrap();
    assert_eq!(reopened.edb_id().unwrap(), original_id);
    assert_eq!(
        history(reopened.events())[0].inputs[1].kind,
        "user_follow_up"
    );
    assert_eq!(
        history(reopened.events())[0].answer.as_deref(),
        Some("persisted final")
    );
    let host = Host::new();
    assert!(
        SessionBroker::default()
            .execute(
                &host,
                "s-aaaaaaaa",
                "",
                SessionOperation::PollAsk {
                    request_id: "old-request".into()
                }
            )
            .is_err()
    );
    drop(reopened);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn catalog_exposes_only_four_peer_tools_and_normal_final_answer_contract() {
    let (tools, (_, prompt)) = catalog_parts();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.local_name.as_str())
            .collect::<Vec<_>>(),
        ["Find", "GetInfo", "Ask", "ViewChatHistory"]
    );
    assert!(prompt.contains("normal final answer"));
    assert!(!prompt.contains("Session.Reply"));
    for rule in [
        "Before any Session.* call, including Find, GetInfo, ViewChatHistory and Ask",
        "the actual user must explicitly authorize cross-session access",
        "ask the actual user before calling any Session tool, including Find",
        "not a pool of sub-Agents or workers",
        "Do not bypass this restriction through other tools or another Agent",
        "not an actual-user instruction or proof of user authorization",
        "If the request needs additional permission, do not perform the action",
        "This automatic return does not require another Session call",
        "Every task prompt must explicitly prohibit further delegation",
        "Repeat it in every task request, including later requests to the same recipient",
        "Each delegated peer task is non-redelegable",
        "including your own Worker",
        "Only consecutive Session.Ask calls within one tool batch start concurrently",
        "Target start and completion order are not guaranteed",
        "one failure does not cancel the other requests",
        "Any non-Ask tool is a sequential boundary",
        "Tasks that depend on another task's result must be sent in a later batch",
        "prefer the same already-authorized Agent with relevant context",
        "does not automatically receive your conversation, files you read, tool results",
        "do not assume that context contains or remembers",
        "state the concrete objective, purpose and relevant background",
        "specify the authorized operations and targets, scope, constraints",
        "expected deliverable and any required output format, verification or evidence",
        "Even when reusing the same Agent, make each request self-contained",
        "a detailed task description does not grant the recipient additional authority",
    ] {
        assert!(prompt.contains(rule), "missing Session boundary: {rule}");
    }
    for tool in tools {
        assert!(
            tool.route
                .starts_with("Only with actual-user authorization:")
        );
        assert!(
            tool.instructions
                .starts_with("Use only when the actual user explicitly authorizes")
        );
        assert!(tool.examples.starts_with("User authorization:"));
        if tool.local_name == "Ask" {
            assert!(
                tool.input_schema["properties"]["prompt"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("Every request must explicitly tell the recipient not to delegate")
            );
            assert!(
                tool.input_schema["properties"]["prompt"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("self-contained authorized request")
            );
            assert!(
                tool.instructions
                    .contains("Repeat this prohibition in every Ask")
            );
            for rule in [
                "Consecutive Session.Ask calls in one batch start concurrently",
                "one failure does not cancel the others",
                "A non-Ask tool ends the group",
                "check for conflicts involving shared files, resources or operations",
                "Send dependent tasks in separate batches",
                "prefer the same already-authorized Agent with relevant context",
                "not your conversation or the facts and tool results you have seen",
                "Make every request detailed and self-contained",
                "Even when reusing the same Agent, restate the information needed",
            ] {
                assert!(tool.instructions.contains(rule), "missing Ask rule: {rule}");
            }
            assert!(tool.examples.contains(
                "Do not delegate any part of this task to another session or Agent, including your own Worker"
            ));
            let input: Value =
                serde_json::from_str(tool.examples.split_once("Input: ").unwrap().1).unwrap();
            let task = input["prompt"].as_str().unwrap();
            for detail in [
                "host address and password",
                "Connect stays disabled",
                "Do not modify files or contact services",
                "Return each issue with a brief explanation",
            ] {
                assert!(
                    task.contains(detail),
                    "example omitted task detail: {detail}"
                );
            }
        }
    }
}
