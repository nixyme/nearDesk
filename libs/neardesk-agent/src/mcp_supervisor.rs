//! Keep the client's stdio session alive when the desktop MCP process is replaced.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

const MAX_FRAME: u64 = 2 * 1024 * 1024;
const MAX_PENDING: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

enum Event {
    Frame(u64, Value),
    End(u64, String),
}

fn reader(input: impl Read + Send + 'static, generation: u64, tx: SyncSender<Event>) {
    thread::spawn(move || {
        let mut input = BufReader::new(input);
        loop {
            let mut bytes = Vec::new();
            let result = input.by_ref().take(MAX_FRAME + 1).read_until(b'\n', &mut bytes);
            let error = match result {
                Ok(0) => "stdio closed".to_owned(),
                Ok(_) if bytes.len() as u64 > MAX_FRAME => "MCP frame exceeds 2 MiB".to_owned(),
                Ok(_) if bytes.iter().all(u8::is_ascii_whitespace) => continue,
                Ok(_) => match serde_json::from_slice(&bytes) {
                    Ok(value) => {
                        if tx.send(Event::Frame(generation, value)).is_err() { return; }
                        continue;
                    }
                    Err(_) => "invalid JSON from MCP stdio".to_owned(),
                },
                Err(error) => error.to_string(),
            };
            let _ = tx.send(Event::End(generation, error));
            return;
        }
    });
}

struct Server {
    process: Child,
    input: SyncSender<Value>,
}

impl Server {
    fn start(program: &Path, args: &[OsString], generation: u64, events: &SyncSender<Event>) -> io::Result<Self> {
        let mut command = Command::new(program);
        command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        if let Some(parent) = program.parent() { command.current_dir(parent); }
        #[cfg(windows)] {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut process = command.spawn()?;
        let mut input = process.stdin.take().ok_or_else(|| io::Error::other("MCP stdin missing"))?;
        let output = process.stdout.take().ok_or_else(|| io::Error::other("MCP stdout missing"))?;
        let (tx, rx) = mpsc::sync_channel::<Value>(MAX_PENDING);
        let events_for_write = events.clone();
        thread::spawn(move || {
            for value in rx {
                if let Err(error) = writeln!(input, "{value}").and_then(|_| input.flush()) {
                    let _ = events_for_write.send(Event::End(generation, format!("MCP input: {error}")));
                    return;
                }
            }
        });
        reader(output, generation, events.clone());
        Ok(Self { process, input: tx })
    }

    fn send(&self, value: Value) -> io::Result<()> {
        self.input.try_send(value).map_err(|_| io::Error::other("MCP server input is unavailable or full"))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        match self.process.try_wait() {
            Ok(Some(_)) => return,
            Err(error) => eprintln!("NearDesk MCP: inspect child: {error}"),
            Ok(None) => (),
        }
        if let Err(error) = self.process.kill() { eprintln!("NearDesk MCP: stop child: {error}"); }
        if let Err(error) = self.process.wait() { eprintln!("NearDesk MCP: reap child: {error}"); }
    }
}

struct Pending { message: Value, sent: bool }
struct Bootstrap { id: Value, initialize: bool, deadline: Instant }

struct Supervisor<W> {
    output: W,
    server: Option<Server>,
    generation: u64,
    pending: BTreeMap<String, Pending>,
    queued: VecDeque<Value>,
    initialize: Option<(Value, Value)>,
    initialized: bool,
    subscriptions: BTreeMap<String, Value>,
    restore: VecDeque<Value>,
    bootstrap: Option<Bootstrap>,
    sequence: u64,
}

impl<W: Write> Supervisor<W> {
    fn new(output: W) -> Self {
        Self { output, server: None, generation: 0, pending: BTreeMap::new(), queued: VecDeque::new(),
            initialize: None, initialized: false, subscriptions: BTreeMap::new(), restore: VecDeque::new(),
            bootstrap: None, sequence: 0 }
    }

    fn emit(&mut self, value: &Value) -> io::Result<()> {
        writeln!(self.output, "{value}")?;
        self.output.flush()
    }

