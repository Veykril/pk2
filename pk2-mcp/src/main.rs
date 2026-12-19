mod config;
mod tools;

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use pk2_ops::{Inspect, Modify, OperationError, Output, Session, StaleArchive, Text, Transfer};
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData, ServerHandler, ServiceExt, schemars};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Config;

#[derive(Default, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct Page {
    /// Number of matching records to skip. Use next_skip from the previous page.
    #[serde(default)]
    skip: usize,
    /// Records to return (default 100, maximum 500). Results also have a 64 KiB budget.
    limit: Option<usize>,
}

enum Action {
    Open { name: String, path: PathBuf },
    Archives,
    Close(String),
    Save(String),
    Discard(String),
    Diff(String),
    Inspect(String, Inspect),
    Text(String, Text),
    Modify(String, Modify),
    Extract(String, Transfer),
}

struct Entry {
    path: PathBuf,
    session: Mutex<Session>,
}

struct State {
    config: Config,
    archives: Mutex<BTreeMap<String, Arc<Entry>>>,
}

impl State {
    fn with_session(&self, name: &str, run: impl FnOnce(&mut Session) -> Result<()>) -> Result<()> {
        let entry = self.archives.lock().unwrap().get(name).cloned().context("unknown archive")?;
        let mut session = entry.session.lock().map_err(|_| anyhow::anyhow!("session failed"))?;
        run(&mut session)
    }

    fn execute(&self, action: Action, out: &mut Output) -> Result<()> {
        match action {
            Action::Open { name, path } => {
                ensure!(
                    !name.trim().is_empty() && name.len() <= 128,
                    "expected a name of 1–128 bytes"
                );
                let path = self.config.archive(&path)?;
                let session = Session::open(&path, self.config.key.clone())?;
                let mut archives = self.archives.lock().unwrap();
                ensure!(!archives.contains_key(&name), "name already in use");
                ensure!(!archives.values().any(|entry| entry.path == path), "archive already open");
                out.emit(|| json!({"name":name,"path":path,"dirty":false}), "")?;
                archives.insert(name, Arc::new(Entry { path, session: Mutex::new(session) }));
                Ok(())
            }
            Action::Archives => {
                let entries = self.archives.lock().unwrap().clone();
                for (name, entry) in entries {
                    if out.full() {
                        break;
                    }
                    let dirty = entry
                        .session
                        .lock()
                        .map_err(|_| anyhow::anyhow!("session failed"))?
                        .dirty();
                    out.emit(|| json!({"name":name,"path":entry.path,"dirty":dirty}), "")?;
                }
                Ok(())
            }
            Action::Close(name) => {
                let mut archives = self.archives.lock().unwrap();
                let entry = archives.get_mut(&name).context("unknown archive")?;
                let entry = Arc::get_mut(entry).context("archive is busy")?;
                let session =
                    entry.session.get_mut().map_err(|_| anyhow::anyhow!("session failed"))?;
                ensure!(!session.dirty(), "save or discard pending changes before closing");
                archives.remove(&name);
                out.emit(|| json!({"closed":name}), "")
            }
            Action::Save(name) => {
                self.config.writable()?;
                self.with_session(&name, Session::save)?;
                out.emit(|| json!({"saved":name}), "")
            }
            Action::Discard(name) => {
                self.with_session(&name, Session::discard)?;
                out.emit(|| json!({"discarded":name}), "")
            }
            Action::Diff(name) => self.with_session(&name, |session| session.diff(out)),
            Action::Inspect(name, op) => self.with_session(&name, |session| {
                let view = session.view()?;
                op.run(&view.archive, out, view.encrypted, view.size)
            }),
            Action::Text(name, op) => {
                self.with_session(&name, |session| op.run(&session.view()?.archive, out))
            }
            Action::Modify(name, mut op) => {
                self.config.writable()?;
                if let Modify::Import { source, .. } = &mut op {
                    *source = self.config.import(source)?;
                }
                self.with_session(&name, |session| session.modify(op, out))
            }
            Action::Extract(name, mut op) => {
                self.config.writable()?;
                let Transfer::Extract { to, .. } = &mut op else {
                    anyhow::bail!("expected extraction");
                };
                *to = self.config.destination(to)?;
                self.with_session(&name, |session| op.run(&session.view()?.archive, out, ""))
            }
        }
    }

    fn response(&self, action: Action, Page { skip, limit }: Page) -> Result<ContentBlock> {
        #[derive(Serialize)]
        struct Reply {
            #[serde(flatten)]
            response: pk2_ops::Response,
            #[serde(skip_serializing_if = "Option::is_none")]
            next_skip: Option<usize>,
        }
        let query = matches!(
            action,
            Action::Archives | Action::Diff(_) | Action::Inspect(..) | Action::Text(..)
        );
        let limit = limit.unwrap_or(100).min(500);
        ensure!(limit > 0, "limit must be positive");
        let mut out = Output::page(skip, limit, 64 * 1024 - 48);
        self.execute(action, &mut out)?;
        let response = out.response();
        let next_skip = (query && response.truncated).then(|| skip + response.records.len());
        Ok(ContentBlock::text(serde_json::to_string(&Reply { response, next_skip })?))
    }
}

fn failure(error: anyhow::Error) -> CallToolResult {
    let code = if error.is::<StaleArchive>() {
        "stale_archive"
    } else if let Some(operation) = error.downcast_ref::<OperationError>() {
        match operation {
            OperationError::AmbiguousEdit => "ambiguous_edit",
            OperationError::Encoding => "encoding",
        }
    } else if pk2_ops::is_not_found(&error) {
        "not_found"
    } else if let Some(io) = error.downcast_ref::<io::Error>() {
        if io.kind() == io::ErrorKind::PermissionDenied { "permission_denied" } else { "io" }
    } else {
        "operation"
    };
    let mut message = format!("{error:#}");
    message.truncate(message.floor_char_boundary(8192));
    CallToolResult::error(vec![ContentBlock::text(
        json!({"code":code,"error":message}).to_string(),
    )])
}

#[derive(Clone)]
struct Server(Arc<State>);

impl Server {
    async fn call(&self, action: Action, page: Page) -> Result<CallToolResult, ErrorData> {
        let state = self.0.clone();
        let result = tokio::task::spawn_blocking(move || state.response(action, page))
            .await
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        Ok(match result {
            Ok(content) => CallToolResult::success(vec![content]),
            Err(error) => failure(error),
        })
    }
}

#[rmcp::tool_handler]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Open a named PK2 archive first. Archive paths start with /. Changes stay in a private working copy until pk2_save. Use pk2_diff to review or pk2_discard to revert. Host transfers require a configured transfer root.",
        )
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let server = Server(Arc::new(State { config: Config::parse(), archives: Mutex::default() }));
    server.serve(rmcp::transport::stdio()).await?.waiting().await?;
    Ok(())
}
