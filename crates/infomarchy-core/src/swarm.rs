//! SWARM BOARD (Nathan's local customization, `swarm-board.ts`): live agy
//! swarms read from `~/.gemini/antigravity-cli/brain/<id>/` (board JSONL,
//! members roster, plan, transcripts) and presence locks.

use serde::{Deserialize, Serialize};

use crate::serde_util::null_default;
use crate::EpochMs;

/// Swarms shown side by side on the card.
pub const SHOWN_SWARMS: usize = 2;
/// Max posts kept per swarm (newest first).
pub const MAX_POSTS: usize = 18;

/// `snapshot.ai.swarms`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SwarmBoardState {
    /// Up to [`SHOWN_SWARMS`] swarms rendered in full, best-ranked first.
    #[serde(deserialize_with = "null_default")]
    pub live: Vec<Swarm>,
    /// Further live swarms, summarized ("+N more").
    #[serde(deserialize_with = "null_default")]
    pub more: Vec<SwarmBrief>,
}

impl SwarmBoardState {
    /// Header line counts: (swarms, working, in review).
    pub fn header_counts(&self) -> (usize, u32, u32) {
        let working = self.live.iter().map(|s| s.counts.working).sum::<u32>()
            + self.more.iter().map(|s| s.working).sum::<u32>();
        let review = self.live.iter().map(|s| s.counts.review).sum();
        (self.live.len() + self.more.len(), working, review)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SwarmBrief {
    pub title: String,
    pub working: u32,
}

/// One swarm column.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Swarm {
    /// Conversation id of the coordinator (brain dir name).
    pub id: String,
    pub title: String,
    pub goal: String,
    /// Highest board seq.
    pub head: u64,
    pub last_activity_at: Option<EpochMs>,
    /// agy process holding the presence lock (click = focus).
    pub session_pid: Option<i32>,
    /// Monitor posted `[stall]` after the last team post.
    pub stalled: bool,
    #[serde(deserialize_with = "null_default")]
    pub counts: SwarmCounts,
    #[serde(deserialize_with = "null_default")]
    pub threads: Vec<SwarmThread>,
    /// Coordinator first, then plan order.
    #[serde(deserialize_with = "null_default")]
    pub members: Vec<SwarmMember>,
    /// Names of killed workers (`retired (N): ...`).
    #[serde(deserialize_with = "null_default")]
    pub retired: Vec<String>,
    /// Recent board posts, newest first.
    #[serde(deserialize_with = "null_default")]
    pub posts: Vec<SwarmPost>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SwarmCounts {
    pub tasks: u32,
    pub done: u32,
    pub working: u32,
    pub review: u32,
    pub waiting: u32,
    pub queued: u32,
    pub retired: u32,
    pub error: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SwarmThread {
    pub id: String,
    pub title: String,
    pub total: u32,
    pub done: u32,
}

/// One roster row: dot · name · task · now · elapsed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SwarmMember {
    pub name: String,
    /// `coordinator`, `worker`, or a custom role (`verifier`, `monitor`...).
    pub role: String,
    pub thread: String,
    pub state: MemberState,
    pub task: String,
    /// Current activity or last post (≤160 chars).
    pub now: String,
    /// Post tag (`done`, `verified`, ...).
    pub tag: String,
    pub last_post_seq: Option<u64>,
    pub active_at: Option<EpochMs>,
    /// Working but transcript untouched for too long.
    pub stale: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberState {
    Working,
    Review,
    #[default]
    Waiting,
    Queued,
    Done,
    Error,
    Killed,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SwarmPost {
    pub seq: u64,
    pub ts: Option<EpochMs>,
    pub agent: String,
    /// Up to 3 @mentions, comma-joined.
    pub to: String,
    pub tag: String,
    pub text: String,
}
