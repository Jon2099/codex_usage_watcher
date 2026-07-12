use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, tick, unbounded};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::domain::{ConnectionState, QuotaState, RateLimitSnapshot};

const ACTIVE_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const SESSION_CHANGE_DEBOUNCE: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub enum ClientCommand {
    Refresh,
    Shutdown,
}

pub struct ClientHandle {
    pub updates: Receiver<QuotaState>,
    commands: Sender<ClientCommand>,
}

impl ClientHandle {
    pub fn refresh(&self) {
        let _ = self.commands.send(ClientCommand::Refresh);
    }

    pub fn shutdown(&self) {
        let _ = self.commands.send(ClientCommand::Shutdown);
    }

    pub fn command_sender(&self) -> Sender<ClientCommand> {
        self.commands.clone()
    }
}

pub fn spawn_client() -> ClientHandle {
    let (update_tx, update_rx) = unbounded();
    let (command_tx, command_rx) = unbounded();
    let session_changes = spawn_session_change_monitor();
    thread::Builder::new()
        .name("codex-rate-limits".into())
        .spawn(move || run_supervisor(update_tx, command_rx, session_changes))
        .expect("failed to start Codex listener thread");
    ClientHandle {
        updates: update_rx,
        commands: command_tx,
    }
}

fn run_supervisor(
    updates: Sender<QuotaState>,
    commands: Receiver<ClientCommand>,
    session_changes: Receiver<()>,
) {
    let mut retry = Duration::from_secs(1);
    let mut state = QuotaState::default();
    loop {
        state.connection = ConnectionState::Connecting;
        let _ = updates.send(state.clone());
        match run_connection(&updates, &commands, &session_changes, &mut state) {
            Ok(()) => return,
            Err(error) => {
                warn!(%error, "Codex app-server disconnected");
                state.connection = ConnectionState::Offline(error.to_string());
                let _ = updates.send(state.clone());
                if matches!(commands.recv_timeout(retry), Ok(ClientCommand::Shutdown)) {
                    return;
                }
                retry = (retry * 2).min(Duration::from_secs(30));
            }
        }
    }
}

