use me::{
    config::{
        GlobalConfig, ModelCapabilities, ModelConfig, ProviderType, WorkspaceConfig,
        workspace_config_path,
    },
    event::{AgentTurnState, ApiState, Event, EventDataBase},
    workspace_bootstrap,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[path = "../src/encrypted_http_test_client.rs"]
mod encrypted_test_client;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "me-session-integration-{}",
            me::managed_protocol::random_hex_secret(8).unwrap()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Service {
    child: Child,
    address: String,
    cookie: String,
}
impl Service {
    fn start(root: &Path, config_home: &Path, gateway: bool) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_ne!(port, 38200);
        drop(listener);
        let mut command = Command::new(if gateway {
            env!("CARGO_BIN_EXE_me-gateway")
        } else {
            env!("CARGO_BIN_EXE_me-s")
        });
        if !gateway {
            command.arg("--no-tui");
        }
        let mut child = command
            .args(["--webui-passkey", "secret", "--webui-port"])
            .arg(port.to_string())
            .current_dir(root)
            .env("ME_CONFIG_HOME", config_home)
            .env("ME_GATEWAY_ME_S", env!("CARGO_BIN_EXE_me-s"))
            .env_remove("HTTP_PROXY")
            .env_remove("http_proxy")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let stderr = child.stderr.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let address = format!("http://127.0.0.1:{port}");
        let mut service = Self {
            child,
            address,
            cookie: String::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                service.child.try_wait().unwrap().is_none(),
                "service exited: {:?}",
                rx.try_iter().collect::<Vec<_>>()
            );
            if let Ok(line) = rx.recv_timeout(Duration::from_millis(100)) {
                if line.starts_with(if gateway { "ME Gateway: " } else { "WebUI: " }) {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "service startup timed out");
        }
        let response = encrypted_test_client::Client::new()
            .post(format!("{}/api/auth/login", service.address))
            .json(&json!({"password":"secret","browser_port":port}))
            .send()
            .unwrap();
        assert!(response.status().is_success());
        service.cookie = response.headers()[reqwest::header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        service
    }
    fn post(&self, path: &str, value: Value) -> Value {
        encrypted_test_client::Client::new()
            .post(format!("{}{path}", self.address))
            .header(reqwest::header::COOKIE, &self.cookie)
            .json(&value)
            .send()
            .unwrap()
            .json()
            .unwrap()
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        #[cfg(windows)]
        let _ = self.child.kill();
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

fn configure(home: &Path, base_url: String) {
    fs::create_dir_all(home.join("conf.d")).unwrap();
    let config = GlobalConfig {
        version: 1,
        default_model: "session-test".into(),
        models: vec![ModelConfig {
            name: "session-test".into(),
            provider: ProviderType::OpenaiCompatible,
            reserve_output_context: true,
            base_url,
            endpoint: "/chat/completions".into(),
            api_key: Some("fixture-only".into()),
            api_key_env: None,
            credential_file: None,
            model: "fixture".into(),
            source_url: None,
            timeout_seconds: 15,
            capabilities: ModelCapabilities {
                context_window: 524288,
                reasoning_efforts: vec!["unset".into()],
                ..Default::default()
            },
            parameters: Default::default(),
            effort_parameters: Default::default(),
        }],
    };
    config.save(&home.join("conf.d/models.toml")).unwrap();
}
fn initialize(root: &Path, orchestrator: &str) {
    fs::create_dir_all(root).unwrap();
    workspace_bootstrap::create(root, "session-test").unwrap();
    let path = workspace_config_path(root);
    let mut config = WorkspaceConfig::load(&path).unwrap();
    config.orchestrator = orchestrator.into();
    config.save(&path).unwrap();
}
fn receive(server: &tiny_http::Server) -> (tiny_http::Request, Value) {
    let mut request = server
        .recv_timeout(Duration::from_secs(20))
        .unwrap()
        .expect("expected mock model request");
    let value = serde_json::from_reader(request.as_reader()).unwrap();
    (request, value)
}
fn respond(request: tiny_http::Request, delta: Value) {
    let body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":delta}]})
    );
    request
        .respond(tiny_http::Response::from_string(body).with_header(
            tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
        ))
        .unwrap();
}
fn tool(request: tiny_http::Request, name: &str, id: &str, args: Value) {
    respond(
        request,
        json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}),
    );
}
fn tool_result(request: &Value, id: &str) -> Value {
    let message = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("missing tool result {id}"));
    serde_json::from_str(message["content"].as_str().unwrap()).unwrap()
}
fn wait_final(
    service: &Service,
    command: &str,
    agent: &str,
    path: &Path,
    answer: &str,
) -> EventDataBase {
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let url = format!(
            "{}{}/ui-projections/{agent}/state",
            service.address,
            command.trim_end_matches("/command")
        );
        let value: Value = encrypted_test_client::Client::new()
            .get(url)
            .header(reqwest::header::COOKIE, &service.cookie)
            .send()
            .unwrap()
            .json()
            .unwrap();
        if value["state"]["turn_state"]["state"] == "completed" {
            let edb = EventDataBase::open(path).unwrap();
            assert!(edb.events().iter().any(|event| matches!(event, Event::AssistResponse(response) if response.finished && response.content == answer)));
            return edb;
        }
        assert!(
            Instant::now() < deadline,
            "final answer did not complete: {value}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn session_normal_final_roundtrips_direct_and_gateway_with_complete_tool_output() {
    for gateway in [false, true] {
        for source_kind in ["main-agent", "manager-agent"] {
            let fixture = Fixture::new();
            let (root, home, external) = (
                fixture.0.join("root"),
                fixture.0.join("config"),
                fixture.0.join("peer"),
            );
            let model_server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            configure(&home, format!("http://{}/v1", model_server.server_addr()));
            initialize(&root, source_kind);
            if gateway {
                initialize(&external, "main-agent");
            }
            let service = Service::start(&root, &home, gateway);
            let source_command = if gateway {
                "/api/workspaces/chat/command"
            } else {
                "/api/command"
            };
            let target_id;
            let target_path;
            let target_command;
            if gateway {
                let opened = service.post("/api/gateway/workspaces/open", json!({"path":external}));
                assert_eq!(opened["ok"], true, "{opened}");
                let workspace = opened["workspace_id"].as_str().unwrap();
                target_command = format!("/api/workspaces/{workspace}/command");
                target_id = "main".to_owned();
                target_path = external.join(".me/edb/main.edb");
                assert!(
                    !encrypted_test_client::Client::new()
                        .post(format!(
                            "{}/api/workspaces/{workspace}/managed/session",
                            service.address
                        ))
                        .header(reqwest::header::COOKIE, &service.cookie)
                        .json(&json!({"operation":"directory"}))
                        .send()
                        .unwrap()
                        .status()
                        .is_success(),
                    "private session host must not be exposed by the public workspace proxy"
                );
            } else {
                let created = service.post(
                    source_command,
                    json!({"command":"add_agent","orchestrator":"main-agent"}),
                );
                assert_eq!(created["ok"], true, "{created}");
                target_id = created["receipt"]["agent_id"].as_str().unwrap().to_owned();
                target_path = root.join(".me/edb").join(format!("{target_id}.edb"));
                target_command = source_command.into();
            }
            service.post(
                source_command,
                json!({"command":"add_agent","orchestrator":"chatbot"}),
            );
            let source_path = root.join(".me/edb/main.edb");
            let source_sid = me::session::session_id(
                EventDataBase::open(&source_path).unwrap().edb_id().unwrap(),
            );
            let target_sid = me::session::session_id(
                EventDataBase::open(&target_path).unwrap().edb_id().unwrap(),
            );
            let question = "complete agent input <&>".repeat(100);
            let answer = "complete-answer-".repeat(20_000);
            let expected = answer.clone();
            let expected_question = question.clone();
            let server = thread::spawn(move || {
                let (request, value) = receive(&model_server);
                let names = value["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|tool| tool["function"]["name"].as_str())
                    .collect::<Vec<_>>();
                assert_eq!(
                    names
                        .iter()
                        .filter(|name| name.starts_with("Session_"))
                        .count(),
                    4
                );
                tool(request, "Session_Find", "find", json!({}));
                let (request, value) = receive(&model_server);
                let found = tool_result(&value, "find");
                let sessions = found["result"]["detail"]["sessions"].as_array().unwrap();
                assert_eq!(
                    sessions.len(),
                    2,
                    "Chatbot and dedicated Workers must not appear"
                );
                assert!(sessions.iter().any(|item| item["session_id"] == target_sid));
                tool(
                    request,
                    "Session_Ask",
                    "ask",
                    json!({"session_id":target_sid,"prompt":expected_question}),
                );
                let (request, value) = receive(&model_server);
                let input = value["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|message| message["content"].as_str())
                    .find(|text| text.starts_with("<agent_prompt "))
                    .expect("target must receive an independent agent prompt");
                assert!(input.contains(&format!("source_session_id=\"{source_sid}\"")));
                assert!(
                    input.contains(
                        &expected_question
                            .replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;")
                    )
                );
                respond(request, json!({"content":expected}));
                let (request, value) = receive(&model_server);
                let result = tool_result(&value, "ask");
                assert_eq!(result["truncate"], false);
                assert_eq!(result["result"]["detail"]["reply"], expected);
                respond(
                    request,
                    json!({"content":"source received complete answer"}),
                );
            });
            let sent = service.post(
                source_command,
                json!({"command":"submit_user_prompt","agent_id":"main","content":"ask the peer"}),
            );
            assert_eq!(sent["ok"], true, "{sent}");
            let source_edb = wait_final(
                &service,
                source_command,
                "main",
                &source_path,
                "source received complete answer",
            );
            let target_edb =
                wait_final(&service, &target_command, &target_id, &target_path, &answer);
            server.join().unwrap();
            assert!(target_edb.events().iter().any(
                |event| matches!(event, Event::SessionPrompt(prompt) if prompt.content == question)
            ));
            assert_eq!(target_edb.events().iter().filter(|event| matches!(event, Event::ApiStateUpdate(update) if update.state == ApiState::Requesting)).count(), 1);
            let completed = target_edb.events().iter().rev().find(|event| matches!(event, Event::AgentTurn(turn) if turn.state == AgentTurnState::Completed)).unwrap().id();
            let denied = service.post(&target_command, json!({"command":"regenerate","agent_id":target_id,"final_answer_event_id":completed}));
            assert_eq!(denied["ok"], false);
            assert!(
                source_edb.events().iter().any(
                    |event| matches!(event, Event::ToolCall(call) if call.name == "Session.Ask")
                )
            );
            drop(source_edb);
            drop(target_edb);
            drop(service);
        }
    }
}

fn peer_service(
    fixture: &Fixture,
    model_server: &tiny_http::Server,
    gateway: bool,
) -> (Service, String, String, String, PathBuf) {
    let (root, home, peer) = (
        fixture.0.join("root"),
        fixture.0.join("config"),
        fixture.0.join("peer"),
    );
    configure(&home, format!("http://{}/v1", model_server.server_addr()));
    initialize(&root, "main-agent");
    if gateway {
        initialize(&peer, "main-agent");
    }
    let service = Service::start(&root, &home, gateway);
    let source_command = if gateway {
        "/api/workspaces/chat/command"
    } else {
        "/api/command"
    }
    .to_owned();
    let (target, target_command, path) = if gateway {
        let opened = service.post("/api/gateway/workspaces/open", json!({"path":peer}));
        assert_eq!(opened["ok"], true, "{opened}");
        (
            "main".to_owned(),
            format!(
                "/api/workspaces/{}/command",
                opened["workspace_id"].as_str().unwrap()
            ),
            peer.join(".me/edb/main.edb"),
        )
    } else {
        let created = service.post(
            &source_command,
            json!({"command":"add_agent","orchestrator":"main-agent"}),
        );
        let target = created["receipt"]["agent_id"].as_str().unwrap().to_owned();
        let path = root.join(".me/edb").join(format!("{target}.edb"));
        (target, source_command.clone(), path)
    };
    (service, source_command, target, target_command, path)
}

#[test]
fn session_final_after_source_cancellation_is_stored_without_delivery_or_target_failure() {
    for gateway in [false, true] {
        let fixture = Fixture::new();
        let model_server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let (service, source_command, target, target_command, path) =
            peer_service(&fixture, &model_server, gateway);
        let target_sid =
            me::session::session_id(EventDataBase::open(&path).unwrap().edb_id().unwrap());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (request, _) = receive(&model_server);
            tool(
                request,
                "Session_Ask",
                "orphan-ask",
                json!({"session_id":target_sid,"prompt":"finish even if the caller stops waiting"}),
            );
            let (request, value) = receive(&model_server);
            assert!(value["messages"].as_array().unwrap().iter().any(|message| {
                message["content"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("<agent_prompt "))
            }));
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            respond(
                request,
                json!({"content":"orphan final remains in history"}),
            );
            assert!(
                model_server
                    .recv_timeout(Duration::from_millis(800))
                    .unwrap()
                    .is_none(),
                "a cancelled source must not start another model request"
            );
        });
        service.post(
            &source_command,
            json!({"command":"submit_user_prompt","agent_id":"main","content":"ask then cancel"}),
        );
        started_rx.recv_timeout(Duration::from_secs(20)).unwrap();
        let aborted = service.post(
            &source_command,
            json!({"command":"abort_turn","agent_id":"main"}),
        );
        assert_eq!(aborted["ok"], true, "{aborted}");
        release_tx.send(()).unwrap();
        let target_edb = wait_final(
            &service,
            &target_command,
            &target,
            &path,
            "orphan final remains in history",
        );
        assert!(
            target_edb
                .events()
                .iter()
                .any(|event| matches!(event, Event::SessionPrompt(_)))
        );
        server.join().unwrap();
        let source = EventDataBase::open(&fixture.0.join("root/.me/edb/main.edb")).unwrap();
        assert_eq!(
            me::event::latest_agent_turn(source.events())
                .unwrap()
                .unwrap()
                .state,
            AgentTurnState::Interrupted
        );
        assert!(!source.events().iter().any(|event| matches!(event, Event::ToolCallResult(result) if result.state == me::event::ToolResultState::Succeeded && result.detail.contains("orphan final"))));
        drop(source);
        drop(target_edb);
        drop(service);
    }
}

#[test]
fn session_waits_through_api_retry_and_fails_after_final_target_error() {
    for gateway in [false, true] {
        for final_failure in [false, true] {
            let fixture = Fixture::new();
            let model_server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let (service, command, target, target_command, path) =
                peer_service(&fixture, &model_server, gateway);
            let target_sid =
                me::session::session_id(EventDataBase::open(&path).unwrap().edb_id().unwrap());
            let server = thread::spawn(move || {
                let (request, _) = receive(&model_server);
                tool(
                    request,
                    "Session_Ask",
                    "retry-ask",
                    json!({"session_id":target_sid,"prompt":"retry target"}),
                );
                for attempt in 0..if final_failure { 6 } else { 2 } {
                    let (request, value) = receive(&model_server);
                    assert!(
                        value["messages"].as_array().unwrap().iter().any(|message| {
                            message["content"]
                                .as_str()
                                .is_some_and(|text| text.starts_with("<agent_prompt "))
                        }),
                        "Ask must remain pending during retry {attempt}"
                    );
                    if !final_failure && attempt == 1 {
                        respond(request, json!({"content":"retried target final"}));
                    } else {
                        request
                            .respond(
                                tiny_http::Response::from_string("fixture temporary failure")
                                    .with_status_code(500),
                            )
                            .unwrap();
                    }
                }
                let (request, value) = receive(&model_server);
                let result = tool_result(&value, "retry-ask");
                assert_eq!(
                    result["result"]["state"],
                    if final_failure { "failed" } else { "succeeded" }
                );
                if !final_failure {
                    assert_eq!(result["result"]["detail"]["reply"], "retried target final");
                }
                respond(request, json!({"content":"source observed target outcome"}));
            });
            service.post(&command, json!({"command":"submit_user_prompt","agent_id":"main","content":"request retry test"}));
            let source = wait_final(
                &service,
                &command,
                "main",
                &fixture.0.join("root/.me/edb/main.edb"),
                "source observed target outcome",
            );
            server.join().unwrap();
            let target_edb = EventDataBase::open(&path).unwrap();
            assert_eq!(
                me::event::latest_agent_turn(target_edb.events())
                    .unwrap()
                    .unwrap()
                    .state,
                if final_failure {
                    AgentTurnState::Interrupted
                } else {
                    AgentTurnState::Completed
                }
            );
            assert_eq!(target_edb.events().iter().filter(|event| matches!(event, Event::ApiStateUpdate(update) if update.state == ApiState::Requesting)).count(), if final_failure { 6 } else { 2 });
            drop(source);
            drop(target_edb);
            drop(service);
            let _ = (target, target_command);
        }
    }
}

#[test]
fn session_target_stop_and_gateway_workspace_close_fail_the_source_ask() {
    for gateway in [false, true] {
        for close in [false, true] {
            if close && !gateway {
                continue;
            }
            let fixture = Fixture::new();
            let model_server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let (service, command, target, target_command, path) =
                peer_service(&fixture, &model_server, gateway);
            let target_sid =
                me::session::session_id(EventDataBase::open(&path).unwrap().edb_id().unwrap());
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let (request, _) = receive(&model_server);
                tool(
                    request,
                    "Session_Ask",
                    "stop-ask",
                    json!({"session_id":target_sid,"prompt":"target stop test"}),
                );
                let (target_request, _) = receive(&model_server);
                started_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                drop(target_request);
                let (request, value) = receive(&model_server);
                assert_eq!(tool_result(&value, "stop-ask")["result"]["state"], "failed");
                respond(request, json!({"content":"source observed stop"}));
            });
            service.post(&command, json!({"command":"submit_user_prompt","agent_id":"main","content":"ask target that will stop"}));
            started_rx.recv_timeout(Duration::from_secs(20)).unwrap();
            let stopped = if close {
                let workspace = target_command
                    .strip_prefix("/api/workspaces/")
                    .unwrap()
                    .strip_suffix("/command")
                    .unwrap();
                service.post(
                    &format!("/api/gateway/workspaces/{workspace}/close"),
                    json!({}),
                )
            } else {
                service.post(
                    &target_command,
                    json!({"command":"abort_turn","agent_id":target}),
                )
            };
            assert_eq!(stopped["ok"], true, "{stopped}");
            release_tx.send(()).unwrap();
            let source = wait_final(
                &service,
                &command,
                "main",
                &fixture.0.join("root/.me/edb/main.edb"),
                "source observed stop",
            );
            server.join().unwrap();
            drop(source);
            drop(service);
        }
    }
}
