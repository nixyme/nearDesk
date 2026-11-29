//! Concurrent stdio dispatch; long calls must not block another host's diagnostics.
use crate::protocol::{self, Revision};
use nearlink_fleet::agent::Agent;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, BufRead, Read, Write},
    sync::{Arc, Condvar, Mutex},
};

pub(crate) const CONCURRENCY: usize = 16;
const MAX_INPUT: u64 = 1024 * 1024;

pub fn serve(agent: Agent, input: impl BufRead, output: impl Write + Send) -> io::Result<()> {
    serve_with_client(agent, None, input, output)
}

pub fn serve_with_client(
    agent: Agent,
    client: Option<Arc<dyn crate::ClientTools>>,
    input: impl BufRead,
    output: impl Write + Send,
) -> io::Result<()> {
    serve_surface(crate::surface::Surface::new(agent, client), input, output)
}

pub fn serve_with_client_events(
    agent: impl Into<Arc<Agent>>,
    client: Arc<dyn crate::ClientTools>,
    events: Arc<dyn crate::InboxSource>,
    input: impl BufRead,
    output: impl Write + Send,
) -> io::Result<()> {
    serve_surface(
        crate::surface::Surface::new(agent, Some(client)).with_events(events),
        input,
        output,
    )
}

struct Queued {
    message: Value,
    revision: Revision,
    key: String,
    token: Arc<()>,
}

impl Queued {
    fn current(&self, pending: &BTreeMap<String, Arc<()>>) -> bool {
        pending
            .get(&self.key)
            .is_some_and(|token| Arc::ptr_eq(token, &self.token))
    }
}

#[derive(Default)]
struct DispatchState {
    waiting: VecDeque<Queued>,
    pending: BTreeMap<String, Arc<()>>,
    closed: bool,
}

#[derive(Default)]
struct DispatchQueue {
    state: Mutex<DispatchState>,
    ready: Condvar,
}

impl DispatchQueue {
    fn contains(&self, key: &str) -> bool {
        self.state.lock().unwrap().pending.contains_key(key)
    }

    fn enqueue(&self, job: Queued) -> Result<(), Queued> {
        let mut state = self.state.lock().unwrap();
        if state.waiting.len() >= CONCURRENCY * 2 {
            return Err(job);
        }
        state.pending.insert(job.key.clone(), job.token.clone());
        state.waiting.push_back(job);
        self.ready.notify_one();
        Ok(())
    }

    fn next(&self) -> Option<Queued> {
        let mut state = self
            .ready
            .wait_while(self.state.lock().unwrap(), |state| {
                state.waiting.is_empty() && !state.closed
            })
            .unwrap();
        state.waiting.pop_front()
    }

    fn cancel(&self, key: &str) {
        let mut state = self.state.lock().unwrap();
        if state.pending.remove(key).is_some() {
            state.waiting.retain(|job| job.key != key);
        }
    }

    fn complete(&self, job: &Queued) -> bool {
        let mut state = self.state.lock().unwrap();
        if !job.current(&state.pending) {
            return false;
        }
        state.pending.remove(&job.key);
        true
    }

    fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.ready.notify_all();
    }
}

