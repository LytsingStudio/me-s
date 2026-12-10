use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

use serde::Serialize;

use crate::{
    Result,
    config::{GlobalConfig, global_config_path},
    gateway_process::{ManagedProcess, ProcessRoute, me_s_executable},
    gateway_settings::GatewaySettings,
    gateway_state::{BUILTIN_WORKSPACE_ID, GatewayState, WorkspaceRecord},
    managed_protocol::bearer_header_value,
    workspace_bootstrap::{self, WorkspaceBootstrap},
};

const MAX_NOTICES: usize = 32;

#[derive(Clone, Serialize)]
pub struct GatewayWorkspace {
    pub id: String,
    pub name: String,
    pub path: String,
    pub builtin: bool,
}

#[derive(Clone, Serialize)]
pub struct GatewayNotice {
    pub id: u64,
    pub message: String,
}

#[derive(Serialize)]
pub struct GatewaySnapshot {
    pub ok: bool,
    pub version: &'static str,
    pub gateway_root: String,
    pub workspaces: Vec<GatewayWorkspace>,
    pub selected_workspace_id: Option<String>,
    pub selected_agent_id: Option<String>,
    pub notices: Vec<GatewayNotice>,
}

pub struct ProxyResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub content_encoding: Option<String>,
    pub content_disposition: Option<String>,
    pub accept_ranges: Option<String>,
    pub content_range: Option<String>,
    pub vary: Option<String>,
    pub remote_sequence: Option<String>,
    pub screen_width: Option<String>,
    pub screen_height: Option<String>,
    pub frame_width: Option<String>,
    pub frame_height: Option<String>,
    pub content_length: Option<usize>,
    pub body: Box<dyn Read + Send>,
}

pub enum OpenWorkspaceOutcome {
    Opened(String),
    RequiresInitialization { path: String },
}

#[derive(Serialize)]
pub struct DirectoryListing {
    pub ok: bool,
    pub path: Option<String>,
    pub parent: Option<String>,
    pub root_selector: bool,
    pub parent_is_root_selector: bool,
    pub entries: Vec<DirectoryEntry>,
}

#[derive(Serialize)]
pub struct DirectoryEntry {
    pub name: String,
    pub path: String,
    pub kind: &'static str,
    pub modified_at_ms: Option<u64>,
    pub size_bytes: Option<u64>,
}

pub struct Gateway {
    root: PathBuf,
    me_s: PathBuf,
    global_config: PathBuf,
    settings: Mutex<GlobalConfig>,
    state: Mutex<GatewayState>,
    processes: Mutex<HashMap<String, ManagedProcess>>,
    notices: Mutex<VecDeque<GatewayNotice>>,
    next_notice: AtomicU64,
    lifecycle: Mutex<()>,
    shutting_down: AtomicBool,
    proxy_client: reqwest::blocking::Client,
    download_proxy_client: reqwest::blocking::Client,
    session_broker: crate::session::SessionBroker,
    session_server: crate::session_transport::ParentServer,
}