    fn error(&mut self, id: &Value, message: &str, sent: bool) -> io::Result<()> {
        self.emit(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,"message":message,
            "data":{"stage":"mcp_server_process","state":if sent {"completion_unknown"} else {"not_executed"},
            "automatic_action_retry":false,"recovery":"The next request starts a fresh server. Query the original remote task before repeating an interrupted action."}}}))
    }

    fn disconnected(&mut self, reason: &str) -> io::Result<()> {
        self.server.take();
        self.bootstrap = None;
        self.restore.clear();
        self.queued.clear();
        let pending = std::mem::take(&mut self.pending);
        for request in pending.values() { self.error(&request.message["id"], reason, request.sent)?; }
        eprintln!("NearDesk MCP: {reason}; waiting for the next request");
        Ok(())
    }

    fn send(&mut self, value: Value) -> io::Result<()> {
        if value.get("method").is_some() {
            if let Some(id) = value.get("id") {
                if let Some(request) = self.pending.get_mut(&id.to_string()) { request.sent = true; }
            }
        }
        self.server.as_ref().ok_or_else(|| io::Error::other("MCP server is unavailable"))?.send(value)
    }

    fn restore_next(&mut self) -> io::Result<()> {
        if let Some(mut message) = self.restore.pop_front() {
            self.sequence += 1;
            let id = json!(format!("neardesk-recovery-{}-{}-{}", std::process::id(), self.generation, self.sequence));
            if self.pending.contains_key(&id.to_string()) { return Err(io::Error::other("recovery request ID collision")); }
            message["id"] = id.clone();
            self.bootstrap = Some(Bootstrap { id, initialize: message["method"] == "initialize", deadline: Instant::now() + HANDSHAKE_TIMEOUT });
            self.send(message)
        } else {
            self.bootstrap = None;
            while let Some(message) = self.queued.pop_front() { self.send(message)?; }
            Ok(())
        }
    }

    fn start(&mut self, program: &Path, args: &[OsString], events: &SyncSender<Event>) -> io::Result<()> {
        self.generation += 1;
        self.server = Some(Server::start(program, args, self.generation, events)?);
        if let Some((initialize, _)) = &self.initialize {
            self.restore.push_back(initialize.clone());
            self.restore.extend(self.subscriptions.values().cloned());
        }
        self.restore_next()
    }

    fn input(&mut self, message: Value, program: &Path, args: &[OsString], events: &SyncSender<Event>) -> io::Result<()> {
        if message["method"] == "notifications/cancelled" {
            if let Some(id) = message["params"].get("requestId") {
                self.pending.remove(&id.to_string());
                self.queued.retain(|queued| queued.get("id") != Some(id));
            }
        }
        if message["method"] == "initialize" && self.initialize.is_some() {
            if !self.pending.is_empty() { return self.error(&message["id"], "Cannot reinitialize with requests in flight", false); }
            self.server.take();
            self.initialize = None;
            self.initialized = false;
            self.subscriptions.clear();
            self.restore.clear();
            self.bootstrap = None;
            self.queued.clear();
        }
        let request = message.get("method").is_some() && message.get("id").is_some();
        if request {
            let id = &message["id"];
            if self.pending.contains_key(&id.to_string()) || self.bootstrap.as_ref().is_some_and(|b| &b.id == id) {
                return self.emit(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Duplicate in-flight request ID"}}));
            }
            if self.pending.len() >= MAX_PENDING {
                return self.error(id, "MCP supervisor request queue is full", false);
            }
            self.pending.insert(id.to_string(), Pending { message: message.clone(), sent: false });
        }
        if message["method"] == "notifications/initialized" { self.initialized = true; }
        if self.server.is_none() || self.bootstrap.is_some() {
            if self.queued.len() >= MAX_PENDING {
                return self.disconnected("MCP recovery queue is full");
            }
            self.queued.push_back(message);
            if self.server.is_none() {
                if let Err(error) = self.start(program, args, events) { self.disconnected(&format!("Cannot start MCP server: {error}"))?; }
            }
        } else if let Err(error) = self.send(message) { self.disconnected(&error.to_string())?; }
        Ok(())
    }

    fn response(&mut self, message: Value) -> io::Result<()> {
        if let Some(bootstrap) = &self.bootstrap {
            if message.get("id") == Some(&bootstrap.id) && message.get("method").is_none() {
                let initialized = bootstrap.initialize;
                if message.get("error").is_some() || !message["result"].is_object() {
                    return self.disconnected("MCP session restoration failed; reinitialize the client");
                }
                if initialized {
                    let previous = &self.initialize.as_ref().ok_or_else(|| io::Error::other("missing initialize snapshot"))?.1;
                    if message["result"]["protocolVersion"] != previous["protocolVersion"] || message["result"]["capabilities"] != previous["capabilities"] {
                        return self.disconnected("MCP protocol or capabilities changed; reinitialize the client");
                    }
                    if self.initialized {
                        if let Err(error) = self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"})) { return self.disconnected(&error.to_string()); }
                    }
                }
                if let Err(error) = self.restore_next() { self.disconnected(&error.to_string())?; }
                return Ok(());
            }
        }
        if message.get("method").is_none() {
            if let Some(id) = message.get("id") {
                if let Some(request) = self.pending.remove(&id.to_string()) {
                    if message.get("error").is_none() {
                        match request.message["method"].as_str() {
                            Some("initialize") => self.initialize = Some((request.message, message["result"].clone())),
                            Some("resources/subscribe") => {
                                if let Some(uri) = request.message["params"]["uri"].as_str() { self.subscriptions.insert(uri.to_owned(), request.message); }
                            }
                            Some("resources/unsubscribe") => {
                                if let Some(uri) = request.message["params"]["uri"].as_str() { self.subscriptions.remove(uri); }
                            }
                            _ => (),
                        }
                    }
                }
            }
        }
        self.emit(&message)
    }

    fn run(mut self, program: &Path, args: &[OsString], events: &SyncSender<Event>, rx: Receiver<Event>) -> io::Result<()> {
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::Frame(0, message)) => self.input(message, program, args, events)?,
                Ok(Event::End(0, reason)) => { if reason != "stdio closed" { eprintln!("NearDesk MCP client: {reason}"); } return Ok(()); }
                Ok(Event::Frame(generation, message)) if generation == self.generation && self.server.is_some() => self.response(message)?,
                Ok(Event::End(generation, reason)) if generation == self.generation && self.server.is_some() => self.disconnected(&reason)?,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                _ => (),
            }
            if self.bootstrap.as_ref().is_some_and(|b| Instant::now() >= b.deadline) { self.disconnected("MCP session restoration timed out")?; }
        }
    }
}