fn serve_surface(
    agent: crate::surface::Surface,
    mut input: impl BufRead,
    output: impl Write + Send,
) -> io::Result<()> {
    let output = Mutex::new(output);
    let failed = Mutex::new(None);
    // Check the request while we own the output stream. A slow writer must not hold the queue lock.
    let emit_if = |value: Value, current: &dyn Fn() -> bool| {
        let result = output
            .lock()
            .map_err(|_| io::Error::other("MCP output lock poisoned"))
            .and_then(|mut out| {
                if !current() {
                    return Ok(());
                }
                writeln!(out, "{value}")?;
                out.flush()
            });
        if let Err(error) = result {
            *failed.lock().unwrap() = Some(error);
        }
    };
    let emit = |value| emit_if(value, &|| true);
    let queue = DispatchQueue::default();
    let read_result = std::thread::scope(|scope| {
        if let Some(events) = agent.events() {
            let emit = &emit;
            scope.spawn(move || events.run(emit));
        }
        for _ in 0..CONCURRENCY {
            scope.spawn(|| {
                while let Some(job) = queue.next() {
                    if let Some(reply) = agent.dispatch(&job.message, job.revision) {
                        emit_if(reply, &|| queue.complete(&job));
                    } else {
                        queue.complete(&job);
                    }
                }
            });
        }
        let result = (|| {
            loop {
                let mut bytes = Vec::new();
                if input
                    .by_ref()
                    .take(MAX_INPUT + 1)
                    .read_until(b'\n', &mut bytes)?
                    == 0
                {
                    break;
                }
                if bytes.len() as u64 > MAX_INPUT {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "MCP request exceeds 1 MiB",
                    ));
                }
                if failed.lock().unwrap().is_some() {
                    break;
                }
                if bytes.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(message) => {
                        if message.get("id").is_none() {
                            if let Some(id) = protocol::cancelled_request(&message) {
                                queue.cancel(&id.to_string());
                            }
                            if let Some(reply) = agent.handle(&message) {
                                emit(reply);
                            }
                            continue;
                        }
                        let revision = match agent.revision(&message) {
                            Ok(revision) => revision,
                            Err(error) => {
                                emit(error);
                                continue;
                            }
                        };
                        let id = &message["id"];
                        let key = id.to_string();
                        if queue.contains(&key) || agent.events().is_some_and(|e| e.pending(&key)) {
                            emit(protocol::error(
                                id,
                                -32600,
                                "Duplicate in-flight request ID",
                            ));
                            continue;
                        }
                        if message["method"] == "tools/call"
                            && !agent.events().is_some_and(|e| e.accepts(&message))
                        {
                            if let Err(job) = queue.enqueue(Queued {
                                message,
                                revision,
                                key,
                                token: Arc::new(()),
                            }) {
                                let code = if revision.modern() {
                                    protocol::BUSY
                                } else {
                                    -32000
                                };
                                let mut reply = protocol::error(
                                    &job.message["id"],
                                    code,
                                    "MCP dispatch queue is full",
                                );
                                reply["error"]["data"] = json!({"executed":false});
                                emit(reply);
                            }
                        } else if let Some(reply) = agent.dispatch(&message, revision) {
                            let accepted = reply.get("error").is_none();
                            emit(reply);
                            if accepted {
                                if let Some(events) = agent.events() {
                                    events.after_reply(&message);
                                }
                            }
                        }
                    }
                    Err(_) => emit(agent.parse_error()),
                }
            }
            Ok(())
        })();
        if let Some(events) = agent.events() {
            events.close(&emit);
        }
        queue.close();
        result
    });
    read_result?;
    match failed.into_inner().unwrap() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearlink_fleet::{agent::AgentTools, FleetHub};
    use std::{
        sync::{mpsc, Arc},
        time::Duration,
    };

    struct Tools(Mutex<mpsc::Receiver<()>>);
    impl AgentTools for Tools {
        fn definitions(&self) -> Vec<Value> {
            vec![json!({"name":"wait","description":"fixture","inputSchema":{"type":"object"}})]
        }
        fn call(&self, _: &str, _: &Value) -> Option<Result<Value, String>> {
            Some(
                self.0
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .map(|_| json!({"completed":true}))
                    .map_err(|e| e.to_string()),
            )
        }
    }
    struct Output {
        bytes: Vec<u8>,
        release: mpsc::Sender<()>,
    }
    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.bytes.windows(6).any(|w| w == b"\"id\":2") {
                let _ = self.release.send(());
            }
            Ok(())
        }
    }
    #[test]
    fn cancelled_jobs_cannot_claim_a_reused_id() {
        let id = String::from("1");
        let job = Queued {
            message: Value::Null,
            revision: Revision::Jul2026,
            key: id.clone(),
            token: Arc::new(()),
        };
        let mut pending = BTreeMap::from([(id.clone(), job.token.clone())]);
        assert!(job.current(&pending));
        pending.remove(&id);
        assert!(!job.current(&pending));
        pending.insert(id, Arc::new(()));
        assert!(!job.current(&pending));
    }

    #[test]
    fn ping_can_release_an_inflight_tool_and_responses_keep_their_ids() {
        let (release, receiver) = mpsc::channel();
        let agent = Agent::new(FleetHub::new(16)).with_tools(Arc::new(Tools(Mutex::new(receiver))));
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"wait\",\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientCapabilities\":{}}}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
        let mut output = Output {
            bytes: Vec::new(),
            release,
        };
        serve(agent, &input[..], &mut output).unwrap();
        let replies: Vec<Value> = output
            .bytes
            .split(|b| *b == b'\n')
            .filter(|b| !b.is_empty())
            .map(|b| serde_json::from_slice(b).unwrap())
            .collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["id"], 2);
        assert_eq!(replies[1]["id"], 1);
        assert_eq!(replies[1]["result"]["isError"], false);
    }
}
