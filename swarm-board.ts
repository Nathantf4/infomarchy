// SWARM BOARD: an at-a-glance gist of every live agy (Antigravity CLI) swarm.
//
// Reads (never writes) ~/.gemini/antigravity-cli/brain/<swarm>/.system_generated/swarm/
// and each member's transcript tail. The run-state and gist rules are ported
// from agy's own swarm_board sidecar (main.mjs: turnEnded, backgroundCommands,
// activeBackgroundCommands, describeToolCall, statusOf; hive.js: fallbackState,
// isDonePost, briefOf) so the desk agrees with `manage_swarm status`.
//
// The collector is a fresh process every ~3s, so the board's read offset and
// each transcript's summary persist in STATE_DIR/swarm-board-cache.json: one
// bounded read of a board, then only the bytes appended since.

import { closeSync, fstatSync, openSync, readdirSync, readFileSync, readlinkSync, readSync, statSync } from "fs";
import { join } from "path";

export const MAX_SWARMS = 4;
export const SHOWN_SWARMS = 2;
export const MAX_MEMBERS = 40;
export const MAX_POSTS = 12;
const MAX_CANDIDATES = 12;
const MAX_RETIRED = 40;
const BOARD_FULL_READ = 8 * 1024 * 1024;
const TRANSCRIPT_TAIL = 512 * 1024;
const LIVE_WINDOW_MS = 15 * 60_000;
const FINISHED_UNLOCKED_MS = 2 * 60_000;
const FINISHED_LOCKED_MS = 30 * 60_000;
const IDLE_LOCKED_MS = 4 * 3600_000;
const PLAN_STALE_GAP_MS = 24 * 3600_000;
const STALE_MS = 10 * 60_000;
const STEP_ERROR_SETTLE_MS = 60_000;
const ROLE_RE = /^(narrator|monitor)(-\d+)?$/;
const MONITOR_RE = /^monitor(-\d+)?$/;

// ---------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------

export function unquote(v: unknown): string {
  if (typeof v !== "string") return v == null ? "" : String(v);
  const s = v.trim();
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    try { return String(JSON.parse(s)); } catch { return s.slice(1, -1); }
  }
  return s;
}

export function oneLine(s: unknown, maxLen = 96): string {
  const out = String(s || "")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
  return out.length > maxLen ? `${out.slice(0, maxLen - 1).trimEnd()}…` : out;
}

// "/home/x/quant/sandbox/a/b.py" -> "…/a/b.py". Only absolute or ~ paths of
// three or more segments; a short path is already readable.
export function shortenPaths(s: string): string {
  return s.replace(/(?:~|(?<![\w.~])\/)(?:\/?[\w.@+-]+){3,}\/?/g, m => {
    const parts = m.split("/").filter(p => p && p !== "~");
    return parts.length > 2 ? "…/" + parts.slice(-2).join("/") : m;
  });
}