fn run_connection(
    updates: &Sender<QuotaState>,
    commands: &Receiver<ClientCommand>,
    session_changes: &Receiver<()>,
    state: &mut QuotaState,
) -> Result<()> {
    let mut child = spawn_app_server()?;
    let mut stdin = child.stdin.take().context("app-server stdin unavailable")?;
    let stdout = child
        .stdout
        .take()
        .context("app-server stdout unavailable")?;
    let mut stderr = child.stderr.take();
    let mut reader = BufReader::new(stdout);

    send(
        &mut stdin,
        json!({
            "method": "initialize",
            "id": 1,
            "params": {
                "clientInfo": {
                    "name": "usage_listener",
                    "title": "Codex Usage Listener",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }),
    )?;
    if let Err(error) = wait_for_response(&mut reader, 1) {
        let mut details = String::new();
        if let Some(stderr) = stderr.as_mut() {
            let _ = stderr.read_to_string(&mut details);
        }
        return if details.trim().is_empty() {
            Err(error)
        } else {
            Err(anyhow!("{error}; app-server stderr: {}", details.trim()))
        };
    }
    if let Some(stderr) = stderr.take() {
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                debug!(%line, "app-server stderr");
            }
        });
    }
    send(&mut stdin, json!({ "method": "initialized", "params": {} }))?;
    request_limits(&mut stdin, 2)?;

    let (line_tx, line_rx) = unbounded();
    thread::spawn(move || {
        for line in reader.lines() {
            match line {
                Ok(line) if !line.trim().is_empty() => {
                    if line_tx.send(line).is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });

    let periodic_refresh = tick(ACTIVE_REFRESH_INTERVAL);
    let inactive_session_changes = crossbeam_channel::never();
    let mut session_watcher_connected = true;
    let mut next_request_id = 3_u64;
    let mut refresh_in_flight = Some(2_u64);
    let mut refresh_pending = false;
    loop {
        crossbeam_channel::select! {
            recv(commands) -> command => match command {
                Ok(ClientCommand::Refresh) => {
                    schedule_refresh(
                        &mut stdin,
                        &mut next_request_id,
                        &mut refresh_in_flight,
                        &mut refresh_pending,
                    )?;
                }
                Ok(ClientCommand::Shutdown) | Err(_) => {
                    let _ = child.kill();
                    return Ok(());
                }
            },
            recv(line_rx) -> line => {
                let line = line.map_err(|_| anyhow!("app-server stdout closed"))?;
                let message: Value = serde_json::from_str(&line).context("invalid app-server JSON")?;
                debug!(%line, "app-server message");
                if message.get("id").and_then(Value::as_u64) == refresh_in_flight {
                    refresh_in_flight = None;
                    if let Some(error) = message.get("error") {
                        warn!(%error, "Codex rate-limit read failed");
                    }
                }
                if apply_message(state, &message)? {
                    state.connection = ConnectionState::Live;
                    state.updated_at = Some(Utc::now());
                    let _ = updates.send(state.clone());
                }
                if refresh_in_flight.is_none() && refresh_pending {
                    refresh_pending = false;
                    schedule_refresh(
                        &mut stdin,
                        &mut next_request_id,
                        &mut refresh_in_flight,
                        &mut refresh_pending,
                    )?;
                }
            },
            recv(periodic_refresh) -> _ => {
                schedule_refresh(
                    &mut stdin,
                    &mut next_request_id,
                    &mut refresh_in_flight,
                    &mut refresh_pending,
                )?;
            },
            recv(if session_watcher_connected { session_changes } else { &inactive_session_changes }) -> change => {
                match change {
                    Ok(()) => {
                        debug!("Codex session changed; refreshing rate limits");
                        schedule_refresh(
                            &mut stdin,
                            &mut next_request_id,
                            &mut refresh_in_flight,
                            &mut refresh_pending,
                        )?;
                    }
                    Err(_) => {
                        session_watcher_connected = false;
                        warn!("Codex session watcher stopped; periodic refresh remains active");
                    }
                }
            }
        }
    }
}

fn schedule_refresh(
    stdin: &mut ChildStdin,
    next_request_id: &mut u64,
    refresh_in_flight: &mut Option<u64>,
    refresh_pending: &mut bool,
) -> Result<()> {
    if refresh_in_flight.is_some() {
        *refresh_pending = true;
        return Ok(());
    }

    let id = *next_request_id;
    *next_request_id += 1;
    request_limits(stdin, id)?;
    *refresh_in_flight = Some(id);
    Ok(())
}

fn spawn_session_change_monitor() -> Receiver<()> {
    let (change_tx, change_rx) = bounded(1);
    thread::Builder::new()
        .name("codex-session-watch".into())
        .spawn(move || {
            let root = codex_home();
            let (raw_tx, raw_rx) = unbounded();
            let mut watcher =
                match notify::recommended_watcher(move |result: notify::Result<Event>| match result
                {
                    Ok(event) if is_relevant_session_event(&event) => {
                        let _ = raw_tx.send(());
                    }
                    Ok(_) => {}
                    Err(error) => warn!(%error, "Codex session watcher error"),
                }) {
                    Ok(watcher) => watcher,
                    Err(error) => {
                        warn!(%error, "failed to create Codex session watcher");
                        return;
                    }
                };

            if let Err(error) = watcher.watch(&root, RecursiveMode::Recursive) {
                warn!(%error, path = %root.display(), "failed to watch Codex home");
                return;
            }
            debug!(path = %root.display(), "watching Codex session logs");

            while raw_rx.recv().is_ok() {
                loop {
                    match raw_rx.recv_timeout(SESSION_CHANGE_DEBOUNCE) {
                        Ok(()) => continue,
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                let _ = change_tx.try_send(());
            }
        })
        .expect("failed to start Codex session watcher thread");
    change_rx
}

fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|home| PathBuf::from(home).join(".codex"))
        })
        .unwrap_or_else(|| PathBuf::from(".codex"))
}

fn is_relevant_session_event(event: &Event) -> bool {
    matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_))
        && event.paths.iter().any(|path| is_codex_session_log(path))
}

fn is_codex_session_log(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonl"))
        && path.components().any(|component| {
            let component = component.as_os_str();
            component.eq_ignore_ascii_case("sessions")
                || component.eq_ignore_ascii_case("archived_sessions")
        })
}

