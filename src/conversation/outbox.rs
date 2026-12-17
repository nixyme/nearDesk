use super::{
    append_locked, file_for, fold_jsonl, journal, ConversationRecord, DIR_IN, DIR_OUT,
    KIND_MARKDOWN, KIND_TEXT, MAX_ENTRIES, STATUS_RECEIVED, STATUS_SENT,
};
use base::message_proto::{ChatMessage, Message, Misc};
use hbb_common::{anyhow::anyhow, bail, ResultType};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{io, path::Path};
use uuid::Uuid;

pub const QUEUED: &str = "queued";
pub const AWAITING: &str = "awaiting_receipt";
pub const UNCONFIRMED: &str = "unconfirmed";

pub(super) fn pending(row: &ConversationRecord) -> bool {
    row.dir == DIR_OUT
        && matches!(row.kind.as_str(), KIND_TEXT | KIND_MARKDOWN)
        && matches!(row.status.as_str(), QUEUED | AWAITING)
}

pub fn queued(peer: &str) -> ResultType<Vec<ConversationRecord>> {
    Ok(fold_jsonl(&file_for(peer), |r: &ConversationRecord| r.id.as_str())?
        .into_iter().filter(pending).collect())
}

pub fn enqueue(peer: &str, text: String, markdown: bool) -> ResultType<ConversationRecord> {
    enqueue_message(peer, text, markdown, Uuid::new_v4(), None)
}

pub(super) fn enqueue_message(peer: &str, text: String, markdown: bool, id: Uuid, recipient_key: Option<String>)
    -> ResultType<ConversationRecord>
{
    if !crate::common::is_valid_untrusted_peer_id(peer) { bail!("联系人无效"); }
    let id = id.to_string();
    super::lan_chat::valid_text(&id, &text)?;
    let path = file_for(peer);
    let _guard = journal::lock(&path)?;
    let rows = fold_jsonl(&path, |r: &ConversationRecord| r.id.as_str())?;
    let kind = if markdown { KIND_MARKDOWN } else { KIND_TEXT };
    if let Some(previous) = rows.iter().find(|row| row.id == id) {
        if previous.dir != DIR_OUT || previous.kind != kind || previous.text != text || previous.recipient_key != recipient_key {
            bail!("消息编号已用于其他内容或设备");
        }
        return Ok(previous.clone());
    }
    if rows.iter().filter(|row| pending(row)).count() >= MAX_ENTRIES { bail!("待发队列已满"); }
    append_locked(&path, ConversationRecord {
        id, text, dir: DIR_OUT.into(), kind: kind.into(), recipient_key,
        status: QUEUED.into(), ..Default::default()
    })
}

/// Claim a legacy send before touching the socket. A crash or lost receipt must
/// never turn an ambiguous delivery into a second, unidentifiable legacy message.
pub fn prepare(peer: &str, id: &str, reliable: bool) -> ResultType<Option<ConversationRecord>> {
    let path = file_for(peer);
    let _guard = journal::lock(&path)?;
    let mut row = fold_jsonl(&path, |r: &ConversationRecord| r.id.as_str())?
        .into_iter().find(|r| r.id == id).ok_or_else(|| anyhow!("待发消息已删除"))?;
    if !pending(&row) { return Ok(None); }
    if let Some(key) = &row.recipient_key {
        if !reliable { bail!("此消息需要对端支持送达回执"); }
        let current = super::contacts::verified_chat_key(peer)?.ok_or_else(|| anyhow!("请重新验证联系人"))?;
        if hex::encode(&current) != *key { bail!("联系人设备身份已改变"); }
        crate::contact_access::allow_agent_contact(peer, &current, None).map_err(|e| anyhow!(e))?;
    }
    if !reliable && row.status == AWAITING { bail!("请使用支持送达回执的客户端重试"); }
    let next = if reliable { AWAITING } else { UNCONFIRMED };
    if row.status != next {
        row.status = next.into();
        journal::append_row(&path, &journal::Entry::new(row.clone(), &path)?)?;
    }
    Ok(Some(row))
}

pub fn confirm(peer: &str, id: &str) -> ResultType<()> {
    super::set_status(peer, id, STATUS_SENT)
}

#[derive(Serialize, Deserialize)]
struct Receipt { id: String, digest: String }

fn digest(row: &ConversationRecord) -> String {
    let mut hash = Sha256::new();
    hash.update(row.kind.as_bytes());
    hash.update([0]);
    hash.update(row.text.as_bytes());
    hex::encode(hash.finalize())
}

fn receipt_path(path: &Path, id: &Uuid) -> std::path::PathBuf {
    path.with_extension("receipts").join(format!("{:02x}.jsonl", id.as_bytes()[0]))
}

