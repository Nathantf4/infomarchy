import { afterAll, describe, expect, test } from "bun:test";
import { appendFileSync, mkdirSync, mkdtempSync, renameSync, rmSync, utimesSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import { join } from "path";
import {
  backgroundCommands, briefOf, cleanPost, collectSwarms, describeToolCall, isDonePost, isSwarmLive,
  isUiOnlySystemMessage, planThreads, runStateOf, shortenPaths, summarizeLines, syncBoard, turnEnded,
  workerState,
} from "./swarm-board";

const J = (v: unknown) => JSON.stringify(v);
const planner = (calls: any[] = [], extra: any = {}) => J({ type: "PLANNER_RESPONSE", status: "DONE", tool_calls: calls, ...extra });
const generic = (status = "DONE", content = "", extra: any = {}) => J({ type: "GENERIC", status, content, ...extra });

describe("turnEnded (ported from agy main.mjs)", () => {
  test("a final reply with no tool calls ends the turn", () => {
    expect(turnEnded([planner([], { content: "All done." })])).toBe(true);
  });
  test("swarm_wait ends the turn only once its result is DONE", () => {
    const call = [{ name: "swarm_wait", args: {} }];
    expect(turnEnded([planner(call), generic("DONE")])).toBe(true);
    expect(turnEnded([planner(call), generic("ERROR")])).toBe(false);
    expect(turnEnded([planner(call)])).toBe(false);
  });
  test("a system message or user input after the reply is mid-turn", () => {
    expect(turnEnded([planner([]), J({ type: "SYSTEM_MESSAGE", content: "x" })])).toBe(false);
    expect(turnEnded([planner([]), "{torn"])).toBe(false);
  });
  test("render-only SYSTEM_SDK SYSTEM_MESSAGE cards do not reopen a finished turn", () => {
    const uiCard = { type: "SYSTEM_MESSAGE", source: "SYSTEM_SDK", status: "DONE", content: "" };
    expect(isUiOnlySystemMessage(uiCard)).toBe(true);
    expect(turnEnded([planner([], { content: "All done." }), J(uiCard)])).toBe(true);
    expect(turnEnded([planner([{ name: "swarm_wait" }]), generic("DONE"), J(uiCard)])).toBe(true);
    const s = summarizeLines([planner([{ name: "edit_file", args: { Path: J("/a/b/c.ts") } }]), generic("DONE"), planner([]), J(uiCard)]);
    expect(s.idle).toBe(true);
    expect(s.lastType).toBe("PLANNER_RESPONSE");
  });
});

describe("backgroundCommands", () => {
  const run = (cmd: string, extra: any = {}) => ({ name: "run_command", args: { CommandLine: J(cmd), toolSummary: J("Train the model"), ...extra } });
  test("a RUNNING non-daemon run_command is still at work, with string step indexes", () => {
    const lines = [
      J({ type: "PLANNER_RESPONSE", step_index: "10", tool_calls: [run("python train.py")] }),
      J({ type: "GENERIC", step_index: "11", status: "RUNNING", content: "Tool is running as a background task with task id: conv/task-11\n" }),
      planner([], { step_index: "12" }),
    ];
    expect(backgroundCommands(lines)).toEqual([["conv/task-11", "Train the model"]]);
  });
  test("daemon commands and stopped tasks do not count", () => {
    const lines = [
      J({ type: "PLANNER_RESPONSE", step_index: "1", tool_calls: [run("srv", { IsDaemon: J("true") })] }),
      J({ type: "GENERIC", step_index: "2", status: "RUNNING", content: "background task with task id: c/task-2" }),
      J({ type: "PLANNER_RESPONSE", step_index: "3", tool_calls: [run("x")] }),
      J({ type: "GENERIC", step_index: "4", status: "RUNNING", content: "background task with task id: c/task-4" }),
      J({ type: "SYSTEM_MESSAGE", content: '[Message] sender=c/task-4 content=Task id "c/task-4" finished' }),
    ];
    expect(backgroundCommands(lines)).toEqual([]);
  });
});

describe("summarizeLines", () => {
  test("idle turn keeps its background command list; activity is the newest labelled call", () => {
    const s = summarizeLines([
      J({ type: "USER_INPUT" }),
      planner([{ name: "edit_file", args: { Path: J("/a/b/train.py") } }]),
      generic(),
      planner([], { content: "done" }),
    ]);
    expect(s.idle).toBe(true);
    expect(s.activity).toBe("Edit train.py");
    expect(s.bg).toEqual([]);
  });
  test("newest step type is reported for error detection", () => {
    const s = summarizeLines([planner([{ name: "x" }]), J({ type: "ERROR_MESSAGE", error: "boom" })]);
    expect(s.lastType).toBe("ERROR_MESSAGE");
    expect(s.idle).toBe(false);
  });
  test("board tools describe themselves", () => {
    expect(describeToolCall({ name: "swarm_wait" })).toBe("Waiting for posts");
    expect(describeToolCall({ name: "run_command", args: { toolSummary: J("Run **unit** tests") } })).toBe("Run unit tests");
  });
});

describe("state rules (hive.js fallbackState)", () => {
  test("run state", () => {
    expect(runStateOf({ killed: true }, { idle: false })).toBe("killed");
    expect(runStateOf({ phase: "KILLED" }, null)).toBe("killed");
    expect(runStateOf({}, { idle: true })).toBe("waiting");
    expect(runStateOf({}, { idle: false })).toBe("working");
    expect(runStateOf({ wake_mode: "working" }, null)).toBe("waiting");
  });
  test("worker state", () => {
    expect(workerState("killed", null)).toBe("done");
    expect(workerState("working", { text: "x" })).toBe("working");
    expect(workerState("waiting", { text: "@coordinator **[done]** shipped" })).toBe("done");
    expect(workerState("waiting", { text: "@coordinator [ready] please verify" })).toBe("review");
    expect(workerState("waiting", null)).toBe("queued");
    expect(workerState("waiting", { text: "x" }, { error: true })).toBe("error");
    expect(workerState("waiting", { text: "x" }, { closed: true })).toBe("done");
  });
  test("isDonePost tolerates leading mentions and emphasis", () => {
    expect(isDonePost("@a @b, [done] x")).toBe(true);
    expect(isDonePost("`[DONE]` x")).toBe(true);
    expect(isDonePost("not [done]")).toBe(false);
  });
});

describe("text cleaning", () => {
  test("cleanPost lifts the tag, strips mentions, markup and provenance, keeps one sentence", () => {
    const c = cleanPost("@coordinator @verifier **[Ready]** *(from **Claude** via `claude-sub`)*: Built `/home/x/quant/sandbox/exp/run.py` fine. Next part.");
    expect(c.to).toEqual(["coordinator", "verifier"]);
    expect(c.tag).toBe("ready");
    expect(c.text).toBe("Built …/exp/run.py fine.");
  });
  test("cleanPost caps length", () => {
    expect(cleanPost("x".repeat(500), 160).text.length).toBe(160);
  });
  test("shortenPaths keeps short paths", () => {
    expect(shortenPaths("see /tmp/a and ~/quant/x/y/z.md")).toBe("see /tmp/a and …/y/z.md");
  });
  test("briefOf drops the You-are boilerplate", () => {
    expect(briefOf("@psps-decoder You are `psps-decoder`, the decoder. More.", "psps-decoder")).toBe("Decoder");
  });
  test("planThreads maps the older groups schema", () => {
    const p = planThreads({ title: "W", goal: "G", groups: [{ name: "A", owner: "x", summary: "Do A" }, { name: "B", owner: "y", summary: "Do B" }] });
    expect(p.title).toBe("W");
    expect(p.goal).toBe("G");
    expect(p.threads.map(t => [t.title, t.tasks])).toEqual([["A", ["x"]], ["B", ["y"]]]);
    expect(p.tasks).toEqual({ x: "Do A", y: "Do B" });
  });
});

const root = mkdtempSync(join(tmpdir(), "swarm-board-test-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));

describe("syncBoard reads incrementally", () => {
  test("appended posts are picked up from the saved offset; a torn last line waits", () => {
    const p = join(root, "board.jsonl");
    writeFileSync(p, J({ seq: 1, agent: "coordinator", kind: "brief", text: "@w1 You are w1, build it.", time: "2026-12-08 10:00:00" }) + "\n");
    let c = syncBoard(p, null, "coordinator");
    expect(c.head).toBe(1);
    expect(c.briefByAgent.w1.brief).toBe(true);
    const off = c.offset;
    appendFileSync(p, J({ seq: 2, agent: "w1", text: "[done] built", time: "2026-12-08 10:05:00" }) + "\n" + '{"seq":3,"agent":"w1"');
    c = syncBoard(p, JSON.parse(J(c)), "coordinator");
    expect(c.offset).toBeGreaterThan(off);
    expect(c.head).toBe(2);
    expect(c.lastByAgent.w1.text).toBe("[done] built");
    appendFileSync(p, ',"text":"more","time":"2026-12-08 10:06:00"}\n');
    c = syncBoard(p, c, "coordinator");
    expect(c.head).toBe(3);
    expect(c.recent.map(r => r.seq)).toEqual([1, 2, 3]);
  });
  test("a replaced file restarts from zero", () => {
    const p = join(root, "board2.jsonl");
    writeFileSync(p, J({ seq: 5, agent: "a", text: "x", time: "" }) + "\n");
    const c = syncBoard(p, null, "coordinator");
    writeFileSync(p + ".new", J({ seq: 1, agent: "b", text: "y", time: "" }) + "\n");
    renameSync(p + ".new", p);
    const d = syncBoard(p, c, "coordinator");
    expect(d.head).toBe(1);
    expect(d.lastByAgent.a).toBeUndefined();
  });
});

describe("collectSwarms end to end", () => {
  const agy = join(root, "agy");
  const brain = join(agy, "brain");
  const sid = "aaaaaaaa-0000-0000-0000-000000000001";
  const conv = (id: string, lines: string[]) => {
    mkdirSync(join(brain, id, ".system_generated", "logs"), { recursive: true });
    writeFileSync(join(brain, id, ".system_generated", "logs", "transcript.jsonl"), lines.join("\n") + "\n");
  };
  const sw = join(brain, sid, ".system_generated", "swarm");
  mkdirSync(sw, { recursive: true });
  mkdirSync(join(agy, "presence"), { recursive: true });
  writeFileSync(join(sw, "members.json"), J({ title: "Roster title", members: {
    coordinator: { conversation_id: sid, role: "coordinator", phase: "RUNNING" },
    builder: { conversation_id: "bbbbbbbb-1", role: "worker", phase: "RUNNING" },
    reviewer: { conversation_id: "cccccccc-1", role: "worker", phase: "RUNNING" },
    shipper: { conversation_id: "dddddddd-1", role: "worker", phase: "RUNNING" },
    newbie: { conversation_id: "eeeeeeee-1", role: "worker", phase: "RUNNING", wake_mode: "mentions" },
    oldie: { conversation_id: "ffffffff-1", role: "worker", phase: "KILLED", killed: true },
    monitor: { conversation_id: "99999999-1", role: "worker", phase: "RUNNING" },
  } }));
  writeFileSync(join(sw, "plan.json"), J({
    goal: { title: "Ship the thing", line: "Build, review and ship." },
    tasks: { builder: "Build it", reviewer: "Review it" },
    threads: [{ id: "t1", title: "Make", tasks: ["builder", "reviewer", "oldie"] }, { id: "t2", title: "Ship", tasks: ["shipper", "newbie"] }],
  }));
  writeFileSync(join(sw, "board.jsonl"), [
    { seq: 1, agent: "coordinator", kind: "brief", text: "@shipper You are `shipper`, the release driver. Go.", time: "2026-12-08 10:00:00" },
    { seq: 2, agent: "reviewer", text: "@coordinator **[ready]** Review notes at /home/u/proj/a/b/notes.md. Details follow.", time: "2026-12-08 10:01:00" },
    { seq: 3, agent: "shipper", text: "@coordinator [done] Shipped v1.", time: "2026-12-08 10:02:00" },
    { seq: 4, agent: "monitor", text: "@coordinator [stall] everyone is waiting", time: "2026-12-08 10:03:00" },
  ].map(J).join("\n") + "\n");
  conv(sid, [planner([{ name: "swarm_wait" }]), generic("DONE")]);
  conv("bbbbbbbb-1", [planner([{ name: "run_command", args: { toolSummary: J("Compile the crate") } }])]);
  conv("cccccccc-1", [planner([{ name: "swarm_wait" }]), generic("DONE")]);
  conv("dddddddd-1", [planner([], { content: "Shipped." })]);

  test("states, counts, threads, posts and order", () => {
    const now = Date.now();
    const { swarms, cacheText } = collectSwarms({ agyDir: agy, now, pids: [], cacheText: null });
    expect(swarms.live).toHaveLength(1);
    const s = swarms.live[0];
    expect(s.title).toBe("Ship the thing");
    expect(s.goal).toBe("Build, review and ship.");
    expect(s.stalled).toBe(true);
    expect(s.head).toBe(4);
    const by = Object.fromEntries(s.members.map((m: any) => [m.name, m]));
    expect(by.builder.state).toBe("working");
    expect(by.builder.now).toBe("Compile the crate");
    expect(by.reviewer.state).toBe("review");
    expect(by.reviewer.tag).toBe("ready");
    expect(by.reviewer.now).toBe("Review notes at …/b/notes.md.");
    expect(by.shipper.state).toBe("done");
    expect(by.shipper.task).toBe("Release driver");
    expect(by.newbie.state).toBe("queued");
    expect(by.coordinator.state).toBe("waiting");
    expect(by.monitor).toBeUndefined();
    expect(by.oldie).toBeUndefined();
    expect(s.retired).toEqual(["oldie"]);
    expect(s.counts).toEqual({ tasks: 5, done: 2, working: 1, review: 1, waiting: 0, queued: 1, retired: 1, error: 0 });
    expect(s.threads).toEqual([{ id: "t1", title: "Make", total: 3, done: 1 }, { id: "t2", title: "Ship", total: 2, done: 1 }]);
    expect(s.members.map((m: any) => m.name)).toEqual(["coordinator", "builder", "reviewer", "shipper", "newbie"]);
    expect(s.posts.map((p: any) => p.seq)).toEqual([3, 2, 1]);
    expect(s.posts[0]).toMatchObject({ agent: "shipper", to: "coordinator", tag: "done", text: "Shipped v1." });
    // Second run from the cache gives the same answer.
    const again = collectSwarms({ agyDir: agy, now, pids: [], cacheText });
    expect(again.swarms.live[0].counts).toEqual(s.counts);
  });

  test("a swarm untouched for 15 minutes without a held lock is not live", () => {
    const old = (Date.now() - 20 * 60_000) / 1000;
    utimesSync(join(sw, "members.json"), old, old);
    utimesSync(join(sw, "board.jsonl"), old, old);
    expect(collectSwarms({ agyDir: agy, now: Date.now(), pids: [], cacheText: null }).swarms.live).toHaveLength(0);
  });
});

describe("long-running swarms, stale plans, and finished-board filtering", () => {
  test("retired workers never crowd out live workers past MAX_MEMBERS, and stale plan.json yields to roster.title", () => {
    const agy = join(root, "agy-big");
    const brain = join(agy, "brain");
    const sid = "bbbbbbbb-0000-0000-0000-000000000001";
    const sw = join(brain, sid, ".system_generated", "swarm");
    mkdirSync(sw, { recursive: true });
    mkdirSync(join(agy, "presence"), { recursive: true });
    const members: Record<string, any> = {
      coordinator: { conversation_id: sid, role: "coordinator", phase: "RUNNING" },
    };
    const posts: any[] = [];
    for (let i = 0; i < 50; i++) {
      const name = `a-old-${String(i).padStart(2, "0")}`;
      members[name] = { conversation_id: `dead-${i}-0000`, role: "worker", phase: "KILLED", killed: true };
      posts.push({ seq: i + 1, agent: name, text: "@coordinator [done] old", time: "2026-12-06 10:00:00" });
    }
    members["z-active-neon"] = { conversation_id: "zzzzzzzz-1", role: "worker", phase: "RUNNING", wake_mode: "working" };
    posts.push({ seq: 51, agent: "coordinator", kind: "brief", text: "@z-active-neon Run the live wave.", time: "2026-12-28 15:00:00" });
    writeFileSync(join(sw, "members.json"), J({ title: "Wave 60 Live Title", members }));
    writeFileSync(join(sw, "plan.json"), J({ title: "Kalshi Wave 11 Ancient Plan", goal: "Old goal", groups: [{ name: "Old", owner: "a-old-00" }] }));
    writeFileSync(join(sw, "board.jsonl"), posts.map(J).join("\n") + "\n");
    mkdirSync(join(brain, sid, ".system_generated", "logs"), { recursive: true });
    writeFileSync(join(brain, sid, ".system_generated", "logs", "transcript.jsonl"), [planner([{ name: "swarm_wait" }]), generic("DONE")].join("\n") + "\n");
    mkdirSync(join(brain, "zzzzzzzz-1", ".system_generated", "logs"), { recursive: true });
    writeFileSync(join(brain, "zzzzzzzz-1", ".system_generated", "logs", "transcript.jsonl"), [planner([{ name: "run_command", args: { toolSummary: J("Run GPU sweep") } }])].join("\n") + "\n");
    // Make plan.json > 24h older than board.jsonl.
    const oldPlanSec = (Date.now() - 48 * 3600_000) / 1000;
    utimesSync(join(sw, "plan.json"), oldPlanSec, oldPlanSec);

    const { swarms, cacheText } = collectSwarms({ agyDir: agy, now: Date.now(), pids: [], cacheText: null });
    expect(swarms.live).toHaveLength(1);
    const s = swarms.live[0];
    expect(s.title).toBe("Wave 60 Live Title");
    expect(s.threads).toEqual([]);
    expect(s.counts.working).toBe(1);
    expect(s.counts.retired).toBe(50);
    const active = s.members.find((m: any) => m.name === "z-active-neon");
    expect(active).toBeDefined();
    expect(active.state).toBe("working");
    expect(active.now).toBe("Run GPU sweep");
    // Killed members are pruned from the persisted board cache.
    const parsedCache = JSON.parse(cacheText);
    expect(Object.keys(parsedCache.boards[sid].lastByAgent)).not.toContain("a-old-00");
  });

  test("an unlocked finished swarm whose members.json was touched on close is NOT live", () => {
    const agy = join(root, "agy-dead");
    const brain = join(agy, "brain");
    const sid = "cccccccc-0000-0000-0000-000000000001";
    const sw = join(brain, sid, ".system_generated", "swarm");
    mkdirSync(sw, { recursive: true });
    mkdirSync(join(agy, "presence"), { recursive: true });
    writeFileSync(join(sw, "members.json"), J({ title: "Old Finished Wave", members: {
      coordinator: { conversation_id: sid, role: "coordinator", phase: "RUNNING" },
      w1: { conversation_id: "w1dead00-1", role: "worker", phase: "KILLED", killed: true },
    } }));
    writeFileSync(join(sw, "board.jsonl"), J({ seq: 1, agent: "w1", text: "@coordinator [done] finished yesterday", time: "2026-12-27 10:00:00" }) + "\n");
    mkdirSync(join(brain, sid, ".system_generated", "logs"), { recursive: true });
    writeFileSync(join(brain, sid, ".system_generated", "logs", "transcript.jsonl"), [planner([], { content: "Closed." })].join("\n") + "\n");
    const yesterday = (Date.now() - 25 * 3600_000) / 1000;
    utimesSync(join(sw, "board.jsonl"), yesterday, yesterday);
    // members.json and coordinator transcript are touched NOW (simulating agy closing the old session).
    const now = Date.now();
    const res = collectSwarms({ agyDir: agy, now, pids: [], cacheText: null });
    expect(res.swarms.live).toHaveLength(0);
    expect(JSON.parse(res.cacheText).boards).toEqual({});
  });

  test("isSwarmLive drops finished locked swarms after 30m and keeps active working swarms always live", () => {
    const now = Date.now();
    const stale = now - 45 * 60_000;
    expect(isSwarmLive({ sessionPid: 1234, head: 10, counts: { working: 0, review: 0, error: 0 } }, {
      anyWorking: false, closed: false, allDone: true, boardMtime: stale, membersMtime: now, lastPostAt: stale, latestMemberActiveAt: now,
    }, now)).toBe(false);
    expect(isSwarmLive({ sessionPid: 1234, head: 10, counts: { working: 1, review: 0, error: 0 } }, {
      anyWorking: true, closed: false, allDone: false, boardMtime: stale, membersMtime: stale, lastPostAt: stale, latestMemberActiveAt: stale,
    }, now)).toBe(true);
  });

  test("background task log mtime keeps activeAt fresh while a command runs in background", () => {
    const agy = join(root, "agy-bg");
    const brain = join(agy, "brain");
    const sid = "dddddddd-0000-0000-0000-000000000001";
    const wconv = "eeeeeeee-0000-0000-0000-000000000002";
    const sw = join(brain, sid, ".system_generated", "swarm");
    mkdirSync(sw, { recursive: true });
    mkdirSync(join(agy, "presence"), { recursive: true });
    mkdirSync(join(brain, sid, ".system_generated", "logs"), { recursive: true });
    mkdirSync(join(brain, wconv, ".system_generated", "logs"), { recursive: true });
    mkdirSync(join(brain, wconv, ".system_generated", "tasks"), { recursive: true });
    writeFileSync(join(sw, "members.json"), J({ title: "BG Live", members: {
      coordinator: { conversation_id: sid, role: "coordinator", phase: "RUNNING" },
      runner: { conversation_id: wconv, role: "worker", phase: "RUNNING" },
    } }));
    writeFileSync(join(sw, "board.jsonl"), J({ seq: 1, agent: "coordinator", kind: "brief", text: "@runner Run long job.", time: "2026-12-28 15:00:00" }) + "\n");
    writeFileSync(join(brain, sid, ".system_generated", "logs", "transcript.jsonl"), [planner([{ name: "swarm_wait" }]), generic("DONE")].join("\n") + "\n");
    const trPath = join(brain, wconv, ".system_generated", "logs", "transcript.jsonl");
    writeFileSync(trPath, [
      J({ type: "PLANNER_RESPONSE", step_index: "10", tool_calls: [{ name: "run_command", args: { CommandLine: J("claude-api"), toolSummary: J("Run Opus lane") } }] }),
      J({ type: "GENERIC", step_index: "11", status: "RUNNING", content: `Tool is running as a background task with task id: ${wconv}/task-12\n` }),
      planner([{ name: "swarm_wait" }], { step_index: "12" }),
      generic("DONE", "", { step_index: "13" }),
    ].join("\n") + "\n");
    const oldTr = (Date.now() - 8 * 60_000) / 1000;
    utimesSync(trPath, oldTr, oldTr);
    const taskLog = join(brain, wconv, ".system_generated", "tasks", "task-12.log");
    writeFileSync(taskLog, "progress line\n");
    const now = Date.now();
    const { swarms } = collectSwarms({ agyDir: agy, now, pids: [], cacheText: null });
    expect(swarms.live).toHaveLength(1);
    const runner = swarms.live[0].members.find((m: any) => m.name === "runner");
    expect(runner.state).toBe("working");
    expect(runner.now).toBe("Run Opus lane");
    expect(now - runner.activeAt).toBeLessThan(10_000);
  });
});
