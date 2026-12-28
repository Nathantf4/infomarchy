import { afterAll, expect, test } from 'bun:test';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, utimesSync, writeFileSync } from 'fs';
import { join } from 'path';
import { tmpdir } from 'os';
import { attachHeadlessActivity, codexSessionDirectories, childPids, commandModel, headlessBusy, isHeadlessAgent, processTreeSample, fileModifiedAt, transcriptModel } from './collector';
const root = mkdtempSync(join(tmpdir(), 'infomarchy-lanes-'));
afterAll(() => rmSync(root, {recursive:true,force:true}));
test('headless processes skip host environments and descendants use argv or open files', () => {
  expect(isHeadlessAgent('codex',['codex','exec','prompt'])).toBe(true);
  expect(isHeadlessAgent('claude',['claude','-p','prompt'])).toBe(true);
  expect(isHeadlessAgent('claude',['claude','--print','prompt'])).toBe(true);
  expect(isHeadlessAgent('codex',['codex','resume'])).toBe(false);
  expect(isHeadlessAgent('claude',['claude'])).toBe(false);
  const source=readFileSync(join(import.meta.dir,'collector.ts'),'utf8');
  expect(source).toContain('const environ = headless ? "" : environOf(p.pid)');
  expect(source).toContain('if (!provider || isHeadlessAgent(provider, cmd)) continue;');
  expect(source.slice(source.indexOf('function processSessionIds('),source.indexOf('export function linkRecentToLive('))).not.toContain('environOf(');
  expect(source).toContain('giteaConfig(process.env.INFOMARCHY_SKIP_GITEA === "1" ? null : read(');
});
test('Upstairs renders the measured CPU cap and an empty missing-temperature slot', () => {
  const view=readFileSync(join(import.meta.dir,'InfoView.qml'),'utf8');
  const cap=view.split('\n').find(line=>line.includes('text: "CPU CAP "'))!.trim().slice(6);
  const temp=view.split('\n').find(line=>line.includes('text: "CPU TEMP "'))!.trim().slice(6);
  const renderCap=Function('upCard',`return ${cap}`), renderTemp=Function('upCard',`return ${temp}`);
  const upCard={up:true,s:{threads:32,cpuCap:{threads:18},temps:{ok:true,cpu_package_c:88},tempGuard:'cool'}};
  expect(renderCap(upCard)).toBe('CPU CAP 18/32 threads');
  expect(renderCap({up:true,s:{cpuCap:{threads:null}}})).toBe('CPU CAP unlimited');
  expect(renderCap({up:true,s:{}})).toContain('unavailable');
  expect(renderTemp(upCard)).toBe('CPU TEMP 88°C · temp guard cool');
  expect(renderTemp({up:true,s:{}})).toContain('— (unavailable)');
});
test('live snapshot IPC exports the actual desk roster and quiet setting', () => {
  const qml=readFileSync(join(import.meta.dir,'Infomarchy.qml'),'utf8');
  const body=qml.match(/function sessionsSnapshot\(\): string \{([^\n]+)\}/)![1];
  const live={ts:123,ai:{sessions:[{pid:42,busy:true}]}};
  const visible=[{pid:42,busy:true}];
  const dump=JSON.parse(Function('infoModel','root','dashboardSettings',body)({snap:live,upstairs:{stats:{}}},{deskView:{visibleSessions:visible}},{sessionQuietMinutes:60}));
  expect(dump).toEqual({ts:123,sessions:live.ai.sessions,visibleSessions:visible,quietMinutes:60,upstairs:{stats:{}}});
});
test('headless activity keeps old-prompt lanes busy, with authoritative idle and interactive idle preserved', () => {
  const session = {provider:'claude',headless:true,busy:false,resources:{cpuPct:0}};
  expect(headlessBusy(session, Date.now())).toBe(true);
  expect(headlessBusy({...session,resources:{cpuPct:5.1}},0)).toBe(true);
  expect(headlessBusy({...session,provider:'codex'}, Date.now())).toBe(true);
  expect(headlessBusy(session,0)).toBe(false);
  expect(headlessBusy({...session,headless:false},Date.now())).toBe(false);
  expect(headlessBusy({...session,_registryBusy:false},Date.now())).toBe(false);
});
test('freshness is stat-only, bounded to two minutes, and handles missing files', () => {
  const path = join(root,'activity.jsonl'), stamp=Date.now();
  writeFileSync(path,'not JSON');
  utimesSync(path,(stamp-119000)/1000,(stamp-119000)/1000);
  const at=fileModifiedAt(path),session={provider:'codex',headless:true};
  expect(at).toBeGreaterThan(0);
  expect(headlessBusy(session,at,stamp)).toBe(true);
  expect(headlessBusy(session,at,stamp+2000)).toBe(false);
  expect(headlessBusy(session,stamp+1,stamp)).toBe(false);
  expect(fileModifiedAt(join(root,'missing'))).toBe(0);
});
test('thread-spawned descendants contribute RSS exactly once', () => {
  function proc(pid:number, tids:Record<number,string>,rss:number) {
    mkdirSync(join(root,String(pid),'task'),{recursive:true});
    for (const [tid,children] of Object.entries(tids)) {
      const dir=join(root,String(pid),'task',tid);mkdirSync(dir,{recursive:true});writeFileSync(join(dir,'children'),children);
    }
    writeFileSync(join(root,String(pid),'statm'),`100 ${rss}`);
  }
  proc(10,{10:'',11:'20 30'},1);proc(20,{20:'30'},2);proc(30,{30:''},3);
  expect(childPids(10,root)).toEqual([20,30]);
  const tree=processTreeSample(10,root);
  expect(tree.pids.sort()).toEqual([10,20,30]);expect(tree.rss).toBe(6*4096);
});
test('model comes from argv or provider records, never text mentioning a model', () => {
  expect(commandModel(['codex','exec','--model','example-model'])).toBe('example-model');
  expect(commandModel(['claude','--model=example-model','-p','prompt'])).toBe('example-model');
  expect(transcriptModel(JSON.stringify({type:'turn_context',payload:{model:'example-model'}}),'codex')).toBe('example-model');
  expect(transcriptModel(JSON.stringify({type:'assistant',message:{model:'example-model'}}),'claude')).toBe('example-model');
  expect(transcriptModel(JSON.stringify({type:'user',message:{content:'"model":"fake"'}}),'claude')).toBe('');
});
test('headless Claude without history maps its launch transcript and gains activity/model', () => {
  const cwd='/tmp/recon_test_lane',id='aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee';
  const dir=join(root,'projects',cwd.replace(/[^a-zA-Z0-9]/g,'-'));mkdirSync(dir,{recursive:true});
  writeFileSync(join(dir,`${id}.jsonl`),JSON.stringify({timestamp:new Date().toISOString(),message:{model:'example-model'}})+'\n');
  const sessions:any[]=[{provider:'claude',cwd,_cwd:cwd,startedAt:Date.now(),sessionIds:[],headless:true,resources:{cpuPct:0}}];
  attachHeadlessActivity(sessions,root,Date.now()+1);
  expect(sessions[0].session).toBe(id);expect(sessions[0].busy).toBe(true);expect(sessions[0].model).toBe('example-model');
});