fn spawn_app_server() -> Result<Child> {
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("cmd.exe");
        command
            .args(["/D", "/C", "call"])
            .arg(windows_codex_launcher())
            .args([
                "-c",
                "service_tier=\"flex\"",
                "app-server",
                "--listen",
                "stdio://",
            ]);
        command
    };

    #[cfg(not(windows))]
    let mut command = {
        let mut command = Command::new("codex");
        command.args([
            "-c",
            "service_tier=\"flex\"",
            "app-server",
            "--listen",
            "stdio://",
        ]);
        command
    };

    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags_no_window();
    command
        .spawn()
        .context("failed to start `codex app-server`; ensure Codex CLI is installed")
}

#[cfg(windows)]
fn windows_codex_launcher() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("CODEX_CLI_PATH").filter(|path| !path.is_empty()) {
        return path.into();
    }

    let mut candidates = Vec::new();
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        candidates.push(
            std::path::PathBuf::from(program_files)
                .join("nodejs")
                .join("codex.cmd"),
        );
    }
    if let Some(app_data) = std::env::var_os("APPDATA") {
        candidates.push(
            std::path::PathBuf::from(app_data)
                .join("npm")
                .join("codex.cmd"),
        );
    }

    candidates
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or_else(|| "codex".into())
}

#[cfg(windows)]
trait CommandExtNoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl CommandExtNoWindow for Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(0x0800_0000)
    }
}

#[cfg(not(windows))]
trait CommandExtNoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

#[cfg(not(windows))]
impl CommandExtNoWindow for Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        self
    }
}

fn send(stdin: &mut ChildStdin, message: Value) -> Result<()> {
    serde_json::to_writer(&mut *stdin, &message)?;
    stdin.write_all(b"\n")?;
    stdin.flush()?;
    Ok(())
}

fn request_limits(stdin: &mut ChildStdin, id: u64) -> Result<()> {
    send(
        stdin,
        json!({ "method": "account/rateLimits/read", "id": id, "params": null }),
    )
}

fn wait_for_response(reader: &mut BufReader<impl std::io::Read>, id: u64) -> Result<Value> {
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(anyhow!("app-server exited during initialization"));
        }
        let value: Value = serde_json::from_str(&line)?;
        if value.get("id").and_then(Value::as_u64) == Some(id) {
            if let Some(error) = value.get("error") {
                return Err(anyhow!("app-server initialization failed: {error}"));
            }
            return Ok(value);
        }
    }
}

fn apply_message(state: &mut QuotaState, message: &Value) -> Result<bool> {
    let rate_limits =
        if message.get("method").and_then(Value::as_str) == Some("account/rateLimits/updated") {
            message.pointer("/params/rateLimits")
        } else {
            message.pointer("/result/rateLimits")
        };
    let Some(rate_limits) = rate_limits else {
        return Ok(false);
    };
    let snapshot: RateLimitSnapshot = serde_json::from_value(rate_limits.clone())?;
    if state.updated_at.is_some() {
        state.snapshot.merge_sparse(snapshot);
    } else {
        state.snapshot = snapshot;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_snapshot_response() {
        let mut state = QuotaState::default();
        let message = json!({"id": 2, "result": {"rateLimits": {
            "primary": {"usedPercent": 12.0, "windowDurationMins": 300, "resetsAt": 1730947200},
            "secondary": {"usedPercent": 34.0, "windowDurationMins": 10080, "resetsAt": 1731547200}
        }}});
        assert!(apply_message(&mut state, &message).unwrap());
        assert_eq!(state.snapshot.primary.unwrap().remaining_percent(), 88.0);
    }

    #[test]
    fn recognizes_codex_session_logs_only() {
        assert!(is_codex_session_log(Path::new(
            r"C:\Users\me\.codex\sessions\2026\07\11\rollout.jsonl"
        )));
        assert!(is_codex_session_log(Path::new(
            r"C:\Users\me\.codex\archived_sessions\rollout.jsonl"
        )));
        assert!(!is_codex_session_log(Path::new(
            r"C:\Users\me\.codex\logs\codex.log"
        )));
    }
}