function firstSentence(s: string): string {
  // A sentence ends at .!? followed by space and an uppercase/opening char, so
  // "e.g. foo", "v1.2" and "#83." mid-line do not cut it short.
  const m = /^(.+?[.!?])\s+(?=[A-Z0-9(\[*"'`#@])/.exec(s);
  return m ? m[1] : s;
}

const MENTIONS_RE = /^\s*(?:@#?[A-Za-z0-9_-]+[\s,:–—-]*)+/;

// Strip leading @mentions, lift a leading [tag] into its own field, drop **
// and backticks, shorten absolute paths. `sentence` keeps only the first
// sentence (roster "now" text); posts keep more.
export function cleanPost(raw: unknown, cap = 160, sentence = true): { tag: string; text: string; to: string[] } {
  let s = String(raw || "");
  const lead = MENTIONS_RE.exec(s);
  const to = lead ? (lead[0].match(/@#?([A-Za-z0-9_-]+)/g) || []).map(x => x.replace(/^@#?/, "")) : [];
  if (lead) s = s.slice(lead[0].length);
  s = s.replace(/\*\*|__|`/g, "");
  let tag = "";
  const t = /^\s*\*?\[([^\]\n]{1,32})\]\*?[\s:,–—-]*/.exec(s);
  if (t) { tag = t[1].trim().toLowerCase(); s = s.slice(t[0].length); }
  // "*(from Claude Opus via claude-sub, …)*" provenance notes say who relayed
  // a post, not what it says.
  s = s.replace(/\s*\*?\((?:report\s+)?(?:from|via)\b[^)]*\)\*?:?/gi, " ");
  s = s.replace(/^\s*(?:[-*]|#+|\d+\.)\s+/gm, "").replace(/\s+/g, " ").trim();
  s = shortenPaths(s);
  if (sentence) s = firstSentence(s);
  if (s.length > cap) s = s.slice(0, cap - 1).trimEnd() + "…";
  return { tag, text: s, to };
}

export function isDonePost(text: unknown): boolean {
  return /^(@[A-Za-z0-9_-]+[\s,:–—-]*)*(?:\*\*|\*|`|_)?\[done\]/i.test(String(text || ""));
}

// hive.js briefOf: the first sentence of the coordinator's brief, minus the
// "You are `name`, …" boilerplate.
export function briefOf(text: unknown, name: string): string {
  let s = String(text || "").replace(/^@\S+[\s,:]*/, "").replace(/\*\*([^*]+)\*\*/g, "$1").split(/(?<=[.!?])\s|\n/)[0];
  s = s.replace(/\s*\((?:you\b|your\b)[^)]*\)/gi, "").replace(/\s*\((?:you\b|your\b)[^)]*$/gi, "");
  s = s.replace(/^(?:you\s+(?:are|own|handle|drive|run|lead|manage)|your\s+(?:role|job|task|assignment|goal|focus)\s+is(?:\s+to)?|assignment\s*:|role\s*:|task\s*:)\s*/i, "");
  const nm = name.replace(/[.*+?^${}()|[\]\\-]/g, "\\$&");
  s = s.replace(new RegExp("^[`'\"*]*@?" + nm + "(?![\\w-])[`'\"*]*\\s*(?:[,:–—-]|\\bis\\b)?\\s*", "i"), "").replace(/\*\*|__|`/g, "");
  s = s.replace(/^(?:the|a|an|this\s+swarm's)\s+/i, "");
  s = shortenPaths(s.replace(/\s+/g, " ").trim());
  const words = s.split(" ").filter(Boolean);
  s = words.length > 16 ? words.slice(0, 16).join(" ").replace(/[,;:.]+$/, "") + "…" : words.join(" ").replace(/[.:]+$/, "");
  return s ? s.charAt(0).toUpperCase() + s.slice(1) : "";
}

// ---------------------------------------------------------------------------
// Transcript: run state (ported from main.mjs)
// ---------------------------------------------------------------------------

const BOARD_ACTIVITY: Record<string, string> = {
  swarm_wait: "Waiting for posts",
  read_board: "Reading the board",
  post_message: "Posting to the board",
};

export function describeToolCall(tc: any): string {
  const name = tc?.name || "";
  if (!name) return "";
  if (BOARD_ACTIVITY[name]) return BOARD_ACTIVITY[name];
  const args = tc.args && typeof tc.args === "object" ? tc.args : {};
  const summary = unquote(args.toolSummary) || unquote(args.toolAction);
  if (summary) return oneLine(summary);
  const path = unquote(args.Path || args.AbsolutePath || args.TargetFile);
  if (path) {
    const verb = ({ read_file: "Read", write_file: "Write", edit_file: "Edit" } as Record<string, string>)[name];
    if (verb) return `${verb} ${path.split("/").pop()}`;
  }
  if (name === "code_search" && args.Query) return oneLine(`Search ${unquote(args.Query)}`);
  if (name === "swarm" && args.action) return oneLine(`swarm ${unquote(args.action)} ${unquote(args.name)}`);
  return name;
}

function thinkingHeading(thinking: unknown): string {
  if (typeof thinking !== "string") return "";
  const hs = [...thinking.matchAll(/(?:^|\n)\s*\*\*([^*\n]{3,96})\*\*\s*(?=\n|$)/g)];
  return hs.length ? oneLine(hs[hs.length - 1][1]) : "";
}

function parse(line: string): any {
  try { const v = JSON.parse(line); return v && typeof v === "object" ? v : null; } catch { return undefined; }
}

// Render-only SYSTEM_SDK cards (e.g. PostInvocation UI summaries) appended
// after a turn ends do not wake a parked member or mask its last real step.
export function isUiOnlySystemMessage(step: any): boolean {
  return step.type === "SYSTEM_MESSAGE"
    && step.source === "SYSTEM_SDK"
    && step.status === "DONE"
    && !step.error
    && (step.content === undefined || step.content === null || step.content === "")
    && (!Array.isArray(step.media) || step.media.length === 0);
}

// Whether the newest step ends a turn: a final reply with no tool calls, or a
// tool batch including swarm_wait whose own result is DONE.
export function turnEnded(lines: string[]): boolean {
  const results: any[] = [];
  for (let i = lines.length - 1; i >= 0; i--) {
    const step = parse(lines[i]);
    if (!step) return false;
    if (isUiOnlySystemMessage(step)) continue;
    if (step.type === "GENERIC") { results.unshift(step); continue; }
    if (step.type !== "PLANNER_RESPONSE") return false;
    const calls = Array.isArray(step.tool_calls) ? step.tool_calls : [];
    if (calls.length === 0) return results.length === 0;
    const wait = calls.findIndex((c: any) => c?.name === "swarm_wait");
    return wait >= 0 && results.length >= calls.length && results[wait].status === "DONE";
  }
  return false;
}

const BACKGROUND_TASK_RE = /background task with task id: (\S+)/;
const TASKS_STOPPED_RE = /^\[Notice\] All your (?:subagents and )?background tasks have been stopped/;
const SYSTEM_MSG_TAG = "\n<SYSTEM_MESSAGE>\n";
const MESSAGE_ENVELOPE_RE = /^\[Message\] (?:timestamp=\S+ )?sender=(\S+) (?:priority=\S+ )?content=([\s\S]*)$/;

function stopFromMessage(sender: string, content: string) {
  return {
    all: sender === "system" && TASKS_STOPPED_RE.test(content),
    taskId: sender && content.startsWith(`Task id "${sender}" `) ? sender : "",
  };
}
function stopFromSystemStep(stepContent: string) {
  let body = stepContent;
  if (body.startsWith("The following is a <SYSTEM_MESSAGE>")) {
    const tag = body.indexOf(SYSTEM_MSG_TAG);
    if (tag >= 0) body = body.slice(tag + SYSTEM_MSG_TAG.length);
  }
  const m = MESSAGE_ENVELOPE_RE.exec(body);
  return m ? stopFromMessage(m[1], m[2]) : null;
}

// [taskId, label] of the non-daemon run_command calls still running in the
// background, oldest first.
export function backgroundCommands(lines: string[]): [string, string][] {
  if (!lines.some(line => BACKGROUND_TASK_RE.test(line))) return [];
  const running = new Map<string, string>();
  let calls: any[] = [];
  let plannerIndex = NaN;
  let results = 0;
  for (const line of lines) {
    const step = parse(line);
    if (!step) continue;
    const content = typeof step.content === "string" ? step.content : "";
    const stepIndex = Number(step.step_index);
    if (step.type === "PLANNER_RESPONSE") {
      calls = Array.isArray(step.tool_calls) ? step.tool_calls : [];
      plannerIndex = stepIndex;
      results = 0;
    } else if (step.type === "GENERIC") {
      // agy writes step_index as a string; coerce before pairing by index.
      const byIndex = Number.isInteger(stepIndex) && Number.isInteger(plannerIndex);
      const call = calls[byIndex ? stepIndex - plannerIndex - 1 : results];
      results++;
      if (call?.name === "manage_task" && step.status === "DONE" && unquote(call.args?.Action) === "kill") {
        const killed = unquote(call.args?.TaskId);
        for (const id of [...running.keys()]) if (id === killed || id.endsWith(`/${killed}`)) running.delete(id);
      }
      const id = step.status === "RUNNING" ? BACKGROUND_TASK_RE.exec(content)?.[1] : "";
      if (id && call?.name === "run_command" && unquote(call.args?.IsDaemon) !== "true") running.set(id, describeToolCall(call));
    } else if (step.type === "SYSTEM_MESSAGE") {
      const stop = stopFromSystemStep(content);
      if (stop?.all) running.clear();
      if (stop?.taskId) running.delete(stop.taskId);
    }
  }
  return [...running.entries()];
}

export interface TranscriptSummary {
  idle: boolean;            // turn ended (before background tasks are considered)
  activity: string;         // newest tool label / thinking heading of this turn
  lastType: string;
  lastStatus: string;
  bg: [string, string][];   // background commands still running per the tail
}

export function summarizeLines(lines: string[]): TranscriptSummary {
  let activity = "";
  let last: any = null;
  for (let i = lines.length - 1; i >= 0; i--) {
    const step = parse(lines[i]);
    if (!step) continue;
    if (isUiOnlySystemMessage(step)) continue;
    if (!last) last = step;
    if (step.type === "USER_INPUT") break;
    if (step.type !== "PLANNER_RESPONSE") continue;
    const calls = Array.isArray(step.tool_calls) ? step.tool_calls : [];
    if (calls.some((tc: any) => tc?.name === "swarm_wait")) break;
    const labeled = calls.filter((tc: any) => describeToolCall(tc)).pop();
    const label = labeled ? describeToolCall(labeled) : "";
    const heading = thinkingHeading(step.thinking);
    if (label || heading) { activity = label || heading; break; }
  }
  const idle = turnEnded(lines);
  return {
    idle, activity,
    lastType: String(last?.type || ""), lastStatus: String(last?.status || ""),
    bg: idle ? backgroundCommands(lines) : [],
  };
}

// Drops background commands whose end notice waits in messages/undelivered/.
export function activeBackgroundCommands(convDir: string, commands: [string, string][]): [string, string][] {
  if (!commands.length) return commands;
  const dir = join(convDir, ".system_generated", "messages");
  let ids: string[] = [];
  try { ids = readdirSync(join(dir, "undelivered")); } catch { return commands; }
  if (!ids.length) return commands;
  const active = new Set(commands.map(([id]) => id));
  for (const id of ids.slice(0, 256)) {
    if (!id || id.startsWith(".") || id.includes("/")) continue;
    let msg: any;
    try {
      const p = join(dir, `${id}.json`);
      if (statSync(p).size > 512 * 1024) continue;
      msg = JSON.parse(readFileSync(p, "utf8"));
    } catch { continue; }
    if (!msg || typeof msg !== "object") continue;
    const stop = stopFromMessage(typeof msg.sender === "string" ? msg.sender : "", typeof msg.content === "string" ? msg.content : "");
    if (stop.all) return [];
    if (stop.taskId) active.delete(stop.taskId);
  }
  return commands.filter(([id]) => active.has(id));
}

function bgTaskMtime(convDir: string, commands: [string, string][]): number {
  let newest = 0;
  for (const [taskId] of commands) {
    const leaf = String(taskId || "").split("/").pop() || "";
    if (!leaf || leaf.startsWith(".") || leaf.includes("..") || leaf.includes("/")) continue;
    newest = Math.max(newest, mtimeOf(join(convDir, ".system_generated", "tasks", `${leaf}.log`)));
  }
  return newest;
}

function readTail(path: string, bytes: number): string[] | null {
  let fd = -1;
  try {
    fd = openSync(path, "r");
    const size = fstatSync(fd).size;
    const start = Math.max(0, size - bytes);
    const buf = Buffer.alloc(size - start);
    let off = 0;
    while (off < buf.length) { const n = readSync(fd, buf, off, buf.length - off, start + off); if (n <= 0) break; off += n; }
    const lines = buf.subarray(0, off).toString("utf8").split("\n");
    if (start > 0) lines.shift(); // torn first line
    return lines.filter(l => l.trim());
  } catch { return null; }
  finally { if (fd >= 0) try { closeSync(fd); } catch {} }
}

// ---------------------------------------------------------------------------
// Board: incremental reader
// ---------------------------------------------------------------------------

export interface BoardPost { seq: number; agent: string; text: string; time: string; kind?: string }
export interface BoardCache {
  ino: number; offset: number; head: number;
  maxTeamSeq: number;
  lastByAgent: Record<string, { seq: number; text: string; time: string }>;
  briefByAgent: Record<string, { text: string; brief: boolean }>;
  recent: BoardPost[];
  monitorLast: { seq: number; text: string } | null;
  lead: string;
}

export function emptyBoardCache(lead = "coordinator"): BoardCache {
  return { ino: 0, offset: 0, head: 0, maxTeamSeq: 0, lastByAgent: {}, briefByAgent: {}, recent: [], monitorLast: null, lead };
}

export function indexPost(c: BoardCache, r: any): void {
  if (!r || typeof r !== "object" || typeof r.agent !== "string") return;
  const seq = Number(r.seq);
  if (!Number.isFinite(seq)) return;
  const text = String(r.text || "").slice(0, 1200);
  const time = String(r.time || "");
  if (seq > c.head) c.head = seq;
  if (MONITOR_RE.test(r.agent)) { c.monitorLast = { seq, text: text.slice(0, 400) }; return; }
  if (ROLE_RE.test(r.agent)) return;
  if (seq > (c.maxTeamSeq || 0)) c.maxTeamSeq = seq;
  c.lastByAgent[r.agent] = { seq, text: text.slice(0, 600), time };
  if (r.agent === c.lead) {
    const m = /^@([\w-]+)/.exec(text);
    if (m) {
      const isBrief = r.kind === "brief";
      const prev = c.briefByAgent[m[1]];
      if (!prev || (isBrief && !prev.brief)) c.briefByAgent[m[1]] = { text: text.slice(0, 600), brief: isBrief };
    }
  }
  c.recent.push({ seq, agent: r.agent, text: text.slice(0, 600), time });
  if (c.recent.length > MAX_POSTS) c.recent.splice(0, c.recent.length - MAX_POSTS);
}

// Advances the cache over the bytes appended since its offset. A changed inode
// or a shrunk file restarts with one bounded full read.
export function syncBoard(path: string, cache: BoardCache | null, lead: string): BoardCache {
  let fd = -1;
  let c = cache && cache.lead === lead ? cache : emptyBoardCache(lead);
  if (!Number.isFinite(c.maxTeamSeq)) {
    c.maxTeamSeq = Math.max(0, ...Object.values(c.lastByAgent || {}).map(p => p.seq));
  }
  try {
    fd = openSync(path, "r");
    const st = fstatSync(fd);
    if (c.ino !== st.ino || st.size < c.offset) c = emptyBoardCache(lead);
    c.ino = st.ino;
    let start = c.offset;
    let skipFirst = false;
    if (start === 0 && st.size > BOARD_FULL_READ) { start = st.size - BOARD_FULL_READ; skipFirst = true; }
    const len = Math.min(st.size - start, BOARD_FULL_READ);
    if (len <= 0) return c;
    const buf = Buffer.alloc(len);
    let off = 0;
    while (off < len) { const n = readSync(fd, buf, off, len - off, start + off); if (n <= 0) break; off += n; }
    const end = buf.lastIndexOf(10, off - 1);
    if (end < 0) { if (skipFirst) c.offset = start; return c; }
    const chunk = buf.subarray(0, end + 1).toString("utf8");
    const lines = chunk.split("\n");
    if (skipFirst) lines.shift();
    for (const line of lines) {
      if (!line.trim()) continue;
      const r = parse(line);
      if (r) indexPost(c, r);
    }
    c.offset = start + end + 1;
    return c;
  } catch { return c; }
  finally { if (fd >= 0) try { closeSync(fd); } catch {} }
}

// Board times are "YYYY-MM-DD HH:MM:SS" in local time.
export function boardTimeMs(t: unknown): number | null {
  const ms = t ? Date.parse(String(t).replace(" ", "T")) : NaN;
  return Number.isFinite(ms) ? ms : null;
}

// ---------------------------------------------------------------------------
// Swarm assembly
// ---------------------------------------------------------------------------

export type RunState = "killed" | "waiting" | "working";
export type MemberState = "working" | "review" | "waiting" | "queued" | "done" | "error" | "killed";

export function isMemberKilled(m: any): boolean {
  return !!m?.killed || m?.phase === "KILLED" || m?.desired_state === "KILLED";
}

function isRoleWorker(name: string, m: any): boolean {
  const role = typeof m?.role === "string" ? m.role : "";
  return ROLE_RE.test(name) || (!!role && role !== "worker" && role !== "coordinator");
}

export function runStateOf(m: any, tr: { idle: boolean } | null): RunState {
  if (isMemberKilled(m)) return "killed";
  if (tr && typeof tr.idle === "boolean") return tr.idle ? "waiting" : "working";
  return "waiting"; // no transcript: wake_mode mentions/anything or unknown
}

// hive.js fallbackState, with [done] checked before the peer-wait heuristic.
export function workerState(run: RunState, lastPost: { text: string } | null, opts: { error?: boolean; closed?: boolean; blocked?: boolean } = {}): MemberState {
  if (run === "killed") return "done";
  if (opts.error) return "error";
  if (run === "working") return "working";
  if (!lastPost) return "queued";
  if (opts.closed || isDonePost(lastPost.text)) return "done";
  if (opts.blocked) return "waiting";
  return "review";
}

export interface SwarmDeps {
  brainDir: string;
  now: number;
  lockPids: Map<string, number>;
  cache: SwarmCache;
}
export interface SwarmCache {
  boards: Record<string, BoardCache>;
  transcripts: Record<string, { k: string; s: TranscriptSummary }>;
}

function readJson(path: string, limit = 2 * 1024 * 1024): any {
  try { if (statSync(path).size > limit) return null; return JSON.parse(readFileSync(path, "utf8")); } catch { return null; }
}
function mtimeOf(path: string): number { try { return statSync(path).mtimeMs; } catch { return 0; } }

interface Thread { id: string; title: string; tasks: string[] }

export function planThreads(plan: any): { threads: Thread[]; tasks: Record<string, string>; title: string; goal: string } {
  const out = { threads: [] as Thread[], tasks: {} as Record<string, string>, title: "", goal: "" };
  if (!plan || typeof plan !== "object") return out;
  const g = plan.goal;
  out.title = String((g && typeof g === "object" ? g.title : "") || plan.title || "");
  out.goal = String((g && typeof g === "object" ? g.line : typeof g === "string" ? g : "") || "");
  if (plan.tasks && typeof plan.tasks === "object") {
    for (const [k, v] of Object.entries(plan.tasks)) if (typeof v === "string" && v.trim()) out.tasks[k] = v.trim();
  }
  if (Array.isArray(plan.threads)) {
    plan.threads.forEach((t: any, i: number) => {
      if (t && t.title && Array.isArray(t.tasks)) out.threads.push({ id: String(t.id || "t" + i), title: String(t.title), tasks: t.tasks.filter((n: any) => typeof n === "string") });
    });
  } else if (Array.isArray(plan.groups)) {
    // Older schema: {title, goal, groups:[{name, owner, summary}]}.
    const byTitle = new Map<string, Thread>();
    plan.groups.forEach((gr: any, i: number) => {
      if (!gr || !gr.name) return;
      const owner = typeof gr.owner === "string" ? gr.owner : "";
      let t = byTitle.get(gr.name);
      if (!t) { t = { id: "g" + i, title: String(gr.name), tasks: [] }; byTitle.set(gr.name, t); out.threads.push(t); }
      if (owner && !t.tasks.includes(owner)) t.tasks.push(owner);
      if (owner && typeof gr.summary === "string" && !out.tasks[owner]) out.tasks[owner] = gr.summary.trim();
    });
  }
  return out;
}

function transcriptSummary(convDir: string, cache: SwarmCache, used: Set<string>): { s: TranscriptSummary; mtime: number } | null {
  const path = join(convDir, ".system_generated", "logs", "transcript.jsonl");
  let st;
  try { st = statSync(path); } catch { return null; }
  const k = `${st.mtimeMs}:${st.size}`;
  used.add(path);
  const hit = cache.transcripts[path];
  if (hit && hit.k === k) return { s: hit.s, mtime: st.mtimeMs };
  const lines = readTail(path, TRANSCRIPT_TAIL);
  if (!lines) return null;
  const s = summarizeLines(lines);
  cache.transcripts[path] = { k, s };
  return { s, mtime: st.mtimeMs };
}

function pruneBoardCache(board: BoardCache, keepAgents: Set<string>): void {
  for (const name of Object.keys(board.lastByAgent)) {
    if (!keepAgents.has(name)) delete board.lastByAgent[name];
  }
  for (const name of Object.keys(board.briefByAgent)) {
    if (!keepAgents.has(name)) delete board.briefByAgent[name];
  }
}

export interface BuiltSwarmMeta {
  anyWorking: boolean;
  closed: boolean;
  allDone: boolean;
  boardMtime: number;
  membersMtime: number;
  lastPostAt: number;
  latestMemberActiveAt: number;
}

export function isSwarmLive(swarm: any, meta: BuiltSwarmMeta, now: number): boolean {
  if (meta.anyWorking) return true;
  const effectiveBoardAt = meta.boardMtime || meta.lastPostAt;
  const locked = !!swarm.sessionPid;
  if (!locked) {
    if (meta.allDone) return effectiveBoardAt > 0 && now - effectiveBoardAt <= FINISHED_UNLOCKED_MS;
    if (swarm.head > 0) return effectiveBoardAt > 0 && now - effectiveBoardAt <= LIVE_WINDOW_MS;
    return meta.membersMtime > 0 && now - meta.membersMtime <= LIVE_WINDOW_MS;
  }
  if (meta.allDone) return effectiveBoardAt > 0 && now - effectiveBoardAt <= FINISHED_LOCKED_MS;
  const c = swarm.counts || {};
  if ((c.review || 0) > 0 || (c.error || 0) > 0 || swarm.head === 0) return true;
  const activeAt = Math.max(effectiveBoardAt, meta.latestMemberActiveAt);
  return activeAt > 0 && now - activeAt <= IDLE_LOCKED_MS;
}

function buildSwarmWithMeta(id: string, deps: SwarmDeps, used: Set<string>): { swarm: any; meta: BuiltSwarmMeta } | null {
  const dir = join(deps.brainDir, id, ".system_generated", "swarm");
  const membersPath = join(dir, "members.json");
  const boardPath = join(dir, "board.jsonl");
  const planPath = join(dir, "plan.json");
  const roster = readJson(membersPath);
  if (!roster || typeof roster.members !== "object" || !roster.members) return null;
  const membersMtime = mtimeOf(membersPath);
  const boardMtime = mtimeOf(boardPath);
  const planMtime = mtimeOf(planPath);
  const rawPlan = planThreads(readJson(planPath));
  const planStale = planMtime > 0 && boardMtime > 0 && boardMtime - planMtime > PLAN_STALE_GAP_MS;
  const plan = planStale && roster.title
    ? { threads: [] as Thread[], tasks: {} as Record<string, string>, title: "", goal: "" }
    : rawPlan;
  const allNames = Object.keys(roster.members).filter(n => roster.members[n] && typeof roster.members[n] === "object");
  const lead = allNames.find(n => roster.members[n]?.role === "coordinator") || "coordinator";
  const board = syncBoard(boardPath, deps.cache.boards[id] || null, lead);
  deps.cache.boards[id] = board;
  const now = deps.now;

  // Separate killed from live workers BEFORE applying MAX_MEMBERS so retired
  // workers (and alphabetical order) can never push active workers off the card.
  const killedNames: string[] = [];
  const liveNames: string[] = [];
  for (const name of allNames) {
    const m = roster.members[name];
    if (isRoleWorker(name, m)) continue;
    if (name !== lead && isMemberKilled(m)) killedNames.push(name);
    else liveNames.push(name);
  }
  const planSet = new Set<string>(Object.keys(plan.tasks));
  for (const t of plan.threads) for (const n of t.tasks) planSet.add(n);
  let selectedLive = liveNames;
  if (liveNames.length > MAX_MEMBERS) {
    const nonLead = liveNames.filter(n => n !== lead);
    const activityRank = (n: string) => {
      const m = roster.members[n] || {};
      const seq = Math.max(board.lastByAgent[n]?.seq || 0, Number(m.last_read_seq) || 0, Number(m.wait_since) || 0);
      return { working: m.wake_mode === "working" ? 1 : 0, planned: planSet.has(n) ? 1 : 0, seq };
    };
    nonLead.sort((a, b) => {
      const ra = activityRank(a), rb = activityRank(b);
      return rb.working - ra.working || rb.planned - ra.planned || rb.seq - ra.seq || a.localeCompare(b);
    });
    const hasLead = liveNames.includes(lead);
    selectedLive = hasLead ? [lead, ...nonLead.slice(0, MAX_MEMBERS - 1)] : nonLead.slice(0, MAX_MEMBERS);
  }

  // Run state of every selected live member first: `closed` needs to know if anyone works.
  const rows: any[] = [];
  for (const name of selectedLive) {
    const m = roster.members[name] || {};
    const conv = typeof m.conversation_id === "string" && /^[\w-]{8,64}$/.test(m.conversation_id) ? m.conversation_id : "";
    const killed = isMemberKilled(m);
    const convDir = conv ? join(deps.brainDir, conv) : "";
    const tr = !killed && convDir ? transcriptSummary(convDir, deps.cache, used) : null;
    let activity = tr?.s.activity || "";
    let idle = tr ? tr.s.idle : null;
    let background = false;
    let trMtime = tr?.mtime || 0;
    if (tr && tr.s.idle && tr.s.bg.length) {
      const active = activeBackgroundCommands(convDir, tr.s.bg);
      if (active.length) {
        idle = false;
        background = true;
        activity = active[active.length - 1][1];
        trMtime = Math.max(trMtime, bgTaskMtime(convDir, active));
      }
    }
    const run = runStateOf(m, idle === null ? null : { idle });
    const error = !!tr && (tr.s.lastType === "ERROR_MESSAGE" || (tr.s.lastStatus === "ERROR" && now - tr.mtime >= STEP_ERROR_SETTLE_MS));
    rows.push({ name, m, run, activity, background, error, trMtime, coordinator: name === lead });
  }
  const anyWorking = rows.some(r => r.run === "working");
  const lastLead = board.lastByAgent[lead];
  const maxTeamSeq = Math.max(board.maxTeamSeq || 0, ...Object.values(board.lastByAgent).map(p => p.seq));
  const leadIsLast = !!lastLead && lastLead.seq >= maxTeamSeq;
  const closed = !anyWorking && leadIsLast && isDonePost(lastLead.text);

  const members: any[] = [];
  const retired = killedNames.slice(-MAX_RETIRED);
  const counts = {
    tasks: killedNames.length,
    done: killedNames.length,
    working: 0, review: 0, waiting: 0, queued: 0,
    retired: killedNames.length,
    error: 0,
  };
  const threadOf = new Map<string, string>();
  for (const t of plan.threads) for (const n of t.tasks) if (!threadOf.has(n)) threadOf.set(n, t.id);
  const stateByName = new Map<string, MemberState>();
  for (const r of rows) {
    const lp = board.lastByAgent[r.name] || null;
    const lpTs = lp ? boardTimeMs(lp.time) : null;
    const activeAt = Math.max(r.trMtime || 0, lpTs || 0) || null;
    let state: MemberState;
    if (r.coordinator) state = r.error ? "error" : r.run === "working" ? "working" : "waiting";
    else {
      let blocked = false;
      if (r.run === "waiting" && lp && !closed) {
        const c = cleanPost(lp.text, 400, false);
        const target = c.to.find(n => n !== r.name);
        if (target && /\?|could you|can you|please|ping me|waiting on/i.test(c.text)) {
          const tp = board.lastByAgent[target];
          blocked = !tp || tp.seq <= lp.seq;
        }
      }
      state = workerState(r.run, lp, { error: r.error && r.run !== "killed", closed, blocked });
    }
    stateByName.set(r.name, state);
    if (!r.coordinator) {
      counts.tasks++;
      if (r.run === "killed") { counts.retired++; if (retired.length < MAX_RETIRED) retired.push(r.name); }
      if (state in counts) (counts as any)[state]++;
    }
    if (r.run === "killed") continue;
    const stale = state === "working" && !r.background && !!r.trMtime && now - r.trMtime > STALE_MS;
    let task = r.coordinator ? "Coordinator" : plan.tasks[r.name] || "";
    if (!task && board.briefByAgent[r.name]) task = briefOf(board.briefByAgent[r.name].text, r.name);
    let now_ = "", tag = "";
    if (state === "working" && r.activity) now_ = shortenPaths(oneLine(r.activity, 160));
    else if (lp) {
      const c = cleanPost(lp.text, 160, true);
      tag = c.tag;
      now_ = r.coordinator && c.to.length ? `→ ${c.to.slice(0, 2).join(", ")}: ${c.text}` : c.text;
    } else now_ = state === "working" ? "working" : "no posts yet";
    members.push({
      name: r.name, role: r.coordinator ? "coordinator" : String(r.m.role || "worker"),
      thread: threadOf.get(r.name) || "", state, task: oneLine(task, 160), now: now_.slice(0, 160), tag: tag.slice(0, 24),
      lastPostSeq: lp ? lp.seq : null, activeAt, stale,
    });
  }
  // Prune retired/historical members from the persisted board cache so
  // swarm-board-cache.json stays tiny even for multi-thousand-post swarms.
  const keepAgents = new Set<string>([lead, ...liveNames]);
  for (const p of board.recent) keepAgents.add(p.agent);
  pruneBoardCache(board, keepAgents);

  // Reading order: coordinator, then each plan thread's tasks in plan order,
  // then anyone the plan does not place.
  const order = new Map<string, number>();
  order.set(lead, -1);
  let rank = 0;
  for (const t of plan.threads) for (const n of t.tasks) if (!order.has(n)) order.set(n, rank++);
  members.sort((a, b) => (order.has(a.name) ? order.get(a.name)! : 1e6) - (order.has(b.name) ? order.get(b.name)! : 1e6) || a.name.localeCompare(b.name));
  const threads = plan.threads.map(t => ({
    id: t.id, title: oneLine(t.title, 120), total: t.tasks.length,
    done: t.tasks.filter(n => stateByName.get(n) === "done" || (roster.members[n] && isMemberKilled(roster.members[n]))).length,
  }));
  const posts = board.recent.slice(-MAX_POSTS).reverse().map(p => {
    const c = cleanPost(p.text, 300, false);
    return { seq: p.seq, ts: boardTimeMs(p.time), agent: p.agent, to: c.to.slice(0, 3).join(", "), tag: c.tag.slice(0, 24), text: c.text };
  });
  const mon = board.monitorLast;
  const stalled = !!mon && /\[stall\]/i.test(mon.text) && mon.seq > maxTeamSeq;
  const lastPostTs = posts.length ? posts[0].ts || 0 : 0;
  const latestMemberActiveAt = Math.max(0, ...members.map(m => m.activeAt || 0));
  const lastActivityAt = Math.max(lastPostTs, latestMemberActiveAt) || null;
  const allDone = closed || (counts.tasks > 0 && counts.done >= counts.tasks && !anyWorking && counts.review === 0 && counts.error === 0);
  const swarm = {
    id, title: oneLine(plan.title || roster.title || id.slice(0, 8), 120), goal: oneLine(plan.goal, 200),
    head: board.head, lastActivityAt, sessionPid: deps.lockPids.get(id) || null, stalled,
    counts, threads, members, retired, posts,
  };
  return {
    swarm,
    meta: {
      anyWorking, closed, allDone, boardMtime, membersMtime,
      lastPostAt: lastPostTs || (board.head > 0 ? boardMtime : 0),
      latestMemberActiveAt,
    },
  };
}

export function buildSwarm(id: string, deps: SwarmDeps, used: Set<string>): any | null {
  return buildSwarmWithMeta(id, deps, used)?.swarm || null;
}

// Swarm id -> pid of the agy process holding its presence lock.
export function presenceLockPids(presenceDir: string, pids?: number[]): Map<string, number> {
  const out = new Map<string, number>();
  let list = pids;
  if (!list) {
    try { list = readdirSync("/proc").filter(n => /^\d+$/.test(n)).map(Number); } catch { return out; }
  }
  const prefix = presenceDir.replace(/\/+$/, "") + "/";
  for (const pid of list) {
    let comm = "";
    try { comm = readFileSync(`/proc/${pid}/comm`, "utf8").trim(); } catch { continue; }
    if (comm !== "agy" && comm !== "antigravity") continue;
    let fds: string[] = [];
    try { fds = readdirSync(`/proc/${pid}/fd`); } catch { continue; }
    for (const fd of fds.slice(0, 4096)) {
      let target = "";
      try { target = readlinkSync(`/proc/${pid}/fd/${fd}`); } catch { continue; }
      if (target.startsWith(prefix) && target.endsWith(".lock")) {
        const id = target.slice(prefix.length, -5);
        if (/^[\w-]{8,64}$/.test(id) && !out.has(id)) out.set(id, pid);
      }
    }
  }
  return out;
}

export function parseSwarmCache(text: string | null): SwarmCache {
  try {
    const v = text ? JSON.parse(text) : null;
    if (v && typeof v === "object" && v.boards && v.transcripts) return v;
  } catch {}
  return { boards: {}, transcripts: {} };
}

export interface CollectOptions {
  agyDir: string;
  now: number;
  pids?: number[];
  cacheText: string | null;
}

// {swarms: {live, more}, cacheText} — the caller persists cacheText.
export function collectSwarms(opts: CollectOptions): { swarms: { live: any[]; more: any[] }; cacheText: string } {
  const brainDir = join(opts.agyDir, "brain");
  const cache = parseSwarmCache(opts.cacheText);
  const lockPids = presenceLockPids(join(opts.agyDir, "presence"), opts.pids);
  const candidates: { id: string; at: number; locked: boolean }[] = [];
  let ids: string[] = [];
  try { ids = readdirSync(brainDir); } catch {}
  for (const id of ids) {
    if (!/^[\w-]{8,64}$/.test(id)) continue;
    const dir = join(brainDir, id, ".system_generated", "swarm");
    const at = Math.max(mtimeOf(join(dir, "members.json")), mtimeOf(join(dir, "board.jsonl")));
    if (!at) continue;
    const locked = lockPids.has(id);
    if (locked || opts.now - at <= LIVE_WINDOW_MS) candidates.push({ id, at, locked });
  }
  candidates.sort((a, b) => Number(b.locked) - Number(a.locked) || b.at - a.at);
  const used = new Set<string>();
  const built: { swarm: any; meta: BuiltSwarmMeta }[] = [];
  const deps: SwarmDeps = { brainDir, now: opts.now, lockPids, cache };
  for (const c of candidates.slice(0, MAX_CANDIDATES)) {
    const localUsed = new Set<string>();
    const res = buildSwarmWithMeta(c.id, deps, localUsed);
    if (!res) continue;
    if (!isSwarmLive(res.swarm, res.meta, opts.now)) continue;
    for (const p of localUsed) used.add(p);
    built.push(res);
  }
  const rankScore = (x: { swarm: any; meta: BuiltSwarmMeta }) =>
    (x.swarm.counts.working > 0 ? 8 : 0)
    + (x.meta.anyWorking ? 4 : 0)
    + (x.swarm.sessionPid ? 2 : 0)
    + ((x.swarm.counts.review > 0 || x.swarm.counts.error > 0) ? 1 : 0);
  built.sort((a, b) => rankScore(b) - rankScore(a) || (b.swarm.lastActivityAt || 0) - (a.swarm.lastActivityAt || 0));
  const kept = built.slice(0, MAX_SWARMS).map(x => x.swarm);
  // Forget swarms and transcripts no longer shown.
  const keep = new Set(kept.map(s => s.id));
  for (const k of Object.keys(cache.boards)) if (!keep.has(k)) delete cache.boards[k];
  for (const k of Object.keys(cache.transcripts)) if (!used.has(k)) delete cache.transcripts[k];
  return {
    swarms: {
      live: kept.slice(0, SHOWN_SWARMS),
      more: kept.slice(SHOWN_SWARMS).map(s => ({ title: s.title, working: s.counts.working })),
    },
    cacheText: JSON.stringify(cache),
  };
}