pub fn run(program: &Path, args: &[OsString]) -> io::Result<()> {
    if !program.is_absolute() { return Err(io::Error::other("MCP server program must be an absolute path")); }
    let (events, rx) = mpsc::sync_channel(MAX_PENDING);
    reader(io::stdin(), 0, events.clone());
    Supervisor::new(io::stdout()).run(program, args, &events, rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_distinguishes_dispatched_and_queued_requests_without_replay() {
        let mut state = Supervisor::new(Vec::new());
        for (id, sent) in [(1, true), (2, false)] {
            state.pending.insert(id.to_string(), Pending { message: json!({"id":id,"method":"tools/call"}), sent });
        }
        state.disconnected("fixture exit").unwrap();
        let replies: Vec<Value> = String::from_utf8(state.output.clone()).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(replies[0]["error"]["data"]["state"], "completion_unknown");
        assert_eq!(replies[1]["error"]["data"]["state"], "not_executed");
        assert_eq!(replies[0]["error"]["data"]["automatic_action_retry"], false);
        assert!(state.pending.is_empty());
        assert!(state.queued.is_empty());
    }

    #[test]
    fn only_successful_read_subscriptions_are_retained() {
        let mut state = Supervisor::new(Vec::new());
        for (id, method, result) in [(1,"resources/subscribe",json!({"result":{}})), (2,"tools/call",json!({"result":{}})), (3,"resources/unsubscribe",json!({"error":{"code":-1}}))] {
            state.pending.insert(id.to_string(), Pending { message: json!({"id":id,"method":method,"params":{"uri":"neardesk://inbox"}}), sent: true });
            let mut response = result; response["id"] = json!(id); state.response(response).unwrap();
        }
        assert_eq!(state.subscriptions.len(), 1);
        assert!(state.pending.is_empty());
    }
}