impl Gateway {
    pub fn start(root: &Path) -> Result<Arc<Self>> {
        let global_config = global_config_path()?;
        let global = GlobalConfig::load(&global_config)?;
        let root = fs::canonicalize(root)?;
        if !root.is_dir() {
            return Err(format!("me-gateway root is not a directory: {}", root.display()).into());
        }
        workspace_bootstrap::initialize_if_missing(&root, &global.default_model)?;
        let me_s = me_s_executable()?;
        let mut state = GatewayState::load(&root)?;
        let session_server = crate::session_transport::ParentServer::start()?;
        let builtin =
            ManagedProcess::start(&me_s, &root, session_server.route(BUILTIN_WORKSPACE_ID))
                .map_err(|error| format!("无法启动聊天工作区：{error}"))?;
        let gateway = Arc::new(Self {
            root: root.clone(),
            me_s,
            global_config,
            settings: Mutex::new(global),
            state: Mutex::new(GatewayState::default()),
            processes: Mutex::new(HashMap::from([(BUILTIN_WORKSPACE_ID.to_owned(), builtin)])),
            notices: Mutex::new(VecDeque::new()),
            next_notice: AtomicU64::new(1),
            lifecycle: Mutex::new(()),
            shutting_down: AtomicBool::new(false),
            proxy_client: reqwest::blocking::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(60))
                .build()?,
            download_proxy_client: reqwest::blocking::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(2))
                .build()?,
            session_broker: crate::session::SessionBroker::default(),
            session_server,
        });
        gateway.session_server.attach(&gateway)?;

        let mut restored = Vec::new();
        let mut paths = HashSet::from([root]);
        for record in state.external_workspaces.drain(..) {
            let path = match canonical_directory(&record.path) {
                Ok(path) => path,
                Err(_) => {
                    gateway
                        .push_notice(format!("无法打开工作区“{}”", workspace_name(&record.path)));
                    continue;
                }
            };
            if !paths.insert(path.clone()) {
                continue;
            }
            match ManagedProcess::start(
                &gateway.me_s,
                &path,
                gateway.session_server.route(&record.id),
            ) {
                Ok(process) => {
                    gateway
                        .processes
                        .lock()
                        .map_err(|_| "gateway process registry is unavailable")?
                        .insert(record.id.clone(), process);
                    restored.push(WorkspaceRecord {
                        id: record.id,
                        path,
                    });
                }
                Err(error) => {
                    eprintln!(
                        "warning: failed to restore Workspace {}: {error}",
                        path.display()
                    );
                    gateway.push_notice(format!("无法打开工作区“{}”", workspace_name(&path)));
                }
            }
        }
        state.external_workspaces = restored;
        if state
            .selected_workspace_id
            .as_deref()
            .is_none_or(|selected| {
                selected != BUILTIN_WORKSPACE_ID
                    && !state
                        .external_workspaces
                        .iter()
                        .any(|item| item.id == selected)
            })
        {
            state.selected_workspace_id = Some(BUILTIN_WORKSPACE_ID.to_owned());
            state.selected_agent_id = None;
        }
        state.save(&gateway.root)?;
        *gateway
            .state
            .lock()
            .map_err(|_| "gateway state is unavailable")? = state;
        Ok(gateway)
    }

    pub fn snapshot(&self) -> Result<GatewaySnapshot> {
        let state = self
            .state
            .lock()
            .map_err(|_| "gateway state is unavailable")?
            .clone();
        let mut workspaces = vec![GatewayWorkspace {
            id: BUILTIN_WORKSPACE_ID.to_owned(),
            name: "聊天".into(),
            path: crate::host_path::public_host_path(&self.root),
            builtin: true,
        }];
        workspaces.extend(
            state
                .external_workspaces
                .iter()
                .map(|record| GatewayWorkspace {
                    id: record.id.clone(),
                    name: workspace_name(&record.path),
                    path: crate::host_path::public_host_path(&record.path),
                    builtin: false,
                }),
        );
        let notices = self
            .notices
            .lock()
            .map_err(|_| "gateway notice store is unavailable")?
            .iter()
            .cloned()
            .collect();
        Ok(GatewaySnapshot {
            ok: true,
            version: env!("CARGO_PKG_VERSION"),
            gateway_root: crate::host_path::public_host_path(&self.root),
            workspaces,
            selected_workspace_id: state.selected_workspace_id,
            selected_agent_id: state.selected_agent_id,
            notices,
        })
    }

    pub fn open_workspace(&self, path: &Path, initialize: bool) -> Result<OpenWorkspaceOutcome> {
        let _lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| "gateway lifecycle is unavailable")?;
        let path = canonical_directory(path)?;
        if path == self.root {
            return Ok(OpenWorkspaceOutcome::Opened(
                BUILTIN_WORKSPACE_ID.to_owned(),
            ));
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| "gateway state is unavailable")?;
        if let Some(record) = state
            .external_workspaces
            .iter()
            .find(|record| record.path == path)
        {
            return Ok(OpenWorkspaceOutcome::Opened(record.id.clone()));
        }
        match workspace_bootstrap::inspect(&path)? {
            WorkspaceBootstrap::Ready(_) => {}
            WorkspaceBootstrap::Missing if !initialize => {
                return Ok(OpenWorkspaceOutcome::RequiresInitialization {
                    path: crate::host_path::public_host_path(&path),
                });
            }
            WorkspaceBootstrap::Missing => {
                let global = GlobalConfig::load(&self.global_config)?;
                workspace_bootstrap::create_new(&path, &global.default_model)?;
            }
        }
        let id = self.new_workspace_id(&state)?;
        let process = ManagedProcess::start(&self.me_s, &path, self.session_server.route(&id))?;
        let mut updated = state.clone();
        updated.external_workspaces.push(WorkspaceRecord {
            id: id.clone(),
            path,
        });
        updated.selected_workspace_id = Some(id.clone());
        updated.selected_agent_id = None;
        updated.save(&self.root)?;
        self.processes
            .lock()
            .map_err(|_| "gateway process registry is unavailable")?
            .insert(id.clone(), process);
        *state = updated;
        Ok(OpenWorkspaceOutcome::Opened(id))
    }

    pub fn create_workspace(&self, parent: &Path, name: &str) -> Result<String> {
        validate_directory_name(name)?;
        let parent = canonical_directory(parent)?;
        let path = parent.join(name);
        fs::create_dir(&path)?;
        let global = GlobalConfig::load(&self.global_config)?;
        workspace_bootstrap::create_new(&path, &global.default_model)?;
        match self.open_workspace(&path, false)? {
            OpenWorkspaceOutcome::Opened(id) => Ok(id),
            OpenWorkspaceOutcome::RequiresInitialization { .. } => {
                Err("new Workspace was not initialized".into())
            }
        }
    }

    pub fn create_directory(&self, parent: &Path, name: &str) -> Result<PathBuf> {
        validate_directory_name(name)?;
        let parent = canonical_directory(parent)?;
        let path = parent.join(name);
        fs::create_dir(&path)?;
        canonical_directory(&path)
    }

    pub fn close_workspace(&self, id: &str) -> Result<()> {
        if id == BUILTIN_WORKSPACE_ID {
            return Err("聊天工作区不能关闭".into());
        }
        let _lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| "gateway lifecycle is unavailable")?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "gateway state is unavailable")?;
        let index = state
            .external_workspaces
            .iter()
            .position(|record| record.id == id)
            .ok_or("工作区当前未打开")?;
        let mut updated = state.clone();
        updated.external_workspaces.remove(index);
        if updated.selected_workspace_id.as_deref() == Some(id) {
            updated.selected_workspace_id = Some(BUILTIN_WORKSPACE_ID.to_owned());
            updated.selected_agent_id = None;
        }
        updated.save(&self.root)?;
        *state = updated;
        drop(state);
        self.processes
            .lock()
            .map_err(|_| "gateway process registry is unavailable")?
            .remove(id);
        self.session_broker.remove_workspace(id);
        Ok(())
    }

    pub fn select(&self, workspace_id: &str, agent_id: Option<String>) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "gateway state is unavailable")?;
        if workspace_id != BUILTIN_WORKSPACE_ID
            && !state
                .external_workspaces
                .iter()
                .any(|record| record.id == workspace_id)
        {
            return Err("工作区当前未打开".into());
        }
        let mut updated = state.clone();
        updated.selected_workspace_id = Some(workspace_id.to_owned());
        updated.selected_agent_id = agent_id;
        updated.save(&self.root)?;
        *state = updated;
        Ok(())
    }

    pub fn poll(&self) -> Result<()> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Ok(());
        }
        let _lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| "gateway lifecycle is unavailable")?;
        let mut processes = self
            .processes
            .lock()
            .map_err(|_| "gateway process registry is unavailable")?;
        if processes
            .get_mut(BUILTIN_WORKSPACE_ID)
            .is_none_or(|process| process.has_exited().unwrap_or(true))
        {
            return Err("聊天工作区已停止运行".into());
        }
        let failed = processes
            .iter_mut()
            .filter_map(|(id, process)| {
                (id != BUILTIN_WORKSPACE_ID && process.has_exited().unwrap_or(true))
                    .then_some(id.clone())
            })
            .collect::<Vec<_>>();
        if failed.is_empty() {
            return Ok(());
        }
        for id in &failed {
            processes.remove(id);
        }
        drop(processes);
        let mut state = self
            .state
            .lock()
            .map_err(|_| "gateway state is unavailable")?;
        let mut updated = state.clone();
        for id in failed {
            self.session_broker.remove_workspace(&id);
            if let Some(index) = updated
                .external_workspaces
                .iter()
                .position(|record| record.id == id)
            {
                let record = updated.external_workspaces.remove(index);
                self.push_notice(format!(
                    "工作区“{}”已停止运行",
                    workspace_name(&record.path)
                ));
            }
            if updated.selected_workspace_id.as_deref() == Some(&id) {
                updated.selected_workspace_id = Some(BUILTIN_WORKSPACE_ID.to_owned());
                updated.selected_agent_id = None;
            }
        }
        updated.save(&self.root)?;
        *state = updated;
        Ok(())
    }

    pub fn proxy(
        &self,
        workspace_id: &str,
        method: reqwest::Method,
        child_path: &str,
        query: Option<&str>,
        content_type: Option<&str>,
        accept_encoding: Option<&str>,
        range: Option<&str>,
        body: Vec<u8>,
    ) -> Result<ProxyResponse> {
        validate_proxy_request(child_path, query)?;
        let route = self.process_route(workspace_id)?;
        let mut url = reqwest::Url::parse(&format!("{}/api/{child_path}", route.address))?;
        url.set_query(query);
        let client = if parse_file_download_content_path(child_path).is_some()
            || matches!(
                crate::image_toolbox::parse_image_path(child_path),
                Some((_, _, "original"))
            ) {
            &self.download_proxy_client
        } else {
            &self.proxy_client
        };
        let mut headers = vec![(
            "Authorization".to_owned(),
            bearer_header_value(&route.token),
        )];
        if let Some(value) = content_type {
            headers.push(("Content-Type".into(), value.to_owned()));
        }
        if let Some(value) = accept_encoding {
            headers.push(("Accept-Encoding".into(), value.to_owned()));
        }
        if let Some(value) = range {
            headers.push(("Range".into(), value.to_owned()));
        }
        let head = me_transport::RequestHead {
            method: method.as_str().to_owned(),
            url: format!(
                "{}{}",
                url.path(),
                url.query().map(|q| format!("?{q}")).unwrap_or_default()
            ),
            headers,
            body_length: body.len(),
        };
        let response = route
            .transport
            .request(client, &head, &body)
            .map_err(|_| "工作区请求未能完成")?;
        let status = response.head.status;
        let header =
            |name: reqwest::header::HeaderName| response.header(name.as_str()).map(str::to_owned);
        let content_type = header(reqwest::header::CONTENT_TYPE);
        let content_encoding = header(reqwest::header::CONTENT_ENCODING);
        let content_disposition = header(reqwest::header::CONTENT_DISPOSITION);
        let accept_ranges = header(reqwest::header::ACCEPT_RANGES);
        let content_range = header(reqwest::header::CONTENT_RANGE);
        let vary = header(reqwest::header::VARY);
        let remote_sequence = header(reqwest::header::HeaderName::from_static(
            "x-me-remote-sequence",
        ));
        let screen_width = header(reqwest::header::HeaderName::from_static(
            "x-me-screen-width",
        ));
        let screen_height = header(reqwest::header::HeaderName::from_static(
            "x-me-screen-height",
        ));
        let frame_width = header(reqwest::header::HeaderName::from_static("x-me-frame-width"));
        let frame_height = header(reqwest::header::HeaderName::from_static(
            "x-me-frame-height",
        ));
        let content_length = response
            .head
            .body_length
            .and_then(|length| usize::try_from(length).ok());
        Ok(ProxyResponse {
            status,
            content_type,
            content_encoding,
            content_disposition,
            accept_ranges,
            content_range,
            vary,
            remote_sequence,
            screen_width,
            screen_height,
            frame_width,
            frame_height,
            content_length,
            body: Box::new(response.body),
        })
    }

    pub fn list_directory_roots(&self) -> Result<DirectoryListing> {
        Ok(DirectoryListing {
            ok: true,
            path: None,
            parent: None,
            root_selector: true,
            parent_is_root_selector: false,
            entries: host_directory_roots()?,
        })
    }

    pub fn list_directories(&self, path: Option<&Path>) -> Result<DirectoryListing> {
        let path = canonical_directory(path.unwrap_or(&self.root))?;
        let mut entries = fs::read_dir(&path)?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let file_type = entry.file_type().ok()?;
                if file_type.is_symlink() || (!file_type.is_dir() && !file_type.is_file()) {
                    return None;
                }
                let metadata = entry.metadata().ok();
                let kind = if file_type.is_dir() {
                    "directory"
                } else {
                    "file"
                };
                Some(DirectoryEntry {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    path: crate::host_path::public_host_path(entry.path()),
                    kind,
                    modified_at_ms: metadata.as_ref().and_then(modified_at_ms),
                    size_bytes: if kind == "file" {
                        metadata.as_ref().map(|value| value.len())
                    } else {
                        None
                    },
                })
            })
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| (entry.kind == "file", entry.name.to_lowercase()));
        let parent = path.parent().map(crate::host_path::public_host_path);
        Ok(DirectoryListing {
            ok: true,
            path: Some(crate::host_path::public_host_path(&path)),
            parent_is_root_selector: cfg!(windows) && parent.is_none(),
            parent,
            root_selector: false,
            entries,
        })
    }

    pub fn settings(&self) -> Result<GatewaySettings> {
        let settings = self.settings.lock().map_err(|_| "设置暂不可用")?;
        Ok(GatewaySettings::from_global(&settings))
    }

    pub fn save_settings(&self, settings: GatewaySettings) -> Result<GatewaySettings> {
        let mut current = self.settings.lock().map_err(|_| "设置暂不可用")?;
        let updated = settings
            .into_global(&current)
            .map_err(|_| "设置格式或内容无效，原配置未更改")?;
        let effective = crate::model::ModelRuntime::prepare_config(updated.clone())
            .map_err(|_| "设置无法应用，原配置未更改")?;
        updated
            .save(&self.global_config)
            .map_err(|_| "无法保存配置文件，原配置未更改")?;
        *current = updated;
        self.apply_model_config(&effective)
            .map_err(|error| format!("配置已保存，但{error}"))?;
        Ok(GatewaySettings::from_global(&current))
    }

    pub fn reload_settings(&self) -> Result<GatewaySettings> {
        let mut current = self.settings.lock().map_err(|_| "设置暂不可用")?;
        let updated = GlobalConfig::load(&self.global_config)
            .map_err(|_| "配置文件格式或内容无效，原配置仍在使用")?;
        let effective = crate::model::ModelRuntime::prepare_config(updated.clone())
            .map_err(|_| "配置无法应用，原配置仍在使用")?;
        *current = updated;
        self.apply_model_config(&effective)
            .map_err(|error| format!("配置已读取，但{error}"))?;
        Ok(GatewaySettings::from_global(&current))
    }

    fn apply_model_config(&self, config: &GlobalConfig) -> Result<()> {
        // Use the same validated candidate for every child, rather than rereading a changing file.
        let _lifecycle = self.lifecycle.lock().map_err(|_| "工作区暂不可用")?;
        let ids = self
            .processes
            .lock()
            .map_err(|_| "工作区暂不可用")?
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let body = serde_json::to_vec(config)?;
        let mut failed = Vec::new();
        for id in ids {
            let result = (|| -> Result<()> {
                let route = self.process_route(&id)?;
                let head = me_transport::RequestHead {
                    method: "POST".into(),
                    url: "/api/settings/apply".into(),
                    headers: vec![
                        ("Authorization".into(), bearer_header_value(&route.token)),
                        ("Content-Type".into(), "application/json".into()),
                    ],
                    body_length: body.len(),
                };
                let response = route.transport.request(&self.proxy_client, &head, &body)?;
                if response.head.status != 200 {
                    return Err("configuration application failed".into());
                }
                Ok(())
            })();
            if result.is_err() {
                failed.push(id);
            }
        }
        if !failed.is_empty() {
            return Err(format!("有 {} 个工作区未能应用。请点击重新加载重试", failed.len()).into());
        }
        Ok(())
    }

    pub(crate) fn session_request(
        &self,
        caller: &str,
        workspace_id: &str,
        operation: crate::session::SessionOperation,
    ) -> Result<serde_json::Value> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("session parent stopped".into());
        }
        self.session_broker
            .execute(self, caller, workspace_id, operation)
    }

    fn session_host_request(
        &self,
        workspace_id: &str,
        request: crate::session_transport::HostRequest,
    ) -> Result<serde_json::Value> {
        crate::session_transport::request(
            &self.process_route(workspace_id)?,
            &self.proxy_client,
            crate::session_transport::HOST_PATH,
            &request,
        )
    }

    pub fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        let _lifecycle = self.lifecycle.lock();
        if let Ok(mut processes) = self.processes.lock() {
            let drained = processes
                .drain()
                .map(|(_, process)| process)
                .collect::<Vec<_>>();
            drop(processes);
            drop(drained);
        }
    }

    fn process_route(&self, id: &str) -> Result<ProcessRoute> {
        self.processes
            .lock()
            .map_err(|_| "gateway process registry is unavailable")?
            .get(id)
            .map(ManagedProcess::route)
            .ok_or_else(|| "工作区当前未运行".into())
    }

    fn new_workspace_id(&self, state: &GatewayState) -> Result<String> {
        loop {
            let id = format!("w-{}", crate::managed_protocol::random_hex_secret(16)?);
            if !state
                .external_workspaces
                .iter()
                .any(|record| record.id == id)
            {
                return Ok(id);
            }
        }
    }

    fn push_notice(&self, message: String) {
        let id = self.next_notice.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut notices) = self.notices.lock() {
            notices.push_back(GatewayNotice { id, message });
            while notices.len() > MAX_NOTICES {
                notices.pop_front();
            }
        }
    }
}

