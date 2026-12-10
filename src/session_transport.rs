use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Result,
    event::EventId,
    gateway::Gateway,
    gateway_process::ProcessRoute,
    managed_protocol::{
        SessionParent, bearer_header_value, bearer_token_matches, random_hex_secret,
    },
    session::{SessionHost, SessionInfo, SessionOperation, SubmissionReceipt},
};

pub(crate) const HOST_PATH: &str = "/api/managed/session";
const PARENT_PATH: &str = "/api/session-peer";

#[derive(Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum HostRequest {
    Directory,
    Submit {
        target: SessionInfo,
        source: String,
        request_id: String,
        prompt: String,
    },
    State {
        target: SessionInfo,
        request_id: String,
        receipt: SubmissionReceipt,
    },
    History {
        target: SessionInfo,
    },
    Waiting {
        source: SessionInfo,
        tool_call_id: EventId,
    },
}

impl HostRequest {
    pub(crate) fn execute(self, host: &dyn SessionHost) -> Result<Value> {
        match self {
            Self::Directory => Ok(serde_json::to_value(host.directory()?)?),
            Self::Submit {
                target,
                source,
                request_id,
                prompt,
            } => Ok(serde_json::to_value(host.submit(
                &target,
                &source,
                &request_id,
                prompt,
            )?)?),
            Self::State {
                target,
                request_id,
                receipt,
            } => Ok(serde_json::to_value(host.state(
                &target,
                &request_id,
                &receipt,
            )?)?),
            Self::History { target } => Ok(serde_json::to_value(host.history(&target)?)?),
            Self::Waiting {
                source,
                tool_call_id,
            } => Ok(json!(host.waiting(&source, tool_call_id)?)),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ParentRequest {
    caller: String,
    workspace_id: String,
    operation: SessionOperation,
}

pub(crate) fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(30))
        .build()?)
}

pub(crate) fn request(
    route: &ProcessRoute,
    client: &reqwest::blocking::Client,
    path: &str,
    input: &impl Serialize,
) -> Result<Value> {
    let body = serde_json::to_vec(input)?;
    let response = route
        .transport
        .request(
            client,
            &me_transport::RequestHead {
                method: "POST".into(),
                url: path.into(),
                headers: vec![("Authorization".into(), bearer_header_value(&route.token))],
                body_length: body.len(),
            },
            &body,
        )
        .map_err(|error| format!("session communication failed: {error}"))?;
    let value: Value = response.json()?;
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("session communication failed")
            .to_owned()
            .into());
    }
    value
        .get("value")
        .cloned()
        .ok_or_else(|| "session response omitted its result".into())
}

pub(crate) fn response(result: Result<Value>) -> crate::encrypted_http::HttpResponse {
    let (status, value) = match result {
        Ok(value) => (200, json!({"ok":true,"value":value})),
        Err(error) => (400, json!({"ok":false,"error":error.to_string()})),
    };
    tiny_http::Response::from_data(serde_json::to_vec(&value).expect("JSON value serialization"))
        .with_status_code(status)
        .with_header(tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap())
        .boxed()
}

pub(crate) struct ParentClient {
    route: ProcessRoute,
    workspace_id: String,
    client: reqwest::blocking::Client,
}

impl ParentClient {
    pub(crate) fn new(parent: SessionParent) -> Result<Self> {
        Ok(Self {
            route: ProcessRoute {
                transport: Arc::new(me_transport::blocking::Transport::new(
                    parent.address.clone(),
                )),
                address: parent.address,
                token: parent.token,
            },
            workspace_id: parent.workspace_id,
            client: client()?,
        })
    }

    pub(crate) fn execute(&self, caller: &str, operation: SessionOperation) -> Result<Value> {
        request(
            &self.route,
            &self.client,
            PARENT_PATH,
            &ParentRequest {
                caller: caller.to_owned(),
                workspace_id: self.workspace_id.clone(),
                operation,
            },
        )
    }
}

pub(crate) struct ParentServer {
    address: String,
    token: String,
    gateway: Arc<Mutex<Weak<Gateway>>>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ParentServer {
    pub(crate) fn start() -> Result<Self> {
        let server = tiny_http::Server::http("127.0.0.1:0")
            .map_err(|error| format!("cannot start private session service: {error}"))?;
        let address = format!("http://{}", server.server_addr());
        let token = random_hex_secret(32)?;
        let gateway = Arc::new(Mutex::new(Weak::<Gateway>::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let worker_gateway = gateway.clone();
        let worker_token = token.clone();
        let encrypted = Arc::new(crate::encrypted_http::EncryptedHttp::default());
        let worker = thread::Builder::new()
            .name("me-session-parent".into())
            .spawn(move || {
                while !worker_shutdown.load(Ordering::Acquire) {
                    let incoming = match server.recv_timeout(Duration::from_millis(100)) {
                        Ok(Some(request)) => request,
                        Ok(None) => continue,
                        Err(_) => break,
                    };
                    let gateway = worker_gateway.clone();
                    let token = worker_token.clone();
                    let encrypted = encrypted.clone();
                    thread::spawn(move || {
                        encrypted.serve(
                            incoming,
                            |_| None,
                            |request| {
                                let result = (|| -> Result<Value> {
                                    let authorization = request
                                        .headers()
                                        .iter()
                                        .find(|header| header.field.equiv("Authorization"))
                                        .map(|header| header.value.as_str());
                                    if !bearer_token_matches(authorization, &token) {
                                        return Err(
                                            "private session authentication required".into()
                                        );
                                    }
                                    if request.method() != &tiny_http::Method::Post
                                        || request.url() != PARENT_PATH
                                    {
                                        return Err("unknown private session request".into());
                                    }
                                    let input: ParentRequest =
                                        serde_json::from_reader(request.as_reader())?;
                                    let gateway = gateway
                                        .lock()
                                        .map_err(|_| "session parent is unavailable")?
                                        .upgrade()
                                        .ok_or("session parent stopped")?;
                                    gateway.session_request(
                                        &input.caller,
                                        &input.workspace_id,
                                        input.operation,
                                    )
                                })();
                                response(result)
                            },
                        )
                    });
                }
            })?;
        Ok(Self {
            address,
            token,
            gateway,
            shutdown,
            worker: Some(worker),
        })
    }

    pub(crate) fn attach(&self, gateway: &Arc<Gateway>) -> Result<()> {
        *self
            .gateway
            .lock()
            .map_err(|_| "session parent is unavailable")? = Arc::downgrade(gateway);
        Ok(())
    }

    pub(crate) fn route(&self, workspace_id: &str) -> SessionParent {
        SessionParent {
            address: self.address.clone(),
            token: self.token.clone(),
            workspace_id: workspace_id.to_owned(),
        }
    }
}

impl Drop for ParentServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
