//! Transcript-tail parsing per provider for live state: busy, attention
//! (waiting/blocked/review/crash), activity time, model, session ids.
//! Claude JSONL, Codex rollout (header may exceed 4 KiB), Grok, opencode
//! (SQLite via rusqlite), Hermes, agy, pi, kimi, cursor.

/// Live state extracted from a transcript tail.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptState {
    pub busy: bool,
    pub attention: String,
    pub attention_reason: String,
    pub attention_action: String,
    pub attention_detail: String,
    pub model: String,
    pub activity_at: i64,
    pub topic: String,
}

/// Parse a Claude JSONL tail.
pub fn claude_tail_state(tail: &str) -> TranscriptState {
    let _ = tail;
    TranscriptState::default()
}
