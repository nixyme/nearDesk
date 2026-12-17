//! A connection owns its pending replies. Request handles cannot keep it alive.
use std::{collections::HashMap, sync::{mpsc, Arc, Mutex, Weak}, time::Duration};

pub(super) const ID_BASE: i32 = 9_000_000;
const ID_COUNT: i32 = 1_000_000;
const MAX_PENDING: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind { Index, Block, Mutation }
struct Entry<T> {
    kind: Kind,
    sender: mpsc::SyncSender<T>,
    // Owned by the pending request, so cancellation also frees an incomplete index.
    index: Option<Box<super::IndexParts>>,
}
struct State<T> { next: i32, pending: HashMap<i32, Entry<T>> }

pub(super) struct Replies<T> { state: Arc<Mutex<State<T>>> }
pub(super) struct Requests<T> { state: Weak<Mutex<State<T>>> }
pub(super) struct Pending<T> { id: i32, state: Weak<Mutex<State<T>>>, receiver: mpsc::Receiver<T> }

pub(super) fn is_sync_id(id: i32) -> bool { (ID_BASE..ID_BASE + ID_COUNT).contains(&id) }

impl<T> Replies<T> {
    pub fn new() -> Self {
        Self { state: Arc::new(Mutex::new(State { next: ID_BASE, pending: HashMap::new() })) }
    }
    pub fn requests(&self) -> Requests<T> { Requests { state: Arc::downgrade(&self.state) } }
    pub fn deliver(&self, id: i32, kind: Kind, reply: T) -> bool {
        self.deliver_with(id, kind, |_| Some(reply))
    }
    pub fn deliver_with(&self, id: i32, kind: Kind, build: impl FnOnce(&mut Option<Box<super::IndexParts>>) -> Option<T>) -> bool {
        let (sender, reply) = {
            let mut state = self.state.lock().unwrap();
            let Some(entry) = state.pending.get_mut(&id).filter(|e| e.kind == kind) else { return false };
            let Some(reply) = build(&mut entry.index) else { return true };
            (state.pending.remove(&id).unwrap().sender, reply)
        };
        sender.try_send(reply).is_ok()
    }
}
impl<T> Requests<T> {
    pub fn is_open(&self) -> bool { self.state.strong_count() > 0 }
    pub fn register(&self, kind: Kind) -> Result<Pending<T>, String> {
        let state = self.state.upgrade().ok_or("sync connection closed")?;
        let mut state = state.lock().unwrap();
        if state.pending.len() >= MAX_PENDING { return Err("too many pending sync requests".into()); }
        // Never recycle an ID in a connection: a late answer must not satisfy a new request.
        if !is_sync_id(state.next) { return Err("sync request IDs exhausted; open a new connection".into()); }
        let id = state.next;
        state.next += 1;
        let (sender, receiver) = mpsc::sync_channel(1);
        state.pending.insert(id, Entry { kind, sender, index: None });
        Ok(Pending { id, state: self.state.clone(), receiver })
    }
}
impl<T> Pending<T> {
    pub fn id(&self) -> i32 { self.id }
    pub fn wait(self, timeout: Duration) -> Result<T, String> {
        self.receiver.recv_timeout(timeout).map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => "timed out waiting for sync reply".into(),
            mpsc::RecvTimeoutError::Disconnected => "sync connection closed before reply".into(),
        })
    }
}
impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() { state.lock().unwrap().pending.remove(&self.id); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equal_ids_in_two_connections_cannot_deliver_each_others_answers() {
        let a = Replies::new(); let b = Replies::new();
        let pa = a.requests().register(Kind::Block).unwrap();
        let pb = b.requests().register(Kind::Block).unwrap();
        assert_eq!(pa.id(), pb.id());
        assert!(b.deliver(pb.id(), Kind::Block, "from-b"));
        assert!(!a.deliver(pa.id(), Kind::Index, "wrong-kind"));
        assert!(a.deliver(pa.id(), Kind::Block, "from-a"));
        assert_eq!(pa.wait(Duration::ZERO).unwrap(), "from-a");
        assert_eq!(pb.wait(Duration::ZERO).unwrap(), "from-b");
    }
    #[test]
    fn disconnect_wakes_waiters_and_request_handles_cannot_reopen_a_connection() {
        let replies = Replies::<()>::new(); let requests = replies.requests();
        let pending = requests.register(Kind::Index).unwrap();
        drop(replies);
        assert!(pending.wait(Duration::from_secs(600)).unwrap_err().contains("closed"));
        assert!(requests.register(Kind::Index).is_err());
    }
    #[test]
    fn timeout_cancel_and_capacity_all_release_their_reservations() {
        let replies = Replies::new(); let requests = replies.requests();
        let pending = requests.register(Kind::Index).unwrap(); let id = pending.id();
        assert!(pending.wait(Duration::ZERO).unwrap_err().contains("timed out"));
        assert!(!replies.deliver(id, Kind::Index, ()));
        let mut pending: Vec<_> = (0..MAX_PENDING).map(|_| requests.register(Kind::Block).unwrap()).collect();
        assert!(requests.register(Kind::Block).is_err());
        drop(pending.pop());
        assert!(requests.register(Kind::Block).is_ok());
        drop(pending);
        assert!(replies.state.lock().unwrap().pending.is_empty());
    }
    #[test]
    fn ids_never_overflow_or_reuse_an_expired_request() {
        let replies = Replies::<()>::new(); let requests = replies.requests();
        replies.state.lock().unwrap().next = ID_BASE + ID_COUNT - 1;
        let pending = requests.register(Kind::Block).unwrap();
        assert!(is_sync_id(pending.id())); drop(pending);
        assert!(requests.register(Kind::Block).is_err());
        assert!(!is_sync_id(ID_BASE + ID_COUNT));
    }
}