pub(super) fn keep_receipt(path: &Path, row: &ConversationRecord) -> io::Result<()> {
    if row.dir != DIR_IN || row.status != STATUS_RECEIVED { return Ok(()); }
    let Some(id) = row.id.strip_prefix("lan2:").and_then(|s| Uuid::parse_str(s).ok()) else {
        return Ok(());
    };
    let dir = path.with_extension("receipts");
    std::fs::create_dir_all(dir)?;
    journal::append_row(&receipt_path(path, &id), &Receipt { id: id.to_string(), digest: digest(row) })
}

pub fn receive(peer: &str, id: &str, text: &str, markdown: bool) -> ResultType<bool> {
    if !crate::common::is_valid_untrusted_peer_id(peer) { bail!("联系人无效"); }
    super::lan_chat::valid_text(id, text)?;
    let uuid = Uuid::parse_str(id)?;
    let canonical = uuid.to_string();
    let path = file_for(peer);
    let _guard = journal::lock(&path)?;
    let row = ConversationRecord {
        id: format!("lan2:{uuid}"), dir: DIR_IN.into(), status: STATUS_RECEIVED.into(),
        kind: if markdown { KIND_MARKDOWN } else { KIND_TEXT }.into(),
        text: text.into(), ..Default::default()
    };
    if let Some(prior) = fold_jsonl(&path, |r: &ConversationRecord| r.id.as_str())?
        .into_iter().find(|r| r.id == row.id)
    {
        if prior.dir != DIR_IN || prior.kind != row.kind || prior.text != text {
            bail!("消息编号与已接收的内容不符");
        }
        return Ok(false);
    }
    if let Some(prior) = fold_jsonl(&receipt_path(&path, &uuid), |r: &Receipt| r.id.as_str())?
        .into_iter().find(|receipt| receipt.id == canonical)
    {
        if prior.digest != digest(&row) { bail!("消息编号与已接收的内容不符"); }
        return Ok(false);
    }
    append_locked(&path, row)?;
    Ok(true)
}

pub fn wire(chat: ChatMessage) -> Message {
    let mut misc = Misc::new();
    misc.set_chat_message(chat);
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_keeps_id_across_restart_and_cannot_fall_back_to_a_duplicate_legacy_send() {
        let _store = super::super::test_support::StoreDir::new("chat-outbox");
        let peer = "12345678";
        let first = enqueue(peer, "first".into(), true).unwrap();
        let second = enqueue(peer, "second".into(), false).unwrap();
        let claim = prepare(peer, &first.id, true).unwrap().unwrap();
        journal::recover(&super::super::peers_dir()).unwrap();
        assert_eq!(queued(peer).unwrap()[0].id, claim.id);
        assert!(prepare(peer, &first.id, false).is_err());
        assert!(receive(peer, &claim.id, &claim.text, true).unwrap());
        assert!(!receive(peer, &claim.id, &claim.text, true).unwrap());
        assert!(receive(peer, &claim.id, "changed", true).is_err());
        assert!(receive(peer, &claim.id, &claim.text, false).is_err());
        confirm(peer, &claim.id).unwrap();
        assert!(prepare(peer, &claim.id, true).unwrap().is_none());
        assert_eq!(prepare(peer, &second.id, false).unwrap().unwrap().status, UNCONFIRMED);
        assert!(prepare(peer, &second.id, true).unwrap().is_none());
        assert!(queued(peer).unwrap().is_empty());
    }

    #[test]
    fn compaction_retains_waiting_messages_and_received_ids_until_explicit_clear() {
        let _store = super::super::test_support::StoreDir::new("chat-compact");
        let peer = "12345678";
        let waiting = enqueue(peer, "queued".into(), false).unwrap();
        let incoming = Uuid::new_v4().to_string();
        receive(peer, &incoming, "received", false).unwrap();
        let path = file_for(peer);
        let mut rows = journal::entries(&path).unwrap();
        for n in 0..MAX_ENTRIES {
            rows.push(journal::Entry::new(ConversationRecord {
                id: format!("older-{n}"), ..Default::default()
            }, &path).unwrap());
        }
        journal::replace_rows(&path, &rows).unwrap();
        super::super::append(peer, Default::default()).unwrap();
        assert_eq!(queued(peer).unwrap()[0].id, waiting.id);
        assert!(!receive(peer, &incoming, "received", false).unwrap());
        assert!(receive(peer, &incoming, "different", false).is_err());
        super::super::clear(peer).unwrap();
        assert!(receive(peer, &incoming, "received", false).unwrap());
    }
}