test('Codex exec resolves rollout without launch history, using cwd and launch timestamp', () => {
  const base=join(root,'codex'),dir=join(base,'sessions','2026','10','15');mkdirSync(dir,{recursive:true});
  const id='aaaaaaaa-1234-cccc-dddd-eeeeeeeeeeee',timestamp=new Date().toISOString();
  writeFileSync(join(dir,`rollout-2026-10-15T00-00-00-${id}.jsonl`),JSON.stringify({timestamp,type:'session_meta',payload:{cwd:'/tmp/recon_codex',instructions:'x'.repeat(5000)}})+'\n');
  codexSessionDirectories(base);
  const sessions:any[]=[{provider:'codex',cwd:'/tmp/recon_codex',startedAt:Date.now(),sessionIds:[],headless:true,resources:{cpuPct:0},model:'example-model'}];
  attachHeadlessActivity(sessions,root,Date.now()+1);
  expect(sessions[0].session).toBe(id);expect(sessions[0].busy).toBe(true);
});

test('a headless session remains visible during its first idle hour after transcript activity', () => {
  const view=readFileSync(join(import.meta.dir,'InfoView.qml'),'utf8');
  const activity=view.match(/  function sessionActivityAt\(session\) \{([\s\S]*?)\n  \}/)![1];
  const activityAt=Function('session',activity);
  const stamp=Date.now();
  expect(activityAt({topicAt:stamp-7200000,activityAt:stamp-180000})).toBe(stamp-180000);
});
