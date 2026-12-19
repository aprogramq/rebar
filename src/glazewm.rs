use std::{future::pending, time::Duration};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value;
use tokio::{
    sync::mpsc::UnboundedReceiver,
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use uuid::Uuid;

const IPC_URL: &str = "ws://127.0.0.1:6123";
const SUBSCRIBE: &str = "sub --events all";
const QUERY: &str = "query workspaces";
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const UPDATE_DELAY: Duration = Duration::from_millis(40);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: Uuid,
    pub name: String,
    pub display_name: Option<String>,
    pub has_focus: bool,
    pub is_displayed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceState {
    Disconnected,
    Connected(Vec<Workspace>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerMessage {
    message_type: String,
    client_message: Option<String>,
    success: Option<bool>,
    error: Option<String>,
    data: Option<Value>,
}

#[derive(Deserialize)]
struct WorkspaceResponse {
    workspaces: Vec<Workspace>,
}

pub async fn run(mut commands: UnboundedReceiver<Uuid>, publish: impl Fn(WorkspaceState) -> bool) {
    loop {
        match session(&mut commands, &publish).await {
            Ok(()) => return,
            Err(error) => eprintln!("GlazeWM IPC: {error:#}"),
        }

        if !publish(WorkspaceState::Disconnected) {
            return;
        }

        let reconnect_at = Instant::now() + RECONNECT_DELAY;

        loop {
            tokio::select! {
                _ = sleep_until(reconnect_at) => break,
                command = commands.recv() => {
                    if command.is_none() {
                        return;
                    }
                }
            }
        }
    }
}

async fn session(
    commands: &mut UnboundedReceiver<Uuid>,
    publish: &impl Fn(WorkspaceState) -> bool,
) -> Result<()> {
    let (mut socket, _) = tokio::select! {
        result = timeout(REQUEST_TIMEOUT, connect_async(IPC_URL)) => {
            result.context("Connection timed out")??
        }
        command = commands.recv() => {
            if command.is_none() {
                return Ok(());
            }
            bail!("GlazeWM is disconnected");
        }
    };

    socket.send(Message::Text(SUBSCRIBE.into())).await?;

    let mut last_workspaces: Option<Vec<Workspace>> = None;
    let mut next_query = Some(Instant::now());
    let mut query_pending = None;
    let mut subscription_deadline = Some(Instant::now() + REQUEST_TIMEOUT);

    loop {
        let query_deadline = query_pending.or(next_query);

        tokio::select! {
            command = commands.recv() => {
                let Some(workspace_id) = command else {
                    return Ok(());
                };

                let Some(workspace) = last_workspaces.as_ref()
                    .and_then(|workspaces| workspaces.iter().find(|workspace| workspace.id == workspace_id))
                else {
                    continue;
                };

                // The workspace command also redraws the previously displayed workspace.
                // GlazeWM's whitespace-delimited IPC requires a redraw fallback for names with spaces.
                let needs_redraw = workspace.name.chars().any(char::is_whitespace);
                let command = if needs_redraw {
                    format!("command focus --container-id {workspace_id}")
                } else {
                    format!("command focus --workspace={}", workspace.name)
                };
                socket.send(Message::Text(command.into())).await?;
                if needs_redraw {
                    socket.send(Message::Text("command wm-redraw".into())).await?;
                }
            }
            message = socket.next() => {
                let message = message.context("Connection closed")??;
                let Message::Text(text) = message else {
                    if let Message::Close(_) = message {
                        bail!("Connection closed");
                    }
                    continue;
                };

                let message: ServerMessage = serde_json::from_str(&text)
                    .context("Invalid GlazeWM response")?;

                match message.message_type.as_str() {
                    "client_response" => {
                        match message.client_message.as_deref() {
                            Some(SUBSCRIBE) => {
                                ensure_success(&message)?;
                                subscription_deadline = None;
                            }
                            Some(QUERY) => {
                                ensure_success(&message)?;
                                query_pending = None;

                                let response: WorkspaceResponse = serde_json::from_value(
                                    message.data.context("Missing workspace data")?,
                                )?;
                                let mut workspaces = response.workspaces;
                                workspaces.sort_by(compare_workspaces);
                                if last_workspaces.as_ref() != Some(&workspaces) {
                                    if !publish(WorkspaceState::Connected(workspaces.clone())) {
                                        return Ok(());
                                    }
                                    last_workspaces = Some(workspaces);
                                }
                            }
                            Some(command) if command.starts_with("command ") => {
                                if let Err(error) = ensure_success(&message) {
                                    eprintln!("GlazeWM command: {error:#}");
                                }
                                next_query.get_or_insert(Instant::now() + UPDATE_DELAY);
                            }
                            _ => {}
                        }
                    }
                    "event_subscription" => {
                        let event = message.data.as_ref()
                            .and_then(|data| data.get("eventType"))
                            .and_then(Value::as_str);

                        if event == Some("application_exiting") {
                            bail!("GlazeWM is exiting");
                        }

                        if matches!(event, Some(
                            "focus_changed" | "focused_container_moved" |
                            "workspace_activated" | "workspace_deactivated" |
                            "workspace_updated" | "monitor_added" | "monitor_removed" |
                            "monitor_updated" | "user_config_changed"
                        )) {
                            next_query.get_or_insert(Instant::now() + UPDATE_DELAY);
                        }
                    }
                    _ => {}
                }
            }
            _ = wait_until(query_deadline) => {
                if query_pending.is_some() {
                    bail!("Workspace query timed out");
                }

                socket.send(Message::Text(QUERY.into())).await?;
                next_query = None;
                query_pending = Some(Instant::now() + REQUEST_TIMEOUT);
            }
            _ = wait_until(subscription_deadline) => {
                bail!("Subscription timed out");
            }
        }
    }
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}

fn ensure_success(message: &ServerMessage) -> Result<()> {
    if message.success != Some(true) {
        bail!(
            "{}",
            message.error.as_deref().unwrap_or("GlazeWM request failed")
        );
    }
    Ok(())
}

fn compare_workspaces(a: &Workspace, b: &Workspace) -> std::cmp::Ordering {
    match (a.name.parse::<u64>(), b.name.parse::<u64>()) {
        (Ok(a_number), Ok(b_number)) => a_number.cmp(&b_number).then(a.name.cmp(&b.name)),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => a.name.cmp(&b.name),
    }
}