impl crate::session::SessionHost for Gateway {
    fn directory(&self) -> Result<Vec<crate::session::SessionInfo>> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("session parent stopped".into());
        }
        let routes = self
            .processes
            .lock()
            .map_err(|_| "gateway process registry is unavailable")?
            .iter()
            .map(|(id, process)| (id.clone(), process.route()))
            .collect::<Vec<_>>();
        let mut sessions = Vec::new();
        for (id, route) in routes {
            let value = crate::session_transport::request(
                &route,
                &self.proxy_client,
                crate::session_transport::HOST_PATH,
                &crate::session_transport::HostRequest::Directory,
            )?;
            let mut items: Vec<crate::session::SessionInfo> = serde_json::from_value(value)?;
            for item in &mut items {
                item.workspace_id = id.clone();
            }
            sessions.extend(items);
        }
        Ok(sessions)
    }

    fn submit(
        &self,
        target: &crate::session::SessionInfo,
        source: &str,
        request_id: &str,
        prompt: String,
    ) -> Result<crate::session::SubmissionReceipt> {
        Ok(serde_json::from_value(self.session_host_request(
            &target.workspace_id,
            crate::session_transport::HostRequest::Submit {
                target: target.clone(),
                source: source.to_owned(),
                request_id: request_id.to_owned(),
                prompt,
            },
        )?)?)
    }

    fn state(
        &self,
        target: &crate::session::SessionInfo,
        request_id: &str,
        receipt: &crate::session::SubmissionReceipt,
    ) -> Result<crate::session::AskState> {
        Ok(serde_json::from_value(self.session_host_request(
            &target.workspace_id,
            crate::session_transport::HostRequest::State {
                target: target.clone(),
                request_id: request_id.to_owned(),
                receipt: receipt.clone(),
            },
        )?)?)
    }

    fn history(
        &self,
        target: &crate::session::SessionInfo,
    ) -> Result<Vec<crate::session::HistoryTurn>> {
        Ok(serde_json::from_value(self.session_host_request(
            &target.workspace_id,
            crate::session_transport::HostRequest::History {
                target: target.clone(),
            },
        )?)?)
    }

    fn waiting(
        &self,
        source: &crate::session::SessionInfo,
        tool_call_id: crate::event::EventId,
    ) -> Result<bool> {
        Ok(serde_json::from_value(self.session_host_request(
            &source.workspace_id,
            crate::session_transport::HostRequest::Waiting {
                source: source.clone(),
                tool_call_id,
            },
        )?)?)
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn canonical_directory(path: &Path) -> Result<PathBuf> {
    let path = fs::canonicalize(path)?;
    if !path.is_dir() {
        return Err(format!("不是目录：{}", crate::host_path::public_host_path(&path)).into());
    }
    fs::read_dir(&path)?;
    Ok(path)
}

fn modified_at_ms(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

#[cfg(windows)]
fn host_directory_roots() -> Result<Vec<DirectoryEntry>> {
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(windows_drive_entries(mask))
}

#[cfg(not(windows))]
fn host_directory_roots() -> Result<Vec<DirectoryEntry>> {
    Ok(vec![DirectoryEntry {
        name: "/".to_owned(),
        path: "/".to_owned(),
        kind: "drive",
        modified_at_ms: None,
        size_bytes: None,
    }])
}

#[cfg(any(windows, test))]
fn windows_drive_entries(mask: u32) -> Vec<DirectoryEntry> {
    (0..26)
        .filter(|index| mask & (1 << index) != 0)
        .map(|index| {
            let letter = char::from(b'A' + index as u8);
            DirectoryEntry {
                name: format!("{letter}:"),
                path: format!("{letter}:\\"),
                kind: "drive",
                modified_at_ms: None,
                size_bytes: None,
            }
        })
        .collect()
}

fn workspace_name(path: &Path) -> String {
    path.file_name()
        .filter(|name| !name.is_empty())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::host_path::public_host_path(path))
}

fn validate_directory_name(name: &str) -> Result<()> {
    let mut components = Path::new(name).components();
    if name.is_empty()
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
    {
        return Err("新工作区名称必须是一个有效的目录名".into());
    }
    Ok(())
}

fn validate_proxy_request(path: &str, query: Option<&str>) -> Result<()> {
    validate_proxy_path(path)?;
    if query.is_some() && !is_ui_projection_path(path) {
        return Err("工作区接口不支持查询参数".into());
    }
    Ok(())
}

pub(crate) fn is_ui_projection_path(path: &str) -> bool {
    path.strip_prefix("ui-projections/")
        .and_then(|rest| rest.rsplit_once('/'))
        .is_some_and(|(agent, operation)| {
            !agent.is_empty()
                && agent
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                && matches!(operation, "state" | "range" | "hash")
        })
}

fn validate_proxy_path(path: &str) -> Result<()> {
    let valid_agent = |agent: &str| {
        !agent.is_empty()
            && agent
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    let deletion_blocker = path
        .strip_prefix("deletion-blocker/")
        .is_some_and(valid_agent);
    let session_terminal = path
        .strip_prefix("session-terminal/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(agent, action)| {
            valid_agent(agent) && matches!(action, "read" | "input" | "resize")
        });
    let file_post = matches!(
        path,
        "files/list"
            | "files/preview"
            | "files/mkdir"
            | "files/rename"
            | "files/jobs/prepare"
            | "files/jobs/confirm"
            | "files/jobs/status"
            | "files/jobs/cancel"
            | "files/uploads/create"
            | "files/paste-images/create"
            | "files/uploads/chunk"
            | "files/uploads/finish"
            | "files/uploads/cancel"
            | "files/downloads/create"
            | "files/downloads/status"
            | "files/downloads/cancel"
    );
    let file_download = parse_file_download_content_path(path).is_some();
    let remote_control = path.strip_prefix("remote-control/").is_some_and(|action| {
        matches!(
            action,
            "status"
                | "start"
                | "stop"
                | "keepalive"
                | "settings"
                | "frame"
                | "screenshot"
                | "input"
                | "release"
        )
    });
    if !matches!(path, "sync" | "snapshot" | "command")
        && !is_ui_projection_path(path)
        && crate::image_toolbox::parse_image_path(path).is_none()
        && !deletion_blocker
        && !session_terminal
        && !file_post
        && !file_download
        && !remote_control
    {
        return Err("不支持的工作区接口".into());
    }
    Ok(())
}

fn parse_file_download_content_path(path: &str) -> Option<&str> {
    let download_id = path
        .strip_prefix("files/downloads/")?
        .strip_suffix("/content")?;
    (!download_id.is_empty()
        && !download_id.contains('/')
        && download_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    .then_some(download_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_proxy_routes_accept_only_scoped_content_addresses() {
        for operation in ["preview", "original"] {
            let path = format!("images/main/{}/{operation}", "a".repeat(64));
            validate_proxy_request(&path, None).unwrap();
            assert!(validate_proxy_request(&path, Some("path=/private.png")).is_err());
            assert!(validate_proxy_path(&format!("{path}/extra")).is_err());
        }
        for path in [
            format!("images/../{}/preview", "a".repeat(64)),
            format!("images/main/{}/original", "A".repeat(64)),
            "images/main/source.png/preview".into(),
        ] {
            assert!(validate_proxy_path(&path).is_err(), "{path}");
        }
    }

    #[test]
    fn proxy_allowlist_exposes_only_formal_workspace_routes() {
        for path in [
            "sync",
            "snapshot",
            "command",
            "ui-projections/main/state",
            "ui-projections/main/range",
            "ui-projections/worker_1/hash",
            "deletion-blocker/main",
            "deletion-blocker/worker_1",
            "session-terminal/main/read",
            "session-terminal/main/input",
            "session-terminal/worker_1/resize",
            "remote-control/status",
            "remote-control/start",
            "remote-control/stop",
            "remote-control/keepalive",
            "remote-control/settings",
            "remote-control/frame",
            "remote-control/screenshot",
            "remote-control/input",
            "remote-control/release",
            "files/list",
            "files/preview",
            "files/mkdir",
            "files/rename",
            "files/jobs/prepare",
            "files/jobs/confirm",
            "files/jobs/status",
            "files/jobs/cancel",
            "files/uploads/create",
            "files/uploads/chunk",
            "files/uploads/finish",
            "files/uploads/cancel",
            "files/downloads/create",
            "files/downloads/status",
            "files/downloads/cancel",
            "files/downloads/download-ab12/content",
        ] {
            validate_proxy_path(path).unwrap();
        }
        for path in [
            "health",
            "managed/ready",
            "managed/shutdown",
            "terminal/main/session",
            "ui-projections/",
            "ui-projections/main",
            "ui-projections//state",
            "ui-projections/main/unknown",
            "ui-projections/main/range/extra",
            "ui-projections/main/range?start=0",
            "deletion-blocker/",
            "deletion-blocker/main/extra",
            "deletion-blocker/..",
            "session-terminal//read",
            "session-terminal/main",
            "session-terminal/main/close",
            "session-terminal/main/read/extra",
            "session-terminal/../read",
            "session-terminal/main/read?cursor=1",
            "sync?private=true",
            "remote-control/",
            "remote-control/unknown",
            "remote-control/frame/extra",
            "remote-control/frame?after=1",
            "files",
            "files/list/extra",
            "files/preview/extra",
            "files/preview?path=secret",
            "files/jobs/run",
            "files/downloads//content",
            "files/downloads/../content",
            "files/downloads/download-ab12/content?range=1",
            "files/uploads/chunk/extra",
        ] {
            assert!(validate_proxy_path(path).is_err(), "{path}");
        }
    }

    #[test]
    fn proxy_queries_are_limited_to_ui_projection_reads() {
        for (path, query) in [
            ("ui-projections/main/state", Some("revision=known")),
            (
                "ui-projections/main/range",
                Some("start=0&end=5&revision=known"),
            ),
            (
                "ui-projections/worker_1/hash",
                Some("start=0&end=5&revision=known"),
            ),
        ] {
            validate_proxy_request(path, query).unwrap();
        }

        for path in ["sync", "snapshot", "command", "session-terminal/main/read"] {
            assert!(
                validate_proxy_request(path, Some("unexpected=1")).is_err(),
                "{path}"
            );
        }
    }

    #[test]
    fn windows_drive_mask_maps_to_sorted_root_entries() {
        let roots = windows_drive_entries((1 << 2) | (1 << 3) | (1 << 25));
        assert_eq!(
            roots
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["C:", "D:", "Z:"]
        );
        assert_eq!(
            roots
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            [r"C:\", r"D:\", r"Z:\"]
        );
    }

    #[test]
    fn workspace_names_are_single_normal_path_components() {
        for name in ["project", "项目", "project-name_1"] {
            validate_directory_name(name).unwrap();
        }
        for name in ["", ".", "..", "nested/project", "/absolute"] {
            assert!(validate_directory_name(name).is_err(), "{name}");
        }
    }
}
